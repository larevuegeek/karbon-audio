//! Thread de sortie (consommateur) : prend les blocs dans le tampon et les pousse vers la
//! carte au rythme du matériel, une période à la fois, en traitant les ordres entre deux
//! écritures. Il ne décode rien : un décodage lent ne l'atteint pas tant que le tampon
//! n'est pas vide.
//!
//! - Ouverture de la sortie à chaque nouveau format joué. En exclusif, une fréquence refusée
//!   est essayée parmi les fréquences voisines ; la piste est alors reprise rééchantillonnée
//!   vers celle que la carte accepte. Un DSD refusé en natif comme en DoP est repris en PCM.
//! - Égaliseur puis gain : égaliseur paramétrique (fondu de 20 ms entre deux réglages),
//!   volume logiciel (rampe de 10 ms) et fondus anti-pop (5 ms) appliqués ici, pour être
//!   entendus aussitôt malgré le tampon. À volume 1, sans fondu ni égaliseur actif, les
//!   blocs passent intacts.
//! - Anti-pop : pause, déplacement, saut et arrêt attendent qu'un fondu (PCM) ou du silence
//!   (DoP) ait été joué avant de vider la carte ; en pause, la carte reçoit du silence
//!   (0x69 en DoP : le DAC garde le DSD) ; au démarrage d'un flux DoP, un silence d'amorce
//!   laisse le DAC reconnaître le DSD. Les silences ne comptent pas dans la position.
//! - DSD : tampon vide (disque lent, piste suivante longue à ouvrir), la carte reçoit du
//!   silence DSD au lieu de rien, et un saut ou un déplacement ne coupe pas le flux : le DAC
//!   ne décroche jamais. Un silence dû à la lecture est signalé (`BufferUnderrun`).
//! - Boucle : chaque bloc note les retours au début ; la position y revient quand on les
//!   entend. Boucle changée en cours de route : ce qui est décodé jusque-là où l'ancien et
//!   le nouveau chemin se séparent est gardé, la suite est jetée. Si elle est déjà dans la
//!   carte, la lecture est reprise là où on l'entend.
//! - Après un arrêt ou la fin de la file, la sortie reste ouverte le temps de
//!   `keep_output_after_stop` (en DoP, avec du silence DSD) : une lecture relancée repart
//!   aussitôt, sans rouvrir le DAC.

use super::audio_player::{PlaybackChain, PlaybackState, PlayerCommand, PlayerEvent, PlayerStatus, clamp_speed};
use super::decode_thread::{DecodeCommand, LoopPlace, RingState};
use super::equalizer_stage::EqualizerStage;
use super::loop_range::LoopRange;
use super::play_queue::{QueueItemId, SharedQueue, lock};
use super::player_events::EventHub;
use super::player_options::{KeepOutput, MultichannelDsd, PlayerOptions};
use super::sample_chunk::{ChunkData, ChunkKind, SampleChunk, TrackInfo};
use super::spsc_queue::{Consumer, Producer};
use super::track_source::OutputPlan;
use crate::decoder::{AudioBlock, AudioPlanes, AudioSpec, SampleFormat};
use crate::dsp::TimeStretcher;
use crate::output::{AudioOutput, HardwareFormat, OutputFallback, OutputOptions, OutputState, open_audio_output};
use crate::tags::Tags;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Ouverture d'une sortie pour le format d'une piste. Une sortie de l'application (réseau,
/// enregistrement…) ou une enveloppe de celle du système (réservation du périphérique,
/// formats écartés) : un format refusé par `Unsupported` est converti par le lecteur
/// (DSD → PCM, multicanal → stéréo, autre fréquence quand `strict_exclusive` est demandé).
pub type OutputOpener = Arc<dyn Fn(AudioSpec, &OutputOptions) -> io::Result<Box<dyn AudioOutput>> + Send + Sync>;

/// Sortie du système : WASAPI, ALSA ou CoreAudio (`open_audio_output`).
pub fn system_opener() -> OutputOpener {
    Arc::new(open_audio_output)
}

/// Rampe du volume.
const VOLUME_RAMP_MILLIS: u32 = 10;
/// Fondus anti-pop.
const FADE_MILLIS: u32 = 5;
/// Trames traitées au plus d'un coup quand un gain s'applique (latence des ordres).
const GAIN_BLOCK: usize = 1024;
/// Silence écrit d'un coup (pause, attente).
const SILENCE_MILLIS: u32 = 10;
/// Attente maximale de la fin d'un fondu par la carte.
const DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
/// En deçà, « précédente » change de piste ; au-delà, elle revient au début de la piste.
const PREVIOUS_RESTARTS_AFTER: f64 = 3.0;
/// DSD sur un tampon vide : la carte garde au moins ceci (ou deux périodes) d'avance en
/// silence.
const DSD_KEEPALIVE_MILLIS: u64 = 40;
/// Silence dû à la lecture signalé à partir de cette durée.
const MIN_UNDERRUN: Duration = Duration::from_millis(300);
/// Reprises après une sortie perdue, au plus, sur cette durée ; au-delà, l'erreur remonte.
const MAX_RECOVERIES: usize = 3;
const RECOVERY_WINDOW: Duration = Duration::from_secs(30);
/// Fin de boucle posée là où on vient de passer, à cette distance au plus (en secondes) :
/// retour au début tout de suite. Au-delà, la piste va jusqu'à sa fin.
const JUST_PASSED: f64 = 1.0;

/// Portion du flux écrit appartenant à une piste ; positions en trames écrites depuis le
/// dernier vidage (silences compris).
/// Un changement de vitesse ou un retour au début de la boucle coupe la piste en deux
/// segments (sans annonce de début ni de fin).
struct Segment {
    track: Arc<TrackInfo>,
    start_written: u64,
    base_frame: u64,
    /// Trames de la piste par trame écrite.
    speed: f64,
    /// Commence par un retour au début de la boucle.
    looped: bool,
}

/// Prochaine trame à écrire : sa lecture, son rang dans cette lecture, sa place dans la piste.
struct Cursor {
    track: Arc<TrackInfo>,
    rank: u64,
    frame: u64,
}

impl Cursor {
    fn new(chunk: &SampleChunk, offset: usize) -> Option<Self> {
        let track = Arc::clone(chunk.track.as_ref()?);
        Some(Self { track, rank: chunk.first + offset as u64, frame: chunk.frame_at(offset) })
    }
}

/// Fin des blocs d'avant l'époque `epoch` pour la lecture `instance` : la boucle a changé.
struct Cut {
    epoch: u64,
    instance: u64,
    rank: u64,
}

#[derive(Default)]
struct Timeline {
    segments: VecDeque<Segment>,
    written: u64,
    /// Trames jouées par trame matérielle (16 en DoP).
    ratio: u64,
    /// Silences écrits (début, longueur) : hors de la position.
    gaps: Vec<(u64, u64)>,
    /// Tags du flux à annoncer quand la trame écrite à cette position sera entendue.
    tags: VecDeque<(u64, Arc<TrackInfo>, Arc<Tags>)>,
}

impl Timeline {
    fn new(ratio: u64) -> Self {
        Self { ratio, ..Self::default() }
    }

    /// Nouvelle lecture sur un flux qui continue (sans vidage) : ce qui est déjà écrit est
    /// du silence, les positions restent alignées sur l'horloge de la sortie.
    fn continuing(ratio: u64, written: u64) -> Self {
        let gaps = if written > 0 { vec![(0, written)] } else { Vec::new() };
        Self { ratio, written, gaps, ..Self::default() }
    }

    /// Ajoute `len` trames de silence ; collé au précédent, il l'allonge.
    fn push_gap(&mut self, len: u64) {
        match self.gaps.last_mut() {
            Some((start, previous)) if *start + *previous == self.written => *previous += len,
            _ => self.gaps.push((self.written, len)),
        }
        self.written += len;
    }

    /// Trames d'audio parmi les `written` premières trames écrites.
    fn audio_at(&self, written: u64) -> u64 {
        let silence: u64 = self.gaps.iter().map(|&(start, len)| len.min(written.saturating_sub(start))).sum();
        written - silence
    }

    /// Segment entendu quand `played` trames sont jouées, et si la musique écrite depuis en
    /// est la suite directe (ni retour au début, ni autre piste).
    fn heard(&self, played: u64) -> Option<(&Segment, bool)> {
        let index = self.segments.iter().rposition(|segment| segment.start_written <= played).unwrap_or(0);
        let heard = self.segments.get(index)?;
        let direct = self.segments.iter().skip(index + 1).all(|next| !next.looped && next.track.id == heard.track.id);
        Some((heard, direct))
    }

    /// Trame de la piste de `segment` atteinte quand `written` trames sont écrites.
    fn frame_at(&self, segment: &Segment, written: u64) -> u64 {
        let audio = self.audio_at(written).saturating_sub(self.audio_at(segment.start_written));
        segment.base_frame + if segment.speed == 1.0 { audio } else { (audio as f64 * segment.speed) as u64 }
    }
}

/// Étireur de la vitesse et ses tampons, pour une fréquence et un nombre de canaux.
struct Stretch {
    rate: u32,
    channels: usize,
    stretcher: TimeStretcher,
    /// Morceau source entrelacé, puis son étiré (entrelacé et par canal).
    input: Vec<f32>,
    output: Vec<f32>,
    planes: Vec<Vec<f32>>,
}

impl Stretch {
    fn new(rate: u32, channels: usize) -> Self {
        Self {
            rate,
            channels,
            stretcher: TimeStretcher::new(rate, channels),
            input: Vec::with_capacity(GAIN_BLOCK * channels),
            output: vec![0.0; GAIN_BLOCK * channels],
            planes: vec![Vec::with_capacity(GAIN_BLOCK); channels],
        }
    }
}

/// Gain en cours de rampe ; sa longueur en trames se fixe à la première écriture (la
/// fréquence n'est pas toujours connue quand elle est demandée).
#[derive(Clone, Copy)]
struct Ramp {
    from: f32,
    to: f32,
    millis: u32,
    total: usize,
    elapsed: usize,
}

