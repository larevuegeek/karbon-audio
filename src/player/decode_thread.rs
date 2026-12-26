//! Thread de décodage (producteur) : décode la file sans s'arrêter entre les pistes et
//! remplit le tampon jusqu'à la durée voulue. Dès qu'une piste commence, la suivante est
//! ouverte dans un thread à part (et lue en mémoire si elle tient dans le budget de
//! préchargement) : un disque de NAS en veille ou un partage lent ne retarde pas
//! l'enchaînement.
//!
//! La file est partagée ([`QueueModel`]) : la piste suivante y est lue au moment de
//! l'enchaîner. Quand elle change, la sortie indique la lecture entendue ; si le décodage
//! l'a déjà dépassée (piste suivante décodée d'avance), il reprend juste après elle, sous
//! une nouvelle époque, et la sortie jette les blocs devenus faux : rien ne s'entend.
//!
//! Boucle d'une piste : le retour à A se fait dans son décodeur ([`super::loop_decoder`]).
//! Quand elle change alors que la suite est déjà décodée, la sortie indique la trame à partir
//! de laquelle elle la jettera ; le décodage y revient.
//!
//! Fondu enchaîné : à l'approche de la fin d'une piste, la suivante est ouverte et mélangée
//! (courbes à puissance constante) dans les derniers blocs de la première.

use super::loop_range::LoopRange;
use super::play_queue::{QueueItem, QueueItemId, SharedQueue, lock};
use super::player_events::EventHub;
use super::player_options::{CrossfadeSettings, DsdOutput, PlayerOptions, ReplayGainMode, ReplayGainSettings};
use super::sample_chunk::{ChunkKind, SampleChunk};
use super::spsc_queue::{Consumer, Producer};
use super::track_source::{OutputPlan, PreparedTrack, SourceProvider, TrackSource, prepare_track, replay_gain_db};
use super::{PlayerEvent, PlayerStatus};
use crate::decoder::{AudioSpec, SampleFormat};
use crate::tags::TagKey;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread::{JoinHandle, Thread};
use std::time::{Duration, Instant};

/// État partagé entre les deux threads, hors des files.
pub(super) struct RingState {
    /// Durée d'audio en attente dans la file pleine, en microsecondes.
    pub queued_micros: AtomicU64,
    /// Fréquence de la sortie partagée ouverte (mixeur du système, en flottant) : une
    /// piste enchaînée à une autre fréquence y est rééchantillonnée plutôt que de rouvrir
    /// le périphérique. 0 : sortie exclusive ou fermée.
    pub shared_rate: AtomicU32,
    pub decode_thread: OnceLock<Thread>,
    pub output_thread: OnceLock<Thread>,
}

impl RingState {
    pub(super) fn new() -> Self {
        Self { queued_micros: AtomicU64::new(0), shared_rate: AtomicU32::new(0), decode_thread: OnceLock::new(), output_thread: OnceLock::new() }
    }

    pub(super) fn wake_output(&self) {
        if let Some(thread) = self.output_thread.get() {
            thread.unpark();
        }
    }

    pub(super) fn wake_decoder(&self) {
        if let Some(thread) = self.decode_thread.get() {
            thread.unpark();
        }
    }
}

#[derive(Debug)]
pub(super) enum DecodeCommand {
    /// Décode l'entrée `item` à partir de la trame `frame` (trames jouées) : lecture, saut,
    /// déplacement, reprise. `plan` : conversion désormais imposée par la sortie pour le
    /// format source de cette piste.
    Start { generation: u64, epoch: u64, item: QueueItemId, frame: u64, plan: Option<OutputPlan> },
    /// La file a changé ; `keep` : lecture entendue, à garder.
    QueueChanged { epoch: u64, keep: u64 },
    Stop { generation: u64 },
    SetReplayGain(ReplayGainSettings),
    SetCrossfade(Option<CrossfadeSettings>),
    /// Boucle de l'entrée `item` (`None` : retirée).
    SetLoop { item: QueueItemId, range: Option<LoopRange>, place: LoopPlace },
    Shutdown,
}

/// Où en est la sortie dans l'entrée dont la boucle change.
#[derive(Debug, Clone, Copy)]
pub(super) enum LoopPlace {
    /// Rien d'écrit qui en dépende : la boucle vaut pour ce qui sera décodé.
    Unheard,
    /// Une autre lecture est en cours d'écriture : on la garde, la suite est redécodée.
    After { epoch: u64, keep: u64 },
    /// La lecture `instance` est en cours d'écriture. La sortie garde ce qui est décodé avant
    /// la trame rendue `cut` (trame `frame` de la piste) et jette le reste.
    Written { epoch: u64, instance: u64, cut: u64, frame: u64 },
}

/// Lecture commencée : de quoi la reprendre et la comparer à ses voisines.
struct Started {
    instance: u64,
    item: QueueItemId,
    /// Place de l'entrée dans la file à son début (pour retrouver la suivante si elle est retirée).
    index: usize,
    album: Option<String>,
    /// Gain d'album retenu (mode Smart : gardé quand on se déplace dans la piste).
    album_gain: bool,
}

/// Ouverture anticipée de la piste suivante.
struct Pending {
    item: QueueItem,
    handle: JoinHandle<io::Result<PreparedTrack>>,
}

/// Piste en cours de décodage.
struct Active {
    source: TrackSource,
    item: QueueItemId,
    index: usize,
    album: Option<String>,
    /// Erreurs de lecture d'affilée, et moment de rouvrir la piste après la dernière.
    failures: usize,
    retry_at: Option<Instant>,
}

/// Fondu en cours : la piste suivante, mélangée à la fin de la courante à partir de la
/// trame `start` (trames de la courante), sur `length` trames.
struct Fade {
    next: Active,
    /// Échantillons de la suivante pas encore mélangés.
    buffer: Vec<Vec<f32>>,
    start: u64,
    length: u64,
    scratch: SampleChunk,
}

/// Plus petite durée d'un bloc envoyé à la sortie (les petits blocs du décodeur sont réunis).
const CHUNK_MILLIS: u32 = 50;
/// Lectures commencées dont on garde la trace.
const HISTORY: usize = 64;
/// Attentes avant de rouvrir une piste dont la lecture a échoué (NAS qui se réveille,
/// réseau coupé) ; au-delà, la piste s'arrête là et la suivante prend le relais.
const RETRY_DELAYS: [Duration; 3] = [Duration::from_millis(500), Duration::from_secs(1), Duration::from_secs(2)];

pub(super) struct DecodeThread {
    commands: Receiver<DecodeCommand>,
    events: Arc<EventHub>,
    status: Arc<Mutex<PlayerStatus>>,
    queue: SharedQueue,
    filled: Producer<SampleChunk>,
    free: Consumer<SampleChunk>,
    ring: Arc<RingState>,
    options: PlayerOptions,
    /// Flux fournis par l'application (radio, fichiers en téléchargement).
    sources: Option<SourceProvider>,
    generation: u64,
    epoch: u64,
    current: Option<Active>,
    /// Dernière piste quittée (finie, arrêtée ou remplacée), gardée ouverte : un
    /// déplacement ou une reprise s'y fait sans rouvrir ni relire le fichier.
    retired: Option<Active>,
    /// Bloc en cours de remplissage.
    chunk: Option<SampleChunk>,
    /// Blocs prêts, en attente de place dans la file (dans l'ordre).
    outbox: VecDeque<SampleChunk>,
    fade: Option<Fade>,
    /// Entrée illisible : on reprendra après elle (identifiant, place dans la file).
    skip_from: Option<(QueueItemId, usize)>,
    history: VecDeque<Started>,
    pending: Option<Pending>,
    plans: Vec<(AudioSpec, OutputPlan)>,
    loops: HashMap<QueueItemId, LoopRange>,
    next_instance: u64,
    /// Fin de file déjà signalée à la sortie.
    end_sent: bool,
    /// Rien à décoder après la piste courante.
    exhausted: bool,
    /// Octets préchargés de la piste courante (budget de la suivante).
    current_preloaded: u64,
    /// Fréquence du flux en fondu enchaîné (les pistes suivantes y sont ramenées).
    stream_rate: Option<u32>,
}