impl Ramp {
    /// Gain au milieu de la trame `index` : jamais exactement le départ ni l'arrivée.
    fn gain(&self, index: usize) -> f32 {
        let progress = (((self.elapsed + index) as f32 + 0.5) / self.total.max(1) as f32).min(1.0);
        self.from + (self.to - self.from) * progress
    }
}

/// Ce qui suit un fondu de sortie, une fois joué.
#[derive(Debug, Clone, PartialEq)]
enum Deferred {
    Pause,
    Stop,
    /// Lecture de `item` à `frame` ; `heard` : déplacement dans la piste entendue (pas
    /// d'annonce de début).
    Start { item: QueueItemId, frame: u64, heard: bool },
    /// Fin de la file entendue (DoP gardé : sans vider la carte).
    Finish,
}

enum Quiesce {
    None,
    /// Fondu vers le silence en cours d'écriture.
    Fading(Deferred),
    /// Le fondu est écrit ; on attend que la carte l'ait joué (en écrivant du silence).
    Draining { action: Deferred, until: u64, since: Instant },
}

/// Tampon vide alors qu'une piste joue : depuis quand, et ce que la carte avait encore à
/// jouer à ce moment.
struct Starved {
    since: Instant,
    queued: Duration,
}

/// Résultat de l'ouverture d'une sortie pour un format.
enum Opened {
    Ready(Box<dyn AudioOutput>),
    /// La piste doit être reprise convertie ; `Some` : sortie déjà ouverte pour ce format.
    Renegotiate(OutputPlan, Option<(AudioSpec, Box<dyn AudioOutput>)>),
}

pub(super) struct OutputThread {
    commands: Receiver<PlayerCommand>,
    decode: Sender<DecodeCommand>,
    events: Arc<EventHub>,
    status: Arc<Mutex<PlayerStatus>>,
    queue: SharedQueue,
    filled: Consumer<SampleChunk>,
    free: Producer<SampleChunk>,
    ring: Arc<RingState>,
    options: PlayerOptions,
    opener: OutputOpener,
    output: Option<Box<dyn AudioOutput>>,
    output_spec: Option<AudioSpec>,
    generation: u64,
    epoch: u64,
    /// Lecture gardée malgré le changement d'époque (celle qu'on entend).
    keep: Option<u64>,
    /// Une lecture est en cours ou attendue (des blocs vont arriver).
    active: bool,
    paused: bool,
    /// Pause du périphérique lui-même (sans anti-pop).
    hard_paused: bool,
    quiesce: Quiesce,
    timeline: Timeline,
    chunk: Option<SampleChunk>,
    offset: usize,
    /// Entrée dont le prochain début ne s'annonce pas (déplacement).
    quiet_item: Option<QueueItemId>,
    /// Dernière lecture demandée au décodage (entrée, trame) : rejouée si la file change
    /// avant qu'on l'entende.
    last_start: Option<(QueueItemId, u64)>,
    /// Boucles posées, par entrée de la file.
    loops: HashMap<QueueItemId, LoopRange>,
    cursor: Option<Cursor>,
    cuts: Vec<Cut>,
    /// Dernier retour au début noté (lecture, rang) : une seule fois chacun.
    last_jump: Option<(u64, u64)>,
    /// Silence DoP d'amorce à écrire avant la prochaine musique.
    need_preroll: bool,
    /// Déplacement demandé avant le premier bloc (juste après la lecture).
    pending_seek: Option<f64>,
    volume: f32,
    gain: f32,
    ramp: Option<Ramp>,
    scratch: Vec<Vec<f32>>,
    silence: Option<(AudioSpec, ChunkData, usize)>,
    equalizer: EqualizerStage,
    /// Dernier `equalizer_active` publié.
    equalizer_heard: bool,
    /// Vitesse de lecture (1 : normale, sans traitement).
    speed: f32,
    stretch: Option<Stretch>,
    /// Vitesse appliquée à la fin du fondu de sortie en cours (bascule avec ou sans
    /// étirement : le son saute, d'où le fondu).
    pending_speed: Option<f32>,
    /// Pause d'une sortie à tampon profond, ou pause prolongée qui a rendu la sortie :
    /// (entrée, trame entendue, fréquence) d'où repartir.
    resume_at: Option<(QueueItemId, u64, u32)>,
    /// Début de la pause en cours (option `release_after_pause`).
    paused_since: Option<Instant>,
    /// Instants des dernières reprises après une sortie perdue.
    recoveries: Vec<Instant>,
    /// La carte n'a plus que du silence DoP (attente jouée jusqu'au bout) : la prochaine
    /// lecture continue le flux sans le vider.
    silent_output: bool,
    /// Tampon vide en pleine lecture (signalé au retour de la musique).
    starved: Option<Starved>,
    /// Sortie gardée ouverte après un arrêt, jusqu'à cette échéance.
    idle_until: Option<Instant>,
}

impl OutputThread {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        commands: Receiver<PlayerCommand>,
        decode: Sender<DecodeCommand>,
        events: Arc<EventHub>,
        status: Arc<Mutex<PlayerStatus>>,
        queue: SharedQueue,
        filled: Consumer<SampleChunk>,
        free: Producer<SampleChunk>,
        ring: Arc<RingState>,
        options: PlayerOptions,
        opener: OutputOpener,
    ) -> Self {
        let volume = options.volume.clamp(0.0, 1.0);
        let equalizer = EqualizerStage::new(options.equalizer.clone());
        let speed = clamp_speed(options.speed);
        Self {
            commands,
            decode,
            events,
            status,
            queue,
            filled,
            free,
            ring,
            options,
            opener,
            output: None,
            output_spec: None,
            generation: 0,
            epoch: 0,
            keep: None,
            active: false,
            paused: false,
            hard_paused: false,
            quiesce: Quiesce::None,
            timeline: Timeline::default(),
            chunk: None,
            offset: 0,
            quiet_item: None,
            last_start: None,
            loops: HashMap::new(),
            cursor: None,
            cuts: Vec::new(),
            last_jump: None,
            need_preroll: false,
            pending_seek: None,
            volume,
            gain: volume,
            ramp: None,
            scratch: Vec::new(),
            silence: None,
            equalizer,
            equalizer_heard: false,
            speed,
            stretch: None,
            pending_speed: None,
            resume_at: None,
            paused_since: None,
            recoveries: Vec::new(),
            silent_output: false,
            starved: None,
            idle_until: None,
        }
    }

    fn emit(&self, event: PlayerEvent) {
        self.events.publish(event);
    }

    fn publish(&self, change: impl FnOnce(&mut PlayerStatus)) {
        change(&mut self.status.lock().unwrap_or_else(PoisonError::into_inner));
    }

    fn send(&self, command: DecodeCommand) {
        let _ = self.decode.send(command);
        self.ring.wake_decoder();
    }

    pub(super) fn run(mut self) {
        loop {
            // Sortie gardée en DoP : le silence DSD continue, il faut écrire.
            let idle_dop = !self.active && self.idle_until.is_some() && self.is_dop();
            let waiting = (!self.active && !idle_dop) || (self.hard_paused && matches!(self.quiesce, Quiesce::None));
            let command = if waiting {
                match self.next_deadline() {
                    // Pause prolongée ou sortie gardée : on attend l'ordre suivant jusqu'à l'échéance au plus.
                    Some(deadline) => match self.commands.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                        Ok(command) => Some(command),
                        Err(RecvTimeoutError::Timeout) => {
                            self.deadline_reached();
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => Some(PlayerCommand::Shutdown),
                    },
                    None => Some(self.commands.recv().unwrap_or(PlayerCommand::Shutdown)),
                }
            } else {
                match self.commands.try_recv() {
                    Ok(command) => Some(command),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => Some(PlayerCommand::Shutdown),
                }
            };
            if let Some(command) = command {
                if command == PlayerCommand::Shutdown {
                    break;
                }
                if let Err(error) = self.handle(command)
                    && !self.recover(&error)
                {
                    self.fail(error);
                }
                continue;
            }
            if let Err(error) = self.step()
                && !self.recover(&error)
            {
                self.fail(error);
            }
        }
        self.send(DecodeCommand::Shutdown);
        self.release_output();
        self.events.close();
    }

    // ----- Ordres -----

    fn handle(&mut self, command: PlayerCommand) -> io::Result<()> {
        match command {
            PlayerCommand::Start { item, frame } => {
                self.active = true;
                self.idle_until = None;
                self.request(Deferred::Start { item, frame, heard: false })?;
            }
            PlayerCommand::QueueChanged => self.queue_changed(),
            PlayerCommand::Next => match self.audible_item().and_then(|item| self.following(item)) {
                Some(next) => self.request(Deferred::Start { item: next, frame: 0, heard: false })?,
                None if self.active => self.request(Deferred::Stop)?,
                None => {}
            },
            PlayerCommand::Previous => {
                let Some(current) = self.audible_item() else { return Ok(()) };
                let position = self.status.lock().unwrap_or_else(PoisonError::into_inner).position_seconds;
                let previous = lock(&self.queue).before(current).map(|item| item.id);
                match previous {
                    Some(previous) if position < PREVIOUS_RESTARTS_AFTER => self.request(Deferred::Start { item: previous, frame: 0, heard: false })?,
                    _ => self.request(Deferred::Start { item: current, frame: 0, heard: true })?,
                }
            }
            PlayerCommand::Pause => {
                if self.active && !self.paused {
                    self.request(Deferred::Pause)?;
                }
            }
            PlayerCommand::Resume => self.resume()?,
            PlayerCommand::Seek(seconds) => {
                // Flux en direct : rien à atteindre.
                if self.timeline.segments.front().is_some_and(|segment| segment.track.live) {
                    return Ok(());
                }
                let seconds = seconds.max(0.0);
                // En pause sur un tampon profond : la reprise partira de là.
                if let Some((_, frame, rate)) = self.resume_at.as_mut().filter(|(_, _, rate)| *rate > 0) {
                    *frame = (seconds * f64::from(*rate)) as u64;
                    self.publish(|status| status.position_seconds = seconds);
                    return Ok(());
                }
                let target = self.timeline.segments.front().map(|segment| (segment.track.item, segment.track.spec.sample_rate)).or_else(|| self.last_start.map(|(item, _)| (item, 0)));
                if let Some((item, rate)) = target {
                    if rate == 0 {
                        // Rien d'entendu encore : la position sera convertie au premier bloc.
                        self.pending_seek = Some(seconds);
                        return Ok(());
                    }
                    let frame = (seconds * f64::from(rate)) as u64;
                    self.request(Deferred::Start { item, frame, heard: true })?;
                    self.publish(|status| status.position_seconds = seconds);
                }
            }
            PlayerCommand::Stop => {
                if self.active {
                    self.request(Deferred::Stop)?;
                }
            }
            PlayerCommand::SetVolume(volume) => {
                let volume = volume.clamp(0.0, 1.0);
                self.volume = volume;
                if !self.paused && !matches!(self.quiesce, Quiesce::Fading(_)) && self.pending_speed.is_none() {
                    self.ramp_to(volume, VOLUME_RAMP_MILLIS);
                }
                self.publish(|status| status.volume = volume);
            }
            PlayerCommand::SetReplayGain(settings) => {
                self.options.replay_gain = settings;
                self.send(DecodeCommand::SetReplayGain(settings));
                // Appliqué tout de suite : la piste entendue est reprise là où on l'entend.
                if let Some(segment) = self.timeline.segments.front() {
                    let item = segment.track.item;
                    let frame = self.heard_frame();
                    self.request(Deferred::Start { item, frame, heard: true })?;
                }
            }
            PlayerCommand::SetCrossfade(settings) => {
                self.options.crossfade = settings;
                self.send(DecodeCommand::SetCrossfade(settings));
            }
            PlayerCommand::SetEqualizer(settings) => {
                self.equalizer.set(settings.clone());
                self.options.equalizer = settings.clone();
                let active = self.equalizer.is_active(self.output_spec);
                self.equalizer_heard = active;
                self.publish(|status| {
                    status.equalizer = settings;
                    status.equalizer_active = active;
                });
            }
            PlayerCommand::SetSpeed(speed) => self.set_speed(speed),
            PlayerCommand::SetLoop { item, range } => self.set_loop(item, range)?,
            PlayerCommand::ReleaseOutput => {
                if !self.active {
                    self.end_idle();
                } else if self.paused && self.output.is_some() && matches!(self.quiesce, Quiesce::None) {
                    self.release_paused_output();
                }
            }
            PlayerCommand::Shutdown => {}
        }
        Ok(())
    }

    /// Boucle posée, déplacée ou retirée (`None`) sur l'entrée `item`.
    fn set_loop(&mut self, item: QueueItemId, range: Option<LoopRange>) -> io::Result<()> {
        {
            let queue = lock(&self.queue);
            self.loops.retain(|id, _| queue.index_of(*id).is_some());
        }
        let before = self.loops.get(&item).copied();
        if before == range {
            return Ok(());
        }
        match range {
            Some(range) => self.loops.insert(item, range),
            None => self.loops.remove(&item),
        };
        self.publish(|status| {
            if status.item == Some(item) {
                status.loop_range = range;
            }
        });
        let later = DecodeCommand::SetLoop { item, range, place: LoopPlace::Unheard };
        // Rien ne joue, ou une autre lecture arrive : elle prendra la boucle en partant.
        let leaving = matches!(&self.quiesce, Quiesce::Fading(action) | Quiesce::Draining { action, .. } if *action != Deferred::Pause);
        if !self.active || leaving {
            self.send(later);
            return Ok(());
        }
        // En pause sur une sortie vidée ou rendue : la reprise partira de la bonne place.
        if let Some((waiting, frame, rate)) = self.resume_at {
            self.send(later);
            if let Some(start) = range.filter(|_| waiting == item).and_then(|range| passed(range, frame as f64 / f64::from(rate))) {
                self.resume_at = Some((item, (start * f64::from(rate)).round() as u64, rate));
                self.publish(|status| status.position_seconds = start);
                self.returned(item, start);
            }
            return Ok(());
        }
        let Some(cursor) = self.cursor.as_ref() else {
            self.send(later);
            return self.loop_before_sound(item);
        };
        if cursor.track.live {
            self.send(later);
            return Ok(());
        }
        let track = Arc::clone(&cursor.track);
        let (rank, frame) = (cursor.rank, cursor.frame);
        if matches!(self.quiesce, Quiesce::None)
            && let Some(target) = self.loop_restart(item, range, before)
        {
            self.send(later);
            self.restart_at(item, target, track.spec.sample_rate)?;
            if let Some(start) = range.map(|range| range.start).filter(|_| track.loop_frames(range).is_some_and(|(start, _)| start == target)) {
                self.returned(item, start);
            }
            return Ok(());
        }
        self.epoch += 1;
        let (epoch, keep) = (self.epoch, track.id);
        self.keep = Some(keep);
        if track.item != item {
            self.send(DecodeCommand::SetLoop { item, range, place: LoopPlace::After { epoch, keep } });
            return Ok(());
        }
        // L'ancien et le nouveau chemin sont les mêmes jusqu'à la première fin rencontrée.
        let end = track.total_frames.unwrap_or(u64::MAX);
        let stop = |range: Option<LoopRange>| track.loop_frames(range).and_then(|(_, end)| end).filter(|&end| frame < end).unwrap_or(end);
        let mut split = stop(before).min(stop(range));
        if before.is_none()
            && let Some(fade) = self.crossfade_start(&track)
        {
            split = split.min(fade);
        }
        // 100 ms de moins : les filtres ont lu un peu au-delà. Une trame DoP compte 16 bits.
        let mut kept = split.saturating_sub(frame).saturating_sub(u64::from(track.spec.sample_rate) / 10);
        if track.spec.format == SampleFormat::Dsd {
            kept &= !15;
        }
        let cut = rank.saturating_add(kept);
        self.cuts.push(Cut { epoch, instance: keep, rank: cut });
        if let Some(mut chunk) = self.chunk.take() {
            self.clip(&mut chunk);
            self.chunk = Some(chunk);
        }
        self.send(DecodeCommand::SetLoop { item, range, place: LoopPlace::Written { epoch, instance: keep, cut, frame: frame.saturating_add(kept) } });
        Ok(())
    }

    /// Annonce un retour à A demandé par la pose de la boucle, sans attendre B.
    fn returned(&self, item: QueueItemId, position_seconds: f64) {
        let path = lock(&self.queue).items.iter().find(|entry| entry.id == item).map(|entry| entry.path.clone());
        if let Some(path) = path {
            self.events.publish(PlayerEvent::Looped { item, path, position_seconds });
        }
    }

    /// Boucle changée avant le premier son : la lecture demandée repart avec elle.
    fn loop_before_sound(&mut self, item: QueueItemId) -> io::Result<()> {
        let Some((asked, frame)) = self.last_start.filter(|(asked, _)| *asked == item && self.timeline.segments.is_empty()) else { return Ok(()) };
        let (seek, paused, heard) = (self.pending_seek, self.paused, self.quiet_item == Some(item));
        self.execute(Deferred::Start { item: asked, frame, heard })?;
        self.pending_seek = seek;
        if paused {
            self.paused = true;
            self.publish(|status| status.state = PlaybackState::Paused);
        }
        Ok(())
    }

    /// Trame d'où reprendre `item` quand sa nouvelle boucle ne peut pas suivre son cours : la
    /// fin vient d'être passée, ou ce qui la suit est déjà dans la carte.
    fn loop_restart(&self, item: QueueItemId, range: Option<LoopRange>, before: Option<LoopRange>) -> Option<u64> {
        let range = range?;
        let written = self.cursor.as_ref()?;
        let played = self.played_frames();
        let (heard, direct) = self.timeline.heard(played)?;
        let track = &heard.track;
        if track.item != item {
            return None;
        }
        let (start, end) = track.loop_frames(Some(range))?;
        let frame = self.timeline.frame_at(heard, played);
        let rate = f64::from(track.spec.sample_rate.max(1));
        if passed(range, frame as f64 / rate).is_some() {
            return Some(start);
        }
        let next_track = track.id != written.track.id;
        let crossed = direct && end.is_some_and(|end| frame < end && end <= written.frame);
        let fading = before.is_none() && self.crossfade_start(track).is_some_and(|start| start < written.frame);
        (next_track || crossed || fading).then_some(frame)
    }

    /// Début du fondu enchaîné vers la piste suivante.
    fn crossfade_start(&self, track: &TrackInfo) -> Option<u64> {
        let fade = self.options.crossfade.filter(|_| track.spec.format != SampleFormat::Dsd)?;
        let length = u64::from(fade.duration_ms) * u64::from(track.spec.sample_rate) / 1000;
        Some(track.total_frames?.saturating_sub(length))
    }

    /// Reprend `item` à `frame` avec sa nouvelle boucle ; en pause, à la reprise.
    fn restart_at(&mut self, item: QueueItemId, frame: u64, rate: u32) -> io::Result<()> {
        if self.paused {
            let generation = self.next_generation();
            self.send(DecodeCommand::Stop { generation });
            self.timeline.segments.clear();
            self.last_start = Some((item, frame));
            self.resume_at = Some((item, frame, rate));
        } else {
            self.request(Deferred::Start { item, frame, heard: true })?;
        }
        self.publish(|status| status.position_seconds = frame as f64 / f64::from(rate.max(1)));
        Ok(())
    }

    /// Raccourcit un bloc décodé avant un changement de boucle ; faux s'il ne reste rien.
    fn clip(&self, chunk: &mut SampleChunk) -> bool {
        let instance = chunk.track.as_ref().map(|track| track.id);
        let limit = self.cuts.iter().filter(|cut| chunk.epoch < cut.epoch && Some(cut.instance) == instance).map(|cut| cut.rank).min();
        let Some(limit) = limit else { return true };
        chunk.frames = chunk.frames.min(limit.saturating_sub(chunk.first) as usize);
        chunk.frames > 0
    }

    /// Note les retours au début de la boucle parmi les trames `from..=to` du bloc courant ;
    /// `written` : trames écrites quand `from` a été atteinte.
    fn note_jumps(&mut self, from: usize, to: usize, written: u64) {
        let Some(chunk) = self.chunk.as_ref().filter(|chunk| !chunk.jumps.is_empty()) else { return };
        let Some(track) = chunk.track.as_ref() else { return };
        let speed = self.segment_speed(track);
        for &(at, frame) in chunk.jumps.iter().filter(|(at, _)| (from..=to).contains(at)) {
            let mark = Some((track.id, chunk.first + at as u64));
            if std::mem::replace(&mut self.last_jump, mark) == mark {
                continue;
            }
            let start_written = if at == to { self.timeline.written } else { written + (at - from) as u64 };
            self.timeline.segments.push_back(Segment { track: Arc::clone(track), start_written, base_frame: frame, speed, looped: true });
        }
    }

    /// Nouvelle vitesse. Entre deux vitesses étirées, le son continue sans raccord ; une
    /// bascule avec ou sans étirement se fait sous un fondu anti-pop.
    fn set_speed(&mut self, speed: f32) {
        let speed = clamp_speed(speed);
        self.options.speed = speed;
        self.publish(|status| status.speed = speed);
        let toggles = (speed == 1.0) != (self.pending_speed.unwrap_or(self.speed) == 1.0);
        let pcm = self.timeline.segments.back().is_some_and(|segment| segment.track.spec.format != SampleFormat::Dsd);
        let playing = self.output.as_ref().is_some_and(|output| output.state() == OutputState::Playing) && !self.paused;
        if self.pending_speed.is_some() || (toggles && pcm && playing && self.options.anti_pop && matches!(self.quiesce, Quiesce::None)) {
            if self.pending_speed.replace(speed).is_none() {
                self.ramp_to(0.0, FADE_MILLIS);
            }
            return;
        }
        self.apply_speed(speed);
    }

    /// Fin du fondu d'une bascule de vitesse : la nouvelle s'applique, le son revient.
    fn finish_speed_fade(&mut self) {
        if self.ramp.is_some() {
            return;
        }
        let Some(speed) = self.pending_speed.take() else { return };
        self.apply_speed(speed);
        if !self.paused && matches!(self.quiesce, Quiesce::None) {
            self.ramp_to(self.volume, FADE_MILLIS);
        }
    }

    /// Nouvelle vitesse, entendue dès la prochaine écriture ; ce qui est déjà écrit garde
    /// l'ancienne (la piste continue dans un nouveau segment).
    fn apply_speed(&mut self, speed: f32) {
        if speed == self.speed {
            return;
        }
        self.speed = speed;
        if speed == 1.0 {
            // Retour à la normale : le son retenu par l'étireur est abandonné.
            self.reset_stretch();
        }
        let written = self.timeline.written;
        let Some(back) = self.timeline.segments.back() else { return };
        let segment_speed = self.segment_speed(&back.track);
        if back.speed == segment_speed {
            return;
        }
        if written <= back.start_written {
            if let Some(back) = self.timeline.segments.back_mut() {
                back.speed = segment_speed;
            }
            return;
        }
        let split = Segment { track: Arc::clone(&back.track), start_written: written, base_frame: self.timeline.frame_at(back, written), speed: segment_speed, looped: false };
        self.timeline.segments.push_back(split);
    }

    /// Vitesse appliquée à une piste : jamais d'étirement en DSD.
    fn segment_speed(&self, track: &TrackInfo) -> f64 {
        if track.spec.format == SampleFormat::Dsd { 1.0 } else { f64::from(self.speed) }
    }

    fn reset_stretch(&mut self) {
        if let Some(stretch) = self.stretch.as_mut() {
            stretch.stretcher.reset();
        }
    }

    fn audible_item(&self) -> Option<QueueItemId> {
        self.timeline.segments.front().map(|segment| segment.track.item).or_else(|| self.last_start.map(|(item, _)| item))
    }

    fn following(&self, item: QueueItemId) -> Option<QueueItemId> {
        let queue = lock(&self.queue);
        let index = queue.index_of(item)?;
        // « Suivante » demandée : la répétition d'une seule piste ne retient pas l'utilisateur.
        queue.items.get(index + 1).or(if queue.repeat == super::RepeatMode::All { queue.items.first() } else { None }).map(|item| item.id)
    }

    /// Exécute `action` tout de suite, ou après un fondu de sortie (anti-pop).
    fn request(&mut self, action: Deferred) -> io::Result<()> {
        let playing = self.output.as_ref().is_some_and(|output| output.state() == OutputState::Playing) && !self.paused;
        // Tampon profond : le fondu ne s'entendrait qu'après lui, on vide tout de suite.
        if !self.options.anti_pop || !playing || self.is_deep() {
            return self.execute(action);
        }
        match &mut self.quiesce {
            Quiesce::None => {}
            // La file s'achève : rien à mettre en pause.
            Quiesce::Draining { action: Deferred::Finish, .. } if action == Deferred::Pause => return Ok(()),
            // Un fondu est déjà en cours : la dernière demande l'emporte.
            Quiesce::Fading(pending) | Quiesce::Draining { action: pending, .. } => {
                *pending = action;
                return Ok(());
            }
        }
        if self.is_dop() {
            if action == Deferred::Pause {
                return self.execute(action);
            }
            // DoP : pas de fondu possible ; du silence est joué avant de vider la carte.
            self.quiesce = Quiesce::Draining { action, until: self.timeline.written, since: Instant::now() };
        } else {
            self.ramp_to(0.0, FADE_MILLIS);
            self.quiesce = Quiesce::Fading(action);
        }
        Ok(())
    }

    fn execute(&mut self, action: Deferred) -> io::Result<()> {
        self.quiesce = Quiesce::None;
        self.starved = None;
        let silent = std::mem::take(&mut self.silent_output);
        if action != Deferred::Pause {
            self.resume_at = None;
        }
        // Le son repart ou s'arrête : la vitesse attendue s'applique sans fondu.
        if let Some(speed) = self.pending_speed.take() {
            self.apply_speed(speed);
        }
        self.paused_since = (action == Deferred::Pause).then(Instant::now);
        match action {
            Deferred::Pause if self.is_deep() => self.deep_pause()?,
            Deferred::Pause => {
                self.paused = true;
                if !self.options.anti_pop
                    && let Some(output) = self.output.as_mut()
                {
                    output.pause()?;
                    self.hard_paused = true;
                }
                self.publish(|status| status.state = PlaybackState::Paused);
            }
            Deferred::Stop => {
                let generation = self.next_generation();
                self.send(DecodeCommand::Stop { generation });
                let hold = self.keep_duration();
                self.stop_playback(hold, silent);
            }
            Deferred::Finish => {
                // DoP : la fin est entendue, le silence DSD continue sur la sortie gardée.
                self.update_timeline()?;
                self.end_segments();
                let written = self.timeline.written;
                self.timeline = Timeline::continuing(self.timeline.ratio.max(1), written);
                self.idle_until = Some(Instant::now() + self.keep_duration());
                self.end_queue();
            }
            Deferred::Start { item, frame, heard } => {
                let generation = self.next_generation();
                // DoP qui ne joue plus que du silence : le flux continue pendant l'ouverture
                // de la piste, le DAC garde le DSD.
                let keep_stream = silent && self.output.as_ref().is_some_and(|output| output.state() == OutputState::Playing);
                if !keep_stream && let Some(output) = self.output.as_mut() {
                    output.flush()?;
                }
                // Signal discontinu : la mémoire des filtres ne vaut plus.
                self.equalizer.reset();
                self.reset_stretch();
                let ratio = self.timeline.ratio.max(1);
                self.timeline = if keep_stream { Timeline::continuing(ratio, self.timeline.written) } else { Timeline::new(ratio) };
                self.need_preroll = !keep_stream;
                self.paused = false;
                self.hard_paused = false;
                self.active = true;
                self.pending_seek = None;
                self.quiet_item = heard.then_some(item);
                self.last_start = Some((item, frame));
                // Reprise en cours de piste : fondu d'entrée.
                if frame > 0 && self.options.anti_pop {
                    self.gain = 0.0;
                    self.ramp_to(self.volume, FADE_MILLIS);
                } else {
                    self.gain = self.volume;
                    self.ramp = None;
                }
                lock(&self.queue).current = Some(item);
                let epoch = self.epoch;
                self.send(DecodeCommand::Start { generation, epoch, item, frame, plan: None });
                self.publish(|status| status.state = PlaybackState::Playing);
            }
        }
        Ok(())
    }

    fn resume(&mut self) -> io::Result<()> {
        if !self.paused {
            return Ok(());
        }
        if let Some((item, frame, _)) = self.resume_at.take() {
            return self.execute(Deferred::Start { item, frame, heard: true });
        }
        self.paused = false;
        if self.hard_paused {
            self.hard_paused = false;
            if let Some(output) = self.output.as_mut() {
                output.resume()?;
            }
        } else if self.options.anti_pop && !self.is_dop() {
            self.gain = 0.0;
            self.ramp_to(self.volume, FADE_MILLIS);
        }
        self.publish(|status| status.state = PlaybackState::Playing);
        Ok(())
    }

    /// La file a changé : les blocs déjà décodés d'avance après la piste entendue peuvent
    /// être faux. Nouvelle époque ; le décodage reprend après elle si besoin.
    fn queue_changed(&mut self) {
        let Some(segment) = self.timeline.segments.front() else {
            // Rien d'entendu encore : la lecture demandée est relancée sur la nouvelle file.
            if let Some((item, frame)) = self.last_start
                && self.active
            {
                let _ = self.execute(Deferred::Start { item, frame, heard: false });
            }
            return;
        };
        let keep = segment.track.id;
        self.epoch += 1;
        self.keep = Some(keep);
        self.cursor.take_if(|cursor| cursor.track.id != keep);
        // Bloc d'une autre lecture déjà en main : à jeter aussi.
        if self.chunk.as_ref().and_then(|chunk| chunk.track.as_ref()).is_some_and(|track| track.id != keep)
            && let Some(chunk) = self.chunk.take()
        {
            self.recycle(chunk);
            self.offset = 0;
        }
        self.send(DecodeCommand::QueueChanged { epoch: self.epoch, keep });
    }

    fn next_generation(&mut self) -> u64 {
        self.generation += 1;
        self.keep = None;
        self.starved = None;
        self.cursor = None;
        self.cuts.clear();
        if let Some(chunk) = self.chunk.take() {
            self.recycle(chunk);
        }
        self.offset = 0;
        self.generation
    }

    /// Trames jouées par la sortie depuis son dernier vidage.
    fn played_frames(&self) -> u64 {
        self.output.as_ref().and_then(|output| output.played_frames().ok()).unwrap_or(0) * self.timeline.ratio.max(1)
    }

    /// Trame entendue de la piste en tête de la chronologie, tours de boucle compris.
    fn heard_frame(&self) -> u64 {
        let Some(front) = self.timeline.segments.front() else { return 0 };
        let played = self.played_frames();
        let current = self.timeline.segments.iter().take_while(|segment| segment.track.id == front.track.id && segment.start_written <= played).last();
        self.timeline.frame_at(current.unwrap_or(front), played)
    }

    fn recycle(&mut self, chunk: SampleChunk) {
        // File libre pleine (ne devrait pas arriver) : le bloc est simplement libéré.
        let _ = self.free.push(chunk);
        self.ring.wake_decoder();
    }

    /// Pause d'une sortie à tampon profond : ce qui est en vol est jeté, la position
    /// entendue est retenue, le décodage s'arrête ; la reprise relance la lecture de là.
    fn deep_pause(&mut self) -> io::Result<()> {
        let heard = match self.timeline.segments.front() {
            Some(segment) => Some((segment.track.item, self.heard_frame(), segment.track.spec.sample_rate)),
            None => self.last_start.map(|(item, frame)| (item, frame, 0)),
        };
        let generation = self.next_generation();
        self.send(DecodeCommand::Stop { generation });
        if let Some(output) = self.output.as_mut() {
            output.flush()?;
        }
        self.equalizer.reset();
        self.reset_stretch();
        self.timeline = Timeline::new(self.timeline.ratio.max(1));
        self.resume_at = heard;
        self.paused = true;
        self.hard_paused = true;
        let position = heard.filter(|(_, _, rate)| *rate > 0).map(|(_, frame, rate)| frame as f64 / f64::from(rate));
        self.publish(|status| {
            status.state = PlaybackState::Paused;
            if let Some(position) = position {
                status.position_seconds = position;
            }
        });
        Ok(())
    }

    /// Échéance de la pause prolongée : la sortie est encore ouverte, en pause, sans
    /// fondu ni vidage en cours, et l'option est active.
    fn release_deadline(&self) -> Option<Instant> {
        let after = self.options.release_after_pause?;
        let since = self.paused_since?;
        let holding = self.active && self.paused && self.output.is_some() && matches!(self.quiesce, Quiesce::None);
        holding.then(|| since + after)
    }

    /// Prochaine échéance pendant une attente : pause prolongée, ou fin du délai de la
    /// sortie gardée.
    fn next_deadline(&self) -> Option<Instant> {
        self.release_deadline().or(if self.active { None } else { self.idle_until })
    }

    fn deadline_reached(&mut self) {
        if self.release_deadline().is_some() {
            self.release_paused_output();
        } else {
            self.end_idle();
        }
    }

    /// Fin du délai de la sortie gardée (ou rendue à la demande) : fermée.
    fn end_idle(&mut self) {
        self.idle_until = None;
        if !self.active {
            self.release_output();
            self.timeline = Timeline::default();
        }
    }

    /// Délai de garde de la sortie ouverte : exclusif (DoP compris) ou partagé.
    fn keep_duration(&self) -> Duration {
        let KeepOutput { exclusive, shared } = self.options.keep_output_after_stop;
        match self.output.as_ref() {
            Some(output) if output.format().exclusive || output.format().dop => exclusive,
            Some(_) => shared,
            None => Duration::ZERO,
        }
    }

    /// Pause prolongée : la sortie est rendue au système. La position entendue est
    /// retenue comme pour une pause sur tampon profond ; la reprise relance la lecture de
    /// là et rouvre la sortie au premier bloc. Un flux en direct repart du direct.
    fn release_paused_output(&mut self) {
        let heard = self.resume_at.or_else(|| match self.timeline.segments.front() {
            Some(segment) if segment.track.live => Some((segment.track.item, 0, 0)),
            Some(segment) => Some((segment.track.item, self.heard_frame(), segment.track.spec.sample_rate)),
            None => self.last_start.map(|(item, frame)| (item, frame, 0)),
        });
        let generation = self.next_generation();
        self.send(DecodeCommand::Stop { generation });
        self.equalizer.reset();
        self.reset_stretch();
        self.timeline = Timeline::new(self.timeline.ratio.max(1));
        self.release_output();
        self.resume_at = heard;
        // « Suivante » et « Précédente » partent de la piste en pause, pas d'une plus ancienne.
        if let Some((item, frame, _)) = heard {
            self.last_start = Some((item, frame));
        }
        self.hard_paused = true;
        self.paused_since = None;
        let position = heard.filter(|(_, _, rate)| *rate > 0).map(|(_, frame, rate)| frame as f64 / f64::from(rate));
        self.publish(|status| {
            if let Some(position) = position {
                status.position_seconds = position;
            }
        });
    }

    fn is_deep(&self) -> bool {
        self.output.as_ref().is_some_and(|output| output.deep_buffer())
    }

    fn is_dop(&self) -> bool {
        self.output.as_ref().is_some_and(|output| output.format().dop)
    }

    fn ramp_to(&mut self, target: f32, millis: u32) {
        self.ramp = Some(Ramp { from: self.gain, to: target, millis, total: 0, elapsed: 0 });
    }

    // ----- Écriture -----

    /// Une étape : au plus une période écrite (musique ou silence).
    fn step(&mut self) -> io::Result<()> {
        if !self.active && matches!(self.quiesce, Quiesce::None) {
            // Sortie gardée en DoP : silence DSD jusqu'à l'échéance ; une panne la rend.
            if self.idle_until.is_some_and(|until| Instant::now() >= until) || self.write_silence().is_err() {
                self.end_idle();
            }
            return Ok(());
        }
        if let Quiesce::Draining { until, since, .. } = self.quiesce {
            let played = match self.output.as_ref() {
                Some(output) => output.played_frames()?.saturating_mul(self.timeline.ratio.max(1)),
                None => u64::MAX,
            };
            if (played >= until || since.elapsed() > DRAIN_TIMEOUT)
                && let Quiesce::Draining { action, .. } = std::mem::replace(&mut self.quiesce, Quiesce::None)
            {
                self.silent_output = played >= until && self.is_dop();
                return self.execute(action);
            }
            return self.write_silence();
        }
        if self.paused {
            if self.release_deadline().is_some_and(|deadline| Instant::now() >= deadline) {
                self.release_paused_output();
                return Ok(());
            }
            return if self.hard_paused { Ok(()) } else { self.write_silence() };
        }
        if self.chunk.is_none() {
            let Some(mut chunk) = self.filled.pop() else {
                if matches!(self.quiesce, Quiesce::Fading(_)) {
                    // Plus rien à faire décroître : le silence suffit.
                    self.finish_fade();
                    return Ok(());
                }
                self.note_starved()?;
                if self.keeps_dsd_alive()? {
                    return self.write_silence();
                }
                std::thread::park_timeout(Duration::from_millis(2));
                return Ok(());
            };
            let duration = chunk.duration_micros();
            let _ = self.ring.queued_micros.try_update(Ordering::AcqRel, Ordering::Acquire, |value| Some(value.saturating_sub(duration)));
            self.ring.wake_decoder();
            let stale_epoch = chunk.epoch != self.epoch && chunk.track.as_ref().map(|track| track.id) != self.keep;
            if chunk.generation != self.generation || stale_epoch || (chunk.kind == ChunkKind::Audio && !self.clip(&mut chunk)) {
                self.recycle(chunk);
                return Ok(());
            }
            if chunk.kind == ChunkKind::QueueEnd {
                self.starved = None;
                self.recycle(chunk);
                return self.queue_finished();
            }
            let Some(track) = chunk.track.clone() else {
                self.recycle(chunk);
                return Ok(());
            };
            if let Some(seconds) = self.pending_seek.take() {
                // Déplacement demandé avant le premier bloc : la piste est reprise à la position.
                self.recycle(chunk);
                let frame = (seconds * f64::from(track.spec.sample_rate)) as u64;
                return self.execute(Deferred::Start { item: track.item, frame, heard: false });
            }
            if !self.prepare_output(&track, &chunk)? {
                self.recycle(chunk);
                return Ok(());
            }
            self.report_underrun(&track, chunk.start_frame);
            if let Some(tags) = &chunk.tags {
                self.timeline.tags.push_back((self.timeline.written, track, Arc::clone(tags)));
            }
            self.cursor = Cursor::new(&chunk, 0);
            self.chunk = Some(chunk);
            self.offset = 0;
        }
        if self.need_preroll {
            self.need_preroll = false;
            if self.options.anti_pop && self.is_dop() {
                let rate = self.output_spec.map_or(0, |spec| spec.sample_rate);
                let frames = (u64::from(rate) * u64::from(self.options.dop_preroll_ms) / 1000) as usize;
                return self.write_silence_frames(frames);
            }
        }
        let (from, written) = (self.offset, self.timeline.written);
        self.note_jumps(from, from, written);
        self.write_audio()?;
        self.note_jumps(from, self.offset, written);
        self.cursor = self.chunk.as_ref().and_then(|chunk| Cursor::new(chunk, self.offset));
        self.finish_speed_fade();
        if matches!(self.quiesce, Quiesce::Fading(_)) && self.ramp.is_none() {
            self.finish_fade();
        }
        let done = self.chunk.as_ref().is_some_and(|chunk| self.offset >= chunk.frames);
        self.update_timeline()?;
        if done && let Some(chunk) = self.chunk.take() {
            self.recycle(chunk);
        }
        Ok(())
    }

    /// Le fondu de sortie est écrit : attendre que la carte l'ait joué.
    fn finish_fade(&mut self) {
        if let Quiesce::Fading(action) = std::mem::replace(&mut self.quiesce, Quiesce::None) {
            self.quiesce = Quiesce::Draining { action, until: self.timeline.written, since: Instant::now() };
        }
    }

    /// Écrit la suite du bloc courant : telle quelle, ou multipliée par le gain.
    fn write_audio(&mut self) -> io::Result<()> {
        let Some(chunk) = self.chunk.as_ref() else { return Ok(()) };
        let played = chunk.track.as_ref().map(|track| track.spec);
        let equalize = played.is_some_and(|spec| self.equalizer.prepare(spec));
        let heard = self.equalizer.is_active(played);
        if heard != self.equalizer_heard {
            self.equalizer_heard = heard;
            self.publish(|status| status.equalizer_active = heard);
        }
        let Some(output) = self.output.as_mut() else { return Ok(()) };
        let remaining = chunk.frames.saturating_sub(self.offset);
        if remaining == 0 {
            return Ok(());
        }
        let dsd = matches!(chunk.data, ChunkData::Dsd(_));
        let stretching = !dsd && self.speed != 1.0;
        if dsd || (!stretching && self.ramp.is_none() && self.gain >= 1.0 && !equalize) {
            let Some(block) = chunk.block() else { return Ok(()) };
            let consumed = output.write(&block, self.offset)?;
            if consumed == 0 {
                return Err(io::Error::other("La sortie n'a consommé aucune trame"));
            }
            self.offset += consumed;
            self.timeline.written += consumed as u64;
            if dsd {
                // Ni volume ni fondu sur un flux DSD.
                self.ramp = None;
                self.gain = self.volume;
            }
            return Ok(());
        }
        // Égaliseur et gain : un morceau du bloc copié en flottants, écrit en entier ; il
        // s'arrête à la fin d'une rampe (la suite peut repartir intacte, ou laisser place au
        // silence).
        let Some(spec) = chunk.track.as_ref().map(|track| track.spec) else { return Ok(()) };
        if let Some(ramp) = self.ramp.as_mut()
            && ramp.total == 0
        {
            ramp.total = ((spec.sample_rate * ramp.millis / 1000) as usize).max(1);
        }
        // Étirement : le gain s'applique au son étiré, la rampe ne borne pas le morceau source.
        // Il s'arrête aussi au retour au début de la boucle, pour en noter la place.
        let next_jump = chunk.jumps.iter().map(|&(at, _)| at).find(|&at| at > self.offset).map_or(usize::MAX, |at| at - self.offset);
        let ramp_left = if stretching { next_jump } else { self.ramp.map_or(usize::MAX, |ramp| ramp.total - ramp.elapsed).max(1) };
        let count = remaining.min(GAIN_BLOCK).min(ramp_left);
        let bits = if let SampleFormat::Int { bits } = spec.format { bits } else { 32 };
        let channels = usize::from(spec.channels);
        self.scratch.resize_with(channels, Vec::new);
        let (ramp, gain, offset) = (self.ramp, self.gain, self.offset);
        let gain_at = |index: usize| ramp.map_or(gain, |ramp| ramp.gain(index));
        let scale = 1.0 / (1u64 << (bits - 1)) as f32;
        for (channel, target) in self.scratch.iter_mut().enumerate() {
            target.clear();
            match &chunk.data {
                ChunkData::Int(planes) => target.extend(planes[channel][offset..offset + count].iter().map(|&sample| sample as f32 * scale)),
                ChunkData::Float(planes) => target.extend_from_slice(&planes[channel][offset..offset + count]),
                ChunkData::Dsd(_) => {}
            }
        }
        if equalize {
            self.equalizer.process(&mut self.scratch, count);
        }
        if stretching {
            return self.write_stretched(spec, count);
        }
        if ramp.is_some() || gain != 1.0 {
            for target in &mut self.scratch {
                for (index, sample) in target.iter_mut().enumerate() {
                    *sample *= gain_at(index);
                }
            }
        }
        let block = AudioBlock { spec: AudioSpec { format: SampleFormat::Float, ..spec }, frames: count, planes: AudioPlanes::Float(&self.scratch) };
        let mut done = 0;
        while done < count {
            let consumed = output.write(&block, done)?;
            if consumed == 0 {
                return Err(io::Error::other("La sortie n'a consommé aucune trame"));
            }
            done += consumed;
        }
        self.offset += count;
        self.timeline.written += count as u64;
        if let Some(mut ramp) = self.ramp {
            ramp.elapsed += count;
            if ramp.elapsed >= ramp.total {
                self.gain = ramp.to;
                self.ramp = None;
            } else {
                self.gain = ramp.gain(0);
                self.ramp = Some(ramp);
            }
        }
        Ok(())
    }

    /// Écrit `count` trames source (dans `scratch`) à la vitesse demandée : le son étiré
    /// reçoit le gain et compte dans la chronologie, le bloc avance de `count`.
    fn write_stretched(&mut self, spec: AudioSpec, count: usize) -> io::Result<()> {
        let channels = usize::from(spec.channels);
        if !self.stretch.as_ref().is_some_and(|stretch| stretch.rate == spec.sample_rate && stretch.channels == channels) {
            self.stretch = Some(Stretch::new(spec.sample_rate, channels));
        }
        let (Some(stretch), Some(output)) = (self.stretch.as_mut(), self.output.as_mut()) else { return Ok(()) };
        let Stretch { stretcher, input, output: stretched, planes, .. } = stretch;
        input.clear();
        for frame in 0..count {
            input.extend(self.scratch.iter().map(|plane| plane[frame]));
        }
        let mut taken = 0;
        loop {
            let produced = stretcher.process(stretched, self.speed, |buffer| {
                let n = buffer.len().min(input.len() - taken);
                buffer[..n].copy_from_slice(&input[taken..taken + n]);
                taken += n;
                n
            }) / channels;
            if produced > 0 {
                let ramp = self.ramp;
                let gain = self.gain;
                for (channel, plane) in planes.iter_mut().enumerate() {
                    plane.clear();
                    plane.extend(stretched.iter().skip(channel).step_by(channels).take(produced));
                    if ramp.is_some() || gain != 1.0 {
                        for (index, sample) in plane.iter_mut().enumerate() {
                            *sample *= ramp.map_or(gain, |ramp| ramp.gain(index));
                        }
                    }
                }
                let block = AudioBlock { spec: AudioSpec { format: SampleFormat::Float, ..spec }, frames: produced, planes: AudioPlanes::Float(planes) };
                let mut done = 0;
                while done < produced {
                    let consumed = output.write(&block, done)?;
                    if consumed == 0 {
                        return Err(io::Error::other("La sortie n'a consommé aucune trame"));
                    }
                    done += consumed;
                }
                self.timeline.written += produced as u64;
                if let Some(mut ramp) = self.ramp {
                    ramp.elapsed += produced;
                    if ramp.elapsed >= ramp.total {
                        self.gain = ramp.to;
                        self.ramp = None;
                    } else {
                        self.gain = ramp.gain(0);
                        self.ramp = Some(ramp);
                    }
                }
            }
            // Tout le morceau est pris et l'étireur n'a plus de quoi remplir sa sortie.
            if taken >= input.len() && produced * channels < stretched.len() {
                break;
            }
        }
        self.offset += count;
        Ok(())
    }

    fn write_silence(&mut self) -> io::Result<()> {
        let rate = self.output_spec.map_or(0, |spec| spec.sample_rate);
        let frames = (u64::from(rate) * u64::from(SILENCE_MILLIS) / 1000).max(1) as usize;
        self.write_silence_frames(frames)?;
        self.update_timeline()
    }

    /// Écrit `frames` trames de silence (0x69 en DSD), hors de la position.
    fn write_silence_frames(&mut self, frames: usize) -> io::Result<()> {
        let (Some(output), Some(spec)) = (self.output.as_mut(), self.output_spec) else {
            std::thread::park_timeout(Duration::from_millis(SILENCE_MILLIS.into()));
            return Ok(());
        };
        // DSD : un multiple de 16 bits (deux octets par trame DoP).
        let frames = if spec.format == SampleFormat::Dsd { frames.next_multiple_of(16) } else { frames.max(1) };
        let reuse = matches!(&self.silence, Some((known, _, len)) if *known == spec && *len >= frames);
        if !reuse {
            let channels = usize::from(spec.channels);
            let data = match spec.format {
                SampleFormat::Dsd => ChunkData::Dsd(vec![vec![0x69; frames / 8]; channels]),
                SampleFormat::Int { .. } => ChunkData::Int(vec![vec![0; frames]; channels]),
                SampleFormat::Float => ChunkData::Float(vec![vec![0.0; frames]; channels]),
            };
            self.silence = Some((spec, data, frames));
        }
        let Some((_, data, _)) = &self.silence else { return Ok(()) };
        let planes = match data {
            ChunkData::Dsd(planes) => AudioPlanes::Dsd(planes),
            ChunkData::Int(planes) => AudioPlanes::Int(planes),
            ChunkData::Float(planes) => AudioPlanes::Float(planes),
        };
        let block = AudioBlock { spec, frames, planes };
        let mut done = 0;
        while done < frames {
            let consumed = output.write(&block, done)?;
            if consumed == 0 {
                break;
            }
            done += consumed;
        }
        self.timeline.push_gap(done as u64);
        Ok(())
    }

    /// Tampon vide pendant qu'une piste joue : retient le début du manque.
    fn note_starved(&mut self) -> io::Result<()> {
        if self.starved.is_some() || self.paused || self.timeline.segments.is_empty() || !matches!(self.quiesce, Quiesce::None) {
            return Ok(());
        }
        let Some(output) = self.output.as_ref() else { return Ok(()) };
        let rate = u64::from(output.format().sample_rate.max(1));
        let queued = Duration::from_micros(output.latency_frames()?.saturating_mul(1_000_000) / rate);
        self.starved = Some(Starved { since: Instant::now(), queued });
        Ok(())
    }

    /// La musique revient : signale le silence entendu, s'il a assez duré.
    fn report_underrun(&mut self, track: &TrackInfo, start_frame: u64) {
        let Some(starved) = self.starved.take() else { return };
        let silence = starved.since.elapsed().saturating_sub(starved.queued);
        if silence >= MIN_UNDERRUN {
            let position_seconds = start_frame as f64 / f64::from(track.spec.sample_rate.max(1));
            self.emit(PlayerEvent::BufferUnderrun { item: track.item, path: track.path.clone(), position_seconds, silence_seconds: silence.as_secs_f64() });
        }
    }

    /// Flux DSD en marche sur un tampon vide, carte presque à sec : il faut lui donner du
    /// silence DSD, sinon le DAC repasse en PCM (coupure).
    fn keeps_dsd_alive(&self) -> io::Result<bool> {
        let (Some(output), Some(spec)) = (self.output.as_ref(), self.output_spec) else { return Ok(false) };
        if spec.format != SampleFormat::Dsd || self.paused || output.state() != OutputState::Playing {
            return Ok(false);
        }
        let format = output.format();
        let floor = (2 * u64::from(format.period_frames)).max(u64::from(format.sample_rate) * DSD_KEEPALIVE_MILLIS / 1000);
        Ok(output.latency_frames()? < floor)
    }

    // ----- Sortie -----

    /// Sortie prête pour la piste du bloc ; faux si la piste est reprise autrement.
    fn prepare_output(&mut self, track: &Arc<TrackInfo>, chunk: &SampleChunk) -> io::Result<bool> {
        let reuse = match (self.output.as_ref(), self.output_spec) {
            (Some(output), Some(open)) => open == track.spec || carries(output.format(), open, track.spec),
            _ => false,
        };
        if reuse {
            self.output_spec = Some(track.spec);
        } else {
            if self.output.is_some() {
                // Format différent : jouer la fin de ce qui est écrit, puis rouvrir.
                self.finish_audible()?;
                self.release_output();
            }
            match self.open_output(track.spec)? {
                Opened::Ready(output) => self.set_output(output, track.spec),
                Opened::Renegotiate(plan, opened) => {
                    if let Some((spec, output)) = opened {
                        self.set_output(output, spec);
                    }
                    let generation = self.next_generation();
                    self.timeline = Timeline::new(1);
                    self.last_start = Some((track.item, chunk.start_frame));
                    let epoch = self.epoch;
                    self.send(DecodeCommand::Start { generation, epoch, item: track.item, frame: chunk.start_frame, plan: Some(plan) });
                    return Ok(false);
                }
            }
            if let Some(output) = self.output.as_mut() {
                output.set_dither(true);
            }
            self.timeline = Timeline::new(self.output.as_ref().map_or(1, |output| output.format().source_frames_per_hardware_frame()));
            self.need_preroll = true;
        }
        let new_track = self.timeline.segments.back().is_none_or(|segment| segment.track.id != track.id);
        if new_track {
            let gapless = reuse && !self.timeline.segments.is_empty();
            let speed = self.segment_speed(track);
            self.timeline.segments.push_back(Segment { track: Arc::clone(track), start_written: self.timeline.written, base_frame: chunk.start_frame, speed, looped: false });
            let quiet = self.quiet_item.take() == Some(track.item);
            if !gapless {
                lock(&self.queue).current = Some(track.item);
                let hardware = self.output.as_ref().map(|output| output.format().clone());
                let (item, path, spec, chain) = (track.item, track.path.clone(), track.spec, self.heard_chain(track));
                let (duration, loop_range) = (track.duration_seconds(), self.loops.get(&item).copied());
                // Statut d'abord : qui reçoit l'annonce y trouve déjà la piste.
                let announced = hardware.clone();
                self.publish(|status| {
                    status.state = PlaybackState::Playing;
                    status.item = Some(item);
                    status.path = Some(path);
                    status.source = Some(spec);
                    status.chain = Some(chain);
                    status.hardware = hardware;
                    status.duration_seconds = duration;
                    status.position_seconds = chunk.start_frame as f64 / f64::from(spec.sample_rate.max(1));
                    status.stream_tags = None;
                    status.loop_range = loop_range;
                });
                if let (Some(hardware), false) = (announced, quiet) {
                    self.emit(PlayerEvent::TrackStarted { item: track.item, path: track.path.clone(), hardware, gapless: false });
                }
            }
        }
        Ok(true)
    }

    /// Chaîne de la piste ; la raison d'un repli de la sortie ouverte l'emporte (périphérique
    /// occupé ou absent, plus précis que la conversion qu'il a imposée).
    fn heard_chain(&self, track: &TrackInfo) -> PlaybackChain {
        let mut chain = track.chain.clone();
        if let Some(fallback) = self.output.as_ref().and_then(|output| output.fallback()) {
            chain.fallback = Some(fallback);
        }
        chain
    }

    /// Ouvre la sortie ; une fréquence refusée (`Unsupported`, en exclusif strict ou par une
    /// sortie à fréquence fixe comme AirPlay) fait chercher une fréquence acceptée.
    fn open_output(&mut self, spec: AudioSpec) -> io::Result<Opened> {
        let mut strict = self.options.output.clone();
        strict.strict_exclusive = self.options.output.exclusive;
        let error = match (self.opener)(spec, &strict) {
            Ok(output) => return Ok(Opened::Ready(output)),
            Err(error) => error,
        };
        let busy = error.kind() == io::ErrorKind::ResourceBusy;
        // Multicanal refusé (DAC ou carte stéréo) : réduction en stéréo, en PCM ou recodée en DSD
        if spec.channels > 2 {
            let fallback = Some(if busy { OutputFallback::DeviceBusy } else { OutputFallback::FormatRefused });
            let remodulate = spec.format == SampleFormat::Dsd && self.options.multichannel_dsd == MultichannelDsd::StereoDsd;
            return Ok(Opened::Renegotiate(OutputPlan { stereo: !remodulate, remodulate, fallback, ..OutputPlan::default() }, None));
        }
        if spec.format == SampleFormat::Dsd {
            // Ni natif ni DoP : PCM 176,4 kHz (192 kHz pour la famille 48 kHz).
            let rate = if spec.sample_rate.is_multiple_of(352_800) { 176_400 } else { 192_000 };
            let fallback = Some(if busy { OutputFallback::DeviceBusy } else { OutputFallback::DopRefused });
            return Ok(Opened::Renegotiate(OutputPlan { dsd_pcm_rate: Some(rate), fallback, ..OutputPlan::default() }, None));
        }
        if error.kind() != io::ErrorKind::Unsupported {
            return Err(error);
        }
        // Nombre de canaux refusé : plus de canaux, mêmes échantillons (bit-perfect gardé).
        let wider = wider_channels(spec.channels, strict.strict_exclusive);
        for &channels in &wider {
            let expanded = AudioSpec { channels, ..spec };
            if let Ok(output) = (self.opener)(expanded, &strict) {
                return Ok(Opened::Renegotiate(OutputPlan { channels: Some(channels), ..OutputPlan::default() }, Some((expanded, output))));
            }
        }
        for rate in candidate_rates(spec.sample_rate) {
            for channels in std::iter::once(spec.channels).chain(wider.iter().copied()) {
                let converted = AudioSpec { sample_rate: rate, channels, format: SampleFormat::Float };
                if let Ok(output) = (self.opener)(converted, &strict) {
                    let channels = (channels != spec.channels).then_some(channels);
                    let plan = OutputPlan { rate: Some(rate), channels, fallback: Some(OutputFallback::FormatRefused), ..OutputPlan::default() };
                    return Ok(Opened::Renegotiate(plan, Some((converted, output))));
                }
            }
        }
        if !strict.strict_exclusive {
            return Err(error);
        }
        // Aucune fréquence acceptée en exclusif : repli partagé (conversion système).
        Ok(Opened::Ready((self.opener)(spec, &self.options.output)?))
    }

    /// Laisse jouer ce qui est écrit, puis signale la fin des pistes encore audibles.
    fn finish_audible(&mut self) -> io::Result<()> {
        if let Some(output) = self.output.as_mut() {
            output.drain()?;
        }
        self.update_timeline()?;
        self.end_segments();
        Ok(())
    }

    /// Signale la fin des pistes encore dans la chronologie.
    fn end_segments(&mut self) {
        while let Some(segment) = self.timeline.segments.pop_front() {
            if self.timeline.segments.front().is_none_or(|next| next.track.id != segment.track.id) {
                self.emit(PlayerEvent::TrackEnded { item: segment.track.item, path: segment.track.path.clone() });
            }
        }
    }

    fn queue_finished(&mut self) -> io::Result<()> {
        let hold = self.keep_duration();
        let streaming = self.output.as_ref().is_some_and(|output| output.state() == OutputState::Playing);
        if !hold.is_zero() && self.is_dop() && streaming {
            // DoP gardé : silence jusqu'à ce que la fin soit entendue, sans vider la carte.
            self.quiesce = Quiesce::Draining { action: Deferred::Finish, until: self.timeline.written, since: Instant::now() };
            return Ok(());
        }
        self.finish_audible()?;
        if hold.is_zero() {
            self.release_output();
        } else {
            self.idle_until = Some(Instant::now() + hold);
        }
        self.end_queue();
        Ok(())
    }

    /// Plus rien à jouer.
    fn end_queue(&mut self) {
        self.active = false;
        self.paused = false;
        lock(&self.queue).current = None;
        self.emit(PlayerEvent::QueueFinished);
        self.publish(|status| status.state = PlaybackState::Idle);
    }

    /// Arrête la lecture ; la sortie est gardée `hold` (fermée tout de suite si nul). En DoP,
    /// une carte qui ne joue plus que du silence (`silent`) n'est pas vidée : le silence DSD
    /// continue.
    fn stop_playback(&mut self, hold: Duration, silent: bool) {
        let kept = !hold.is_zero() && self.output.is_some();
        let continuing = kept && silent && self.is_dop();
        if !continuing && let Some(output) = self.output.as_mut() {
            let _ = output.flush();
        }
        let (ratio, written) = (self.timeline.ratio.max(1), self.timeline.written);
        if kept {
            self.idle_until = Some(Instant::now() + hold);
        } else {
            self.release_output();
        }
        self.active = false;
        self.paused = false;
        self.hard_paused = false;
        self.quiesce = Quiesce::None;
        self.last_start = None;
        self.pending_seek = None;
        self.resume_at = None;
        self.timeline = match (kept, continuing) {
            (false, _) => Timeline::default(),
            (true, false) => Timeline::new(ratio),
            (true, true) => Timeline::continuing(ratio, written),
        };
        self.gain = self.volume;
        self.ramp = None;
        self.equalizer.reset();
        self.equalizer_heard = false;
        if let Some(speed) = self.pending_speed.take() {
            self.apply_speed(speed);
        }
        self.reset_stretch();
        lock(&self.queue).current = None;
        self.publish(|status| {
            *status = PlayerStatus { last_error: status.last_error.take(), queued: status.queued, volume: status.volume, equalizer: status.equalizer.take(), speed: status.speed, ..PlayerStatus::default() };
        });
    }

    fn set_output(&mut self, output: Box<dyn AudioOutput>, spec: AudioSpec) {
        let shared = if mixes(output.format()) { spec.sample_rate } else { 0 };
        self.ring.shared_rate.store(shared, Ordering::Relaxed);
        self.output = Some(output);
        self.output_spec = Some(spec);
    }

    fn release_output(&mut self) {
        if let Some(mut output) = self.output.take() {
            let _ = output.close();
        }
        self.ring.shared_rate.store(0, Ordering::Relaxed);
        self.output_spec = None;
        self.silence = None;
    }

    /// Sortie perdue en pleine lecture (DAC débranché…) : elle est refermée et la lecture
    /// reprend là où on l'entendait. La sortie se rouvre au premier bloc : la même si elle
    /// est revenue, sinon celle par défaut. Faux si la panne se répète (l'erreur remonte).
    fn recover(&mut self, error: &io::Error) -> bool {
        if self.output.is_none() || !self.active || error.kind() == io::ErrorKind::Unsupported {
            return false;
        }
        let now = Instant::now();
        self.recoveries.retain(|at| now.duration_since(*at) < RECOVERY_WINDOW);
        if self.recoveries.len() >= MAX_RECOVERIES {
            return false;
        }
        // La sortie ne donne plus son horloge : dernière position publiée.
        let position = self.status.lock().unwrap_or_else(PoisonError::into_inner).position_seconds;
        let heard = match self.timeline.segments.front() {
            Some(segment) => {
                let rate = segment.track.spec.sample_rate;
                let frame = if segment.track.live { 0 } else { (position * f64::from(rate)) as u64 };
                Some((segment.track.item, frame, rate))
            }
            None => self.last_start.map(|(item, frame)| (item, frame, 0)),
        };
        let Some((item, frame, rate)) = heard else { return false };
        self.recoveries.push(now);
        self.release_output();
        self.emit(PlayerEvent::OutputLost { message: error.to_string() });
        if self.paused {
            // En pause : la reprise repartira de là, sur la sortie rouverte.
            let generation = self.next_generation();
            self.send(DecodeCommand::Stop { generation });
            self.timeline = Timeline::new(1);
            self.resume_at = Some((item, frame, rate));
            self.hard_paused = true;
            return true;
        }
        self.execute(Deferred::Start { item, frame, heard: true }).is_ok()
    }

    fn fail(&mut self, error: io::Error) {
        let segment = self.timeline.segments.front();
        let (item, path) = (segment.map(|segment| segment.track.item), segment.map(|segment| segment.track.path.clone()));
        let message = error.to_string();
        self.emit(PlayerEvent::Error { item, path, message: message.clone() });
        let generation = self.next_generation();
        self.send(DecodeCommand::Stop { generation });
        self.stop_playback(Duration::ZERO, false);
        self.publish(|status| status.last_error = Some(message));
    }

    /// Lit l'horloge, bascule sur la piste suivante quand elle devient audible, publie l'état.
    fn update_timeline(&mut self) -> io::Result<()> {
        let Some(output) = self.output.as_ref() else { return Ok(()) };
        let played_hardware = output.played_frames()?;
        let sampled_at = Instant::now();
        let latency = output.latency_frames()?;
        let played = played_hardware * self.timeline.ratio.max(1);
        let mut looped = Vec::new();
        while self.timeline.segments.len() > 1 && self.timeline.segments.get(1).is_some_and(|next| played >= next.start_written) {
            let Some(finished) = self.timeline.segments.pop_front() else { break };
            // Même piste : autre vitesse (rien à annoncer), ou retour au début de la boucle.
            if let Some(next) = self.timeline.segments.front().filter(|next| next.track.id == finished.track.id) {
                if next.looped {
                    let position_seconds = next.base_frame as f64 / f64::from(next.track.spec.sample_rate.max(1));
                    looped.push(PlayerEvent::Looped { item: next.track.item, path: next.track.path.clone(), position_seconds });
                }
                continue;
            }
            self.events.publish(PlayerEvent::TrackEnded { item: finished.track.item, path: finished.track.path.clone() });
            if let Some(started) = self.timeline.segments.front() {
                lock(&self.queue).current = Some(started.track.item);
                self.events.publish(PlayerEvent::TrackStarted { item: started.track.item, path: started.track.path.clone(), hardware: output.format().clone(), gapless: true });
            }
        }
        let Some(segment) = self.timeline.segments.front() else { return Ok(()) };
        let rate = f64::from(segment.track.spec.sample_rate.max(1));
        let frame = self.timeline.frame_at(segment, played);
        let (position, duration) = (frame as f64 / rate, segment.track.duration_seconds());
        let (item, path, spec, chain) = (segment.track.item, segment.track.path.clone(), segment.track.spec, self.heard_chain(&segment.track));
        let loop_range = self.loops.get(&item).copied();
        let state = if self.paused { PlaybackState::Paused } else { PlaybackState::Playing };
        let buffered = self.ring.queued_micros.load(Ordering::Acquire) as f64 / 1e6;
        self.publish(|status| {
            if status.item != Some(item) {
                status.item = Some(item);
                status.path = Some(path);
                status.source = Some(spec);
                status.chain = Some(chain);
                status.duration_seconds = duration;
                status.stream_tags = None;
                status.loop_range = loop_range;
            }
            status.state = state;
            status.position_seconds = position;
            status.played_hardware_frames = played_hardware;
            status.clock_sampled_at = Some(sampled_at);
            status.latency_frames = latency;
            status.buffered_seconds = buffered;
        });
        // Statut d'abord : qui reçoit l'annonce y trouve la nouvelle position.
        for event in looped {
            self.events.publish(event);
        }
        while self.timeline.tags.front().is_some_and(|(written, ..)| played >= *written) {
            let Some((_, track, tags)) = self.timeline.tags.pop_front() else { break };
            let tags = Tags::clone(&tags);
            let heard = tags.clone();
            self.publish(|status| status.stream_tags = Some(heard));
            self.events.publish(PlayerEvent::TagsChanged { item: track.item, path: track.path.clone(), tags });
        }
        Ok(())
    }
}