impl DecodeThread {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        commands: Receiver<DecodeCommand>,
        events: Arc<EventHub>,
        status: Arc<Mutex<PlayerStatus>>,
        queue: SharedQueue,
        filled: Producer<SampleChunk>,
        free: Consumer<SampleChunk>,
        ring: Arc<RingState>,
        options: PlayerOptions,
        sources: Option<SourceProvider>,
    ) -> Self {
        Self {
            commands,
            events,
            status,
            queue,
            filled,
            free,
            ring,
            options,
            sources,
            generation: 0,
            epoch: 0,
            current: None,
            retired: None,
            chunk: None,
            outbox: VecDeque::new(),
            fade: None,
            skip_from: None,
            history: VecDeque::new(),
            pending: None,
            plans: Vec::new(),
            loops: HashMap::new(),
            next_instance: 1,
            end_sent: true,
            exhausted: true,
            current_preloaded: 0,
            stream_rate: None,
        }
    }

    /// Réserve visée ; plus longue pendant une piste jouée en DSD.
    fn target_micros(&self) -> u64 {
        let dsd = self.current.as_ref().is_some_and(|active| active.source.info.spec.format == SampleFormat::Dsd);
        let seconds = if dsd { self.options.buffer_seconds.max(self.options.dsd_buffer_seconds) } else { self.options.buffer_seconds };
        (f64::from(seconds.max(0.2)) * 1e6) as u64
    }

    fn error(&self, item: QueueItemId, path: &std::path::Path, error: &io::Error) {
        self.events.publish(PlayerEvent::Error { item: Some(item), path: Some(path.to_path_buf()), message: error.to_string() });
    }

    pub(super) fn run(mut self) {
        loop {
            let idle = self.current.is_none() && self.chunk.is_none() && self.outbox.is_empty() && self.end_sent;
            let command = if idle {
                Some(self.commands.recv().unwrap_or(DecodeCommand::Shutdown))
            } else {
                match self.commands.try_recv() {
                    Ok(command) => Some(command),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => Some(DecodeCommand::Shutdown),
                }
            };
            match command {
                Some(DecodeCommand::Shutdown) => break,
                Some(command) => {
                    self.handle(command);
                    continue;
                }
                None => {}
            }
            // Bloc complet : dans la boîte d'envoi ; elle se vide dans la file dans l'ordre.
            let ready = self.chunk.as_ref().is_some_and(|chunk| chunk.end_of_track || self.chunk_ready(chunk));
            if ready && let Some(chunk) = self.chunk.take() {
                self.outbox.push_back(chunk);
            }
            if let Some(chunk) = self.outbox.pop_front() {
                if let Err(chunk) = self.push(chunk) {
                    self.outbox.push_front(chunk);
                    std::thread::park_timeout(Duration::from_millis(5));
                }
                continue;
            }
            if self.current.is_none() {
                if let Some(chunk) = self.chunk.take() {
                    self.outbox.push_back(chunk);
                    continue;
                }
                if !self.exhausted {
                    self.start_following();
                }
                if self.current.is_none() && !self.end_sent {
                    self.send_queue_end();
                }
                continue;
            }
            if self.ring.queued_micros.load(Ordering::Acquire) >= self.target_micros() {
                std::thread::park_timeout(Duration::from_millis(20));
                continue;
            }
            let retry_at = self.current.as_ref().and_then(|active| active.retry_at);
            if let Some(wait) = retry_at.map(|at| at.saturating_duration_since(Instant::now())).filter(|wait| !wait.is_zero()) {
                std::thread::park_timeout(wait.min(Duration::from_millis(20)));
                continue;
            }
            self.decode_step();
        }
    }

    fn chunk_ready(&self, chunk: &SampleChunk) -> bool {
        let rate = chunk.track.as_ref().map_or(48_000, |track| track.spec.sample_rate);
        chunk.frames as u64 >= u64::from(rate) * u64::from(CHUNK_MILLIS) / 1000
    }

    /// Publie un bloc ; le rend si la file est pleine.
    fn push(&mut self, chunk: SampleChunk) -> Result<(), SampleChunk> {
        let duration = chunk.duration_micros();
        self.filled.push(chunk)?;
        self.ring.queued_micros.fetch_add(duration, Ordering::AcqRel);
        self.ring.wake_output();
        Ok(())
    }

    /// Publie la boîte d'envoi tant que la file a de la place, sans attendre.
    fn send_outbox(&mut self) {
        while let Some(chunk) = self.outbox.pop_front() {
            if let Err(chunk) = self.push(chunk) {
                self.outbox.push_front(chunk);
                break;
            }
        }
    }

    fn send_queue_end(&mut self) {
        let mut chunk = self.free.pop().unwrap_or_else(SampleChunk::empty);
        chunk.kind = ChunkKind::QueueEnd;
        chunk.generation = self.generation;
        chunk.epoch = self.epoch;
        chunk.track = None;
        chunk.frames = 0;
        chunk.tags = None;
        if self.push(chunk).is_ok() {
            self.end_sent = true;
        }
    }

    fn new_chunk(&mut self, active: &Active) -> SampleChunk {
        let mut chunk = self.free.pop().unwrap_or_else(SampleChunk::empty);
        chunk.reset(self.generation, self.epoch, &active.source.info, active.source.position());
        chunk.first = active.source.produced();
        chunk
    }

    /// Décode un bloc de la piste courante (mélangé à la suivante pendant un fondu).
    fn decode_step(&mut self) {
        let Some(mut active) = self.current.take() else { return };
        let mut chunk = match self.chunk.take() {
            Some(chunk) => chunk,
            None => self.new_chunk(&active),
        };
        let reopened = match active.retry_at.take() {
            Some(_) => self.reopen(&mut active),
            None => Ok(()),
        };
        let before = chunk.frames;
        let first_frame = active.source.position();
        let result = reopened.and_then(|()| active.source.fill(&mut chunk));
        let added = chunk.frames - before;
        if self.fade.is_some() {
            self.mix_fade(&mut chunk, before, added, first_frame);
        }
        match result {
            Ok(true) => {
                active.failures = 0;
                self.chunk = Some(chunk);
                self.current = Some(active);
                self.maybe_start_fade();
            }
            Err(error) if retryable(&active, &error) => {
                active.retry_at = Some(Instant::now() + RETRY_DELAYS[active.failures]);
                active.failures += 1;
                self.chunk = Some(chunk);
                self.current = Some(active);
            }
            Ok(false) | Err(_) => {
                if let Err(error) = &result {
                    // Piste illisible en cours de route : ce qui est décodé est joué, puis la suivante.
                    self.error(active.item, &active.source.info.path, error);
                }
                chunk.end_of_track = true;
                self.current_preloaded = 0;
                match self.fade.take() {
                    Some(fade) => {
                        self.chunk = Some(chunk);
                        self.finish_fade(fade);
                    }
                    None => {
                        // La fin de la piste part avant d'ouvrir la suivante, qui peut tarder :
                        // le silence éventuel tombe entre les deux, pas avant la fin.
                        self.outbox.push_back(chunk);
                        self.send_outbox();
                        self.after(&active);
                    }
                }
                if result.is_ok() {
                    self.retire(active);
                }
            }
        }
    }

    /// Taille au-delà de laquelle un fichier du réseau est lu sans passer en mémoire.
    fn network_budget(&self) -> u64 {
        if self.options.load_network_files { self.options.preload_bytes } else { 0 }
    }

    /// Rouvre la piste après une erreur de lecture, à la trame où elle s'était arrêtée.
    fn reopen(&self, active: &mut Active) -> io::Result<()> {
        let entry = lock(&self.queue).items.iter().find(|entry| entry.id == active.item).cloned();
        let entry = entry.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Entrée retirée de la file"))?;
        let prepared = prepare_track(&entry.path, entry.track, entry.range, 0, self.network_budget(), self.sources.as_ref())?;
        active.source.reopen(prepared)
    }

    /// Après la piste `active` : la suivante de la file (ou la fin).
    fn after(&mut self, active: &Active) {
        let next = lock(&self.queue).after(active.item, active.index);
        match next {
            Some(item) => {
                let prepared = self.take_prepared(&item);
                if let Err(error) = prepared.and_then(|prepared| self.open(prepared, &item, 0, active.album.as_deref())) {
                    self.error(item.id, &item.path, &error);
                    // Entrée illisible : on tentera la suivante au prochain tour.
                    self.skip_from = Some((item.id, self.index_of(item.id)));
                    self.exhausted = false;
                }
            }
            None => self.exhausted = true,
        }
    }

    /// Garde la piste quittée ouverte, si elle tient dans le budget de préchargement à
    /// côté de la courante (un flux en direct se rouvre toujours).
    fn retire(&mut self, active: Active) {
        let preloaded = active.source.preloaded();
        let fits = preloaded == 0 || preloaded + self.current_preloaded <= self.options.preload_bytes;
        if fits && !active.source.info.live {
            self.retired = Some(active);
        }
    }

    /// L'entrée `item` si elle est encore ouverte (courante ou quittée), placée au début
    /// quand `frame` vaut 0 (le lecteur s'y place sinon).
    fn reuse(&mut self, item: QueueItemId, frame: u64) -> Option<PreparedTrack> {
        let active = if self.current.as_ref().is_some_and(|active| active.item == item) {
            self.current.take()
        } else if self.retired.as_ref().is_some_and(|active| active.item == item) {
            self.retired.take()
        } else {
            None
        }?;
        if active.source.info.live {
            return None;
        }
        let mut prepared = active.source.into_prepared();
        if frame == 0 {
            prepared.decoder.seek(0).ok()?;
        }
        Some(prepared)
    }

    fn index_of(&self, id: QueueItemId) -> usize {
        lock(&self.queue).index_of(id).unwrap_or(0)
    }

    /// Reprise après une entrée illisible.
    fn start_following(&mut self) {
        let Some((id, index)) = self.skip_from.take() else {
            self.exhausted = true;
            return;
        };
        let next = lock(&self.queue).after(id, index + 1);
        match next {
            Some(item) if item.id != id => {
                let prepared = self.take_prepared(&item);
                if let Err(error) = prepared.and_then(|prepared| self.open(prepared, &item, 0, None)) {
                    self.error(item.id, &item.path, &error);
                    self.skip_from = Some((item.id, self.index_of(item.id)));
                }
            }
            _ => self.exhausted = true,
        }
    }

    /// Piste préparée d'avance si c'est bien celle-là, sinon ouverte maintenant.
    fn take_prepared(&mut self, item: &QueueItem) -> io::Result<PreparedTrack> {
        if let Some(pending) = self.pending.take().filter(|pending| pending.item == *item)
            && let Ok(Ok(prepared)) = pending.handle.join()
        {
            return Ok(prepared);
        }
        // Échec d'il y a peut-être plusieurs minutes (NAS endormi) : nouvel essai.
        prepare_track(&item.path, item.track, item.range, 0, self.network_budget(), self.sources.as_ref())
    }

    /// Crée la source d'une piste préparée et la rend courante.
    fn open(&mut self, prepared: PreparedTrack, item: &QueueItem, frame: u64, previous_album: Option<&str>) -> io::Result<()> {
        let active = self.make_active(prepared, item, previous_album, None)?;
        self.current = Some(active);
        // En direct, une reprise rouvre le flux là où l'application le donne.
        if frame > 0
            && let Some(active) = self.current.as_mut()
            && !active.source.info.live
        {
            active.source.seek(frame)?;
        }
        self.end_sent = false;
        self.exhausted = false;
        self.spawn_pending();
        Ok(())
    }

    /// `resumed` : lecture déjà commencée dont la piste est rouverte.
    fn make_active(&mut self, prepared: PreparedTrack, item: &QueueItem, previous_album: Option<&str>, resumed: Option<u64>) -> io::Result<Active> {
        let source_spec = prepared.decoder.spec();
        let album = prepared.tags.get(&TagKey::Album).map(str::to_string);
        let album_gain = self.album_gain(album.as_deref(), previous_album);
        let gain = (self.options.replay_gain.mode != ReplayGainMode::Off).then(|| replay_gain_db(&prepared.tags, album_gain, &self.options.replay_gain)).flatten();
        let mut plan = self.plans.iter().find(|(spec, _)| *spec == source_spec).map(|(_, plan)| *plan).unwrap_or_default();
        // DSD demandé en PCM : converti d'office, la sortie ne voit jamais de DSD.
        let dsd_to_pcm = source_spec.format == SampleFormat::Dsd && self.options.dsd_output == DsdOutput::Pcm;
        let pcm = source_spec.format != SampleFormat::Dsd || dsd_to_pcm;
        let crossfade = self.options.crossfade.is_some() && pcm;
        // Fondu ou sortie partagée ouverte au débit du flux : la piste suit ce débit.
        let shared = self.stream_rate.is_some_and(|rate| rate == self.ring.shared_rate.load(Ordering::Relaxed));
        let fixed_rate = self.options.output_rate.or(if crossfade || (shared && pcm) { self.stream_rate } else { None });
        if dsd_to_pcm && plan.dsd_pcm_rate.or(fixed_rate).is_none() {
            plan.dsd_pcm_rate = Some(if source_spec.sample_rate.is_multiple_of(352_800) { 176_400 } else { 192_000 });
        }
        let instance = resumed.unwrap_or(self.next_instance);
        self.next_instance = self.next_instance.max(instance + 1);
        self.current_preloaded = prepared.preloaded;
        let mut source = TrackSource::new(instance, item.id, prepared, plan, fixed_rate, gain, self.options.resampler_quality, crossfade)?;
        source.set_loop(self.loops.get(&item.id).copied());
        if pcm {
            self.stream_rate = Some(source.info.spec.sample_rate);
        }
        let index = self.index_of(item.id);
        if resumed.is_none() {
            self.history.push_back(Started { instance, item: item.id, index, album: album.clone(), album_gain });
        }
        while self.history.len() > HISTORY {
            self.history.pop_front();
        }
        Ok(Active { source, item: item.id, index, album, failures: 0, retry_at: None })
    }

    /// Gain d'album plutôt que de piste.
    fn album_gain(&self, album: Option<&str>, previous_album: Option<&str>) -> bool {
        match self.options.replay_gain.mode {
            ReplayGainMode::Off | ReplayGainMode::Track => false,
            ReplayGainMode::Album => true,
            // Même album que la piste précédente : écoute d'un album en entier.
            ReplayGainMode::Smart => album.is_some() && previous_album == album,
        }
    }

    /// Album qui précédait la dernière lecture de `item`, quand elle avait pris le gain
    /// d'album : une reprise ou un déplacement garde le même niveau.
    fn album_before(&self, item: QueueItemId) -> Option<String> {
        self.history.iter().rev().find(|started| started.item == item).filter(|started| started.album_gain).and_then(|started| started.album.clone())
    }

    /// Ouvre en tâche de fond l'entrée qui suit la piste courante.
    fn spawn_pending(&mut self) {
        let Some(active) = self.current.as_ref() else { return };
        let Some(next) = lock(&self.queue).after(active.item, active.index) else {
            self.pending = None;
            return;
        };
        if self.pending.as_ref().is_some_and(|pending| pending.item == next) {
            return;
        }
        // Encore ouverte (on est revenu en arrière) : reprise telle quelle, au début.
        if self.retired.as_ref().is_some_and(|retired| retired.item == next.id)
            && let Some(prepared) = self.reuse(next.id, 0)
        {
            self.repend(next, prepared);
            return;
        }
        let budget = self.options.preload_bytes.saturating_sub(self.current_preloaded);
        let (path, track, range) = (next.path.clone(), next.track, next.range);
        let (network_budget, sources) = (self.network_budget(), self.sources.clone());
        self.pending = std::thread::Builder::new()
            .name("karbon-audio-preload".into())
            .spawn(move || prepare_track(&path, track, range, budget, network_budget, sources.as_ref()))
            .ok()
            .map(|handle| Pending { item: next, handle });
    }

    /// Fondu : commence quand il reste moins que sa durée dans la piste courante.
    fn maybe_start_fade(&mut self) {
        let Some(settings) = self.options.crossfade else { return };
        if self.fade.is_some() {
            return;
        }
        let Some(active) = self.current.as_ref() else { return };
        // En boucle, la suivante n'arrive jamais.
        if active.source.is_looping() {
            return;
        }
        let spec = active.source.info.spec;
        let Some(total) = active.source.info.total_frames else { return };
        let length = (u64::from(settings.duration_ms) * u64::from(spec.sample_rate) / 1000).min(total);
        // La suivante s'ouvre une seconde avant le début du fondu (les blocs du décodeur
        // peuvent être grands) ; le mélange commence à la trame exacte.
        let lookahead = u64::from(spec.sample_rate);
        if spec.format != SampleFormat::Float || active.source.position() + length + lookahead < total || length == 0 {
            return;
        }
        let (item, index, album) = (active.item, active.index, active.album.clone());
        let Some(next) = lock(&self.queue).after(item, index) else { return };
        let prepared = match self.take_prepared(&next) {
            Ok(prepared) => prepared,
            Err(_) => return, // Erreur signalée à l'enchaînement normal.
        };
        // Même album : pas de fondu, la suivante reste prête pour l'enchaînement sans blanc.
        let next_album = prepared.tags.get(&TagKey::Album).map(str::to_string);
        let same_album = settings.skip_same_album && album.is_some() && album == next_album;
        let compatible = prepared.decoder.spec().format != SampleFormat::Dsd && prepared.decoder.spec().channels == spec.channels;
        if same_album || !compatible {
            self.repend(next, prepared);
            return;
        }
        match self.make_active(prepared, &next, album.as_deref(), None) {
            Ok(next_active) if next_active.source.info.spec == spec => {
                let channels = usize::from(spec.channels);
                let position = self.current.as_ref().map_or(total, |active| active.source.position());
                // Fondu commencé en retard (piste plus courte que prévu) : sur ce qui reste.
                let start = (total - length).max(position);
                let length = (total - start).max(1);
                self.fade = Some(Fade { next: next_active, buffer: vec![Vec::new(); channels], start, length, scratch: SampleChunk::empty() });
            }
            Ok(_) | Err(_) => {}
        }
    }

    /// Remet une piste préparée de côté pour l'enchaînement normal.
    fn repend(&mut self, item: QueueItem, prepared: PreparedTrack) {
        let handle = std::thread::spawn(move || Ok(prepared));
        self.pending = Some(Pending { item, handle });
    }

    /// Mélange la piste suivante dans les `added` trames du bloc à partir de `before`
    /// (`first_frame` : position de la première dans la piste courante).
    fn mix_fade(&mut self, chunk: &mut SampleChunk, before: usize, added: usize, first_frame: u64) {
        let Some(fade) = self.fade.as_mut() else { return };
        // Trames du bloc dans la zone de fondu.
        let skip = fade.start.saturating_sub(first_frame).min(added as u64) as usize;
        let (before, added, offset) = (before + skip, added - skip, (first_frame + skip as u64).saturating_sub(fade.start));
        if added == 0 {
            return;
        }
        // Assez d'échantillons de la suivante.
        while fade.buffer.first().map_or(0, Vec::len) < added {
            fade.scratch.reset(self.generation, self.epoch, &fade.next.source.info, 0);
            match fade.next.source.fill(&mut fade.scratch) {
                Ok(more) => {
                    if let Some(planes) = fade.scratch.float_planes() {
                        for (buffer, plane) in fade.buffer.iter_mut().zip(planes) {
                            buffer.extend_from_slice(&plane[..fade.scratch.frames]);
                        }
                    }
                    if !more {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let available = fade.buffer.first().map_or(0, Vec::len).min(added);
        if let super::sample_chunk::ChunkData::Float(planes) = &mut chunk.data {
            for (plane, buffer) in planes.iter_mut().zip(fade.buffer.iter_mut()) {
                for index in 0..added {
                    let progress = ((offset + index as u64) as f32 / fade.length as f32).min(1.0);
                    let angle = progress * std::f32::consts::FRAC_PI_2;
                    let incoming = if index < available { buffer[index] } else { 0.0 };
                    let sample = &mut plane[before + index];
                    *sample = *sample * angle.cos() + incoming * angle.sin();
                }
                buffer.drain(..available);
            }
        }
    }

    /// Fin de la piste en fondu : la suivante, déjà entamée, devient la courante.
    fn finish_fade(&mut self, fade: Fade) {
        let next = fade.next;
        // Ce qui reste de la suivante non mélangé : son premier bloc propre.
        let leftover = fade.buffer.first().map_or(0, Vec::len);
        let consumed = next.source.produced() - leftover as u64;
        let mut chunk = self.free.pop().unwrap_or_else(SampleChunk::empty);
        chunk.reset(self.generation, self.epoch, &next.source.info, next.source.frame_at(consumed));
        chunk.first = consumed;
        chunk.append_float(&fade.buffer, &[]);
        next.source.note_jumps(&mut chunk);
        // Le bloc de fin de la précédente part d'abord.
        if let Some(previous) = self.chunk.take() {
            self.outbox.push_back(previous);
        }
        self.chunk = Some(chunk);
        self.current = Some(next);
        self.spawn_pending();
    }

    fn publish_queue(&self) {
        let queued = {
            let queue = lock(&self.queue);
            match self.current.as_ref().and_then(|active| queue.index_of(active.item)) {
                Some(index) => queue.items.len() - index - 1,
                None => queue.items.len(),
            }
        };
        self.status.lock().unwrap_or_else(PoisonError::into_inner).queued = queued;
    }

    /// Abandonne ce qui est en cours.
    fn discard(&mut self) {
        self.chunk = None;
        self.outbox.clear();
        self.current = None;
        self.fade = None;
        self.current_preloaded = 0;
        self.skip_from = None;
    }

    fn handle(&mut self, command: DecodeCommand) {
        match command {
            DecodeCommand::Start { generation, epoch, item, frame, plan } => {
                self.generation = generation;
                self.epoch = epoch;
                let reused = self.reuse(item, frame);
                if let Some(active) = self.current.take() {
                    self.retire(active);
                }
                self.discard();
                self.stream_rate = None;
                let entry = lock(&self.queue).items.iter().find(|entry| entry.id == item).cloned();
                match entry {
                    Some(entry) => {
                        let prepared = match reused {
                            Some(prepared) => Ok(prepared),
                            None => self.take_prepared(&entry),
                        };
                        let result = prepared.and_then(|prepared| {
                            if let Some(plan) = plan {
                                let spec = prepared.decoder.spec();
                                let previous = self.plans.iter().find(|(known, _)| *known == spec).map(|(_, plan)| *plan).unwrap_or_default();
                                self.plans.retain(|(known, _)| *known != spec);
                                self.plans.push((spec, plan.merged(previous)));
                            }
                            let previous = self.album_before(entry.id);
                            self.open(prepared, &entry, frame, previous.as_deref())
                        });
                        if let Err(error) = result {
                            self.error(entry.id, &entry.path, &error);
                            self.skip_from = Some((entry.id, self.index_of(entry.id)));
                            self.exhausted = false;
                            self.end_sent = false;
                        }
                    }
                    None => {
                        self.exhausted = true;
                        self.end_sent = false;
                    }
                }
            }
            DecodeCommand::QueueChanged { epoch, keep } => self.queue_changed(epoch, keep),
            DecodeCommand::Stop { generation } => {
                self.generation = generation;
                // Pause d'une sortie réseau, arrêt : la reprise repart de la piste ouverte.
                if let Some(active) = self.current.take() {
                    self.retire(active);
                }
                self.discard();
                self.pending = None;
                self.exhausted = true;
                self.end_sent = true;
            }
            DecodeCommand::SetReplayGain(settings) => self.options.replay_gain = settings,
            DecodeCommand::SetCrossfade(settings) => {
                self.options.crossfade = settings;
                if settings.is_none() {
                    self.stream_rate = None;
                }
            }
            DecodeCommand::SetLoop { item, range, place } => self.set_loop(item, range, place),
            DecodeCommand::Shutdown => {}
        }
        self.publish_queue();
    }

    /// Boucle posée, déplacée ou retirée sur `item`.
    fn set_loop(&mut self, item: QueueItemId, range: Option<LoopRange>, place: LoopPlace) {
        {
            let queue = lock(&self.queue);
            self.loops.retain(|id, _| queue.index_of(*id).is_some());
        }
        match range {
            Some(range) => self.loops.insert(item, range),
            None => self.loops.remove(&item),
        };
        if let Some(fade) = self.fade.as_mut().filter(|fade| fade.next.item == item) {
            fade.next.source.set_loop(range);
        }
        match place {
            LoopPlace::Unheard => {
                if let Some(active) = self.current.as_mut().filter(|active| active.item == item) {
                    active.source.set_loop(range);
                }
            }
            LoopPlace::After { epoch, keep } => self.queue_changed(epoch, keep),
            LoopPlace::Written { epoch, instance, cut, frame } => {
                self.epoch = epoch;
                self.splice(instance, range, cut, frame);
            }
        }
    }

    /// La boucle de la lecture `instance` change ; la sortie garde ce qui précède la trame
    /// rendue `cut`. Rien de plus n'est décodé : la boucle s'applique à la suite. Sinon le
    /// décodage revient à `cut`, même s'il était passé à la piste suivante.
    fn splice(&mut self, instance: u64, range: Option<LoopRange>, cut: u64, frame: u64) {
        let ours = |active: &Active| active.source.info.id == instance;
        if self.fade.is_none()
            && let Some(active) = self.current.as_mut().filter(|active| ours(active) && active.source.produced() <= cut && active.source.accepts_loop(range))
        {
            active.source.set_loop(range);
            // Bloc entamé sous l'ancienne époque : la suite part dans un autre.
            self.outbox.extend(self.chunk.take());
            return;
        }
        let mut active = match self.current.take_if(|active| ours(active)).or_else(|| self.retired.take_if(|active| ours(active))) {
            Some(active) => active,
            None => match self.revive(instance, cut, frame) {
                Ok(active) => active,
                Err(error) => {
                    if let Some(started) = self.history.iter().find(|started| started.instance == instance) {
                        self.events.publish(PlayerEvent::Error { item: Some(started.item), path: None, message: error.to_string() });
                    }
                    self.queue_changed(self.epoch, instance);
                    return;
                }
            },
        };
        let cut = cut.min(active.source.produced());
        active.source.set_loop(range);
        let back = if active.source.starts_after(cut) { active.source.resume_at(frame, cut) } else { active.source.rewind(cut) };
        if let Err(error) = back {
            self.error(active.item, &active.source.info.path, &error);
        }
        // La suivante, déjà ouverte, attendra la fin de la boucle.
        if let Some(next) = self.current.as_ref().map(|next| next.item)
            && let Some(prepared) = self.reuse(next, 0)
        {
            let entry = lock(&self.queue).items.iter().find(|entry| entry.id == next).cloned();
            if let Some(entry) = entry {
                self.repend(entry, prepared);
            }
        }
        let started = self.chunk.take();
        self.outbox.extend(started);
        self.outbox.retain(|chunk| chunk.first < cut && chunk.track.as_ref().is_some_and(|track| track.id == instance));
        self.fade = None;
        self.skip_from = None;
        if let Some(kept) = self.history.iter().position(|started| started.instance == instance) {
            self.history.truncate(kept + 1);
        }
        self.current_preloaded = active.source.preloaded();
        self.current = Some(active);
        self.exhausted = false;
        self.end_sent = false;
        self.spawn_pending();
    }

    /// Rouvre la piste d'une lecture passée, pour la reprendre à la trame `frame` (rendue
    /// après `produced` autres).
    fn revive(&mut self, instance: u64, produced: u64, frame: u64) -> io::Result<Active> {
        let gone = || io::Error::new(io::ErrorKind::NotFound, "Entrée retirée de la file");
        let item = self.history.iter().find(|started| started.instance == instance).map(|started| started.item).ok_or_else(gone)?;
        let entry = lock(&self.queue).items.iter().find(|entry| entry.id == item).cloned().ok_or_else(gone)?;
        let prepared = prepare_track(&entry.path, entry.track, entry.range, 0, self.network_budget(), self.sources.as_ref())?;
        let previous = self.album_before(item);
        let mut active = self.make_active(prepared, &entry, previous.as_deref(), Some(instance))?;
        active.source.resume_at(frame, produced)?;
        Ok(active)
    }

    /// File modifiée : on garde la lecture `keep` ; si le décodage l'a dépassée, il reprend
    /// juste après elle, d'après la nouvelle file.
    fn queue_changed(&mut self, epoch: u64, keep: u64) {
        self.epoch = epoch;
        let decoding_keep = self.current.as_ref().is_some_and(|active| active.source.info.id == keep);
        if decoding_keep {
            // La suivante a pu changer : fondu commencé abandonné, préparation refaite.
            let next = self.current.as_ref().and_then(|active| lock(&self.queue).after(active.item, active.index));
            if self.fade.as_ref().is_some_and(|fade| Some(fade.next.item) != next.as_ref().map(|item| item.id)) {
                self.fade = None;
            }
            self.spawn_pending();
            return;
        }
        let Some(kept) = self.history.iter().position(|started| started.instance == keep) else { return };
        let (item, index, album) = (self.history[kept].item, self.history[kept].index, self.history[kept].album.clone());
        self.history.truncate(kept + 1);
        self.discard();
        let next = lock(&self.queue).after(item, index);
        match next {
            Some(next) => {
                let prepared = self.take_prepared(&next);
                if let Err(error) = prepared.and_then(|prepared| self.open(prepared, &next, 0, album.as_deref())) {
                    self.error(next.id, &next.path, &error);
                    self.skip_from = Some((next.id, self.index_of(next.id)));
                    self.exhausted = false;
                }
            }
            None => {
                self.exhausted = true;
            }
        }
        self.end_sent = false;
    }
}

/// Erreur de lecture qu'une réouverture peut surmonter : ni fichier abîmé, ni format
/// inconnu, ni flux en direct, ni piste déjà en mémoire.
fn retryable(active: &Active, error: &io::Error) -> bool {
    use io::ErrorKind::{InvalidData, InvalidInput, OutOfMemory, UnexpectedEof, Unsupported};
    !active.source.info.live
        && active.source.reads_storage()
        && active.failures < RETRY_DELAYS.len()
        && !matches!(error.kind(), InvalidData | InvalidInput | OutOfMemory | UnexpectedEof | Unsupported)
}