/// Fin de la boucle passée depuis peu, à `heard` secondes : son début, où revenir.
fn passed(range: LoopRange, heard: f64) -> Option<f64> {
    let late = heard - range.end?;
    (0.0..=JUST_PASSED).contains(&late).then_some(range.start)
}

/// Fréquences essayées quand la carte refuse `rate` en exclusif : multiples de la même
/// famille (44,1 ou 48 kHz) au-dessus, puis en dessous, puis l'autre famille.
/// Sortie partagée qui reçoit des flottants : le mixeur du système convertit déjà tout,
/// rien n'y est bit-perfect.
fn mixes(format: &HardwareFormat) -> bool {
    !format.exclusive && !format.dop && format.sample.is_float()
}

/// La sortie ouverte pour `open` reçoit aussi `spec` sans réouverture ni perte : sortie
/// partagée flottante, même fréquence, mêmes canaux (seule la profondeur change).
fn carries(format: &HardwareFormat, open: AudioSpec, spec: AudioSpec) -> bool {
    let pcm = |spec: AudioSpec| spec.format != SampleFormat::Dsd;
    mixes(format) && pcm(open) && pcm(spec) && open.sample_rate == spec.sample_rate && open.channels == spec.channels
}

/// Nombres de canaux à essayer quand la sortie refuse ceux du fichier : stéréo pour le
/// mono ; en exclusif, 7.1 puis 5.1 (HDMI qui n'ouvre que la disposition complète).
pub(super) fn wider_channels(channels: u16, exclusive: bool) -> Vec<u16> {
    let mut list = Vec::new();
    if channels == 1 {
        list.push(2);
    }
    if exclusive && channels <= 2 {
        list.extend([8, 6]);
    }
    list
}

pub(super) fn candidate_rates(rate: u32) -> Vec<u32> {
    let family_44 = [44_100, 88_200, 176_400, 352_800];
    let family_48 = [48_000, 96_000, 192_000, 384_000];
    let (same, other) = if rate.is_multiple_of(11_025) { (family_44, family_48) } else { (family_48, family_44) };
    let mut rates: Vec<u32> = same.iter().copied().filter(|&candidate| candidate > rate).collect();
    rates.extend(same.iter().rev().copied().filter(|&candidate| candidate < rate));
    rates.extend(other.iter().copied().filter(|&candidate| candidate >= rate));
    rates.extend(other.iter().rev().copied().filter(|&candidate| candidate < rate));
    rates.retain(|&candidate| candidate != rate);
    rates
}

#[cfg(test)]
#[path = "output_thread_tests.rs"]
mod tests;
