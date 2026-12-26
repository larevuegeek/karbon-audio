//! Lecteur audio : une poignée légère côté appelant, deux threads côté son.
//!
//! ```text
//! décodage (file, pré-ouverture, ReplayGain, rééchantillonnage, fondu enchaîné)
//!     → tampon sans verrou de plusieurs secondes →
//! sortie (égaliseur, volume, anti-pop, carte son, horloge, événements)
//! ```
//!
//! [`AudioPlayer`] est `Clone + Send + Sync` : une copie par route d'un serveur web, sans
//! verrou à ajouter. Les ordres partent par canal ; la file se modifie aussitôt (les
//! identifiants sont rendus tout de suite) ; l'état courant se lit dans un instantané ; les
//! événements se reçoivent par abonnement, en bloquant ou dans du code `async`. Les threads
//! s'arrêtent quand la dernière copie disparaît.

use super::decode_thread::{DecodeThread, RingState};
use super::output_thread::{OutputOpener, OutputThread, system_opener};
use super::track_source::SourceProvider;
use super::loop_range::LoopRange;
use super::play_queue::{QueueItem, QueueItemId, QueueModel, QueueSnapshot, RepeatMode, SharedQueue, lock};
use crate::library::TrackRef;
use super::player_events::{EventHub, EventSubscription};
use super::player_options::{CrossfadeSettings, PlayerOptions, ReplayGainSettings};
use super::sample_chunk::SampleChunk;
use super::spsc_queue::spsc_queue;
use crate::decoder::AudioSpec;
use crate::dsp::EqualizerSettings;
use crate::source::codec::AudioCodec;
use crate::output::{HardwareFormat, OutputFallback, OutputOptions};
use crate::tags::Tags;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use crate::dsp::{MAX_SPEED, MIN_SPEED, is_normal_speed};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq)]
pub(super) enum PlayerCommand {
    /// Joue l'entrée `item` de la file à partir de la trame `frame`.
    Start { item: QueueItemId, frame: u64 },
    /// La file vient d'être modifiée.
    QueueChanged,
    Next,
    Previous,
    Pause,
    Resume,
    Seek(f64),
    Stop,
    SetVolume(f32),
    SetReplayGain(ReplayGainSettings),
    SetCrossfade(Option<CrossfadeSettings>),
    SetEqualizer(Option<EqualizerSettings>),
    SetSpeed(f32),
    SetLoop { item: QueueItemId, range: Option<LoopRange> },
    ReleaseOutput,
    Shutdown,
}

/// Vitesse ramenée dans les bornes ; 1 tout près de la normale (aucun traitement).
pub(super) fn clamp_speed(speed: f32) -> f32 {
    let speed = if speed.is_finite() { speed.clamp(MIN_SPEED, MAX_SPEED) } else { 1.0 };
    if is_normal_speed(speed) { 1.0 } else { speed }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PlaybackState {
    #[default]
    Idle,
    Playing,
    Paused,
}

/// Instantané de l'état du lecteur.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct PlayerStatus {
    pub state: PlaybackState,
    /// Entrée de la file entendue (pas forcément celle en cours de décodage).
    pub item: Option<QueueItemId>,
    pub path: Option<PathBuf>,
    /// Format joué : celui du fichier, ou après conversion (voir `chain`).
    pub source: Option<AudioSpec>,
    /// Traitements de la piste entendue, du fichier au format joué.
    pub chain: Option<PlaybackChain>,
    pub hardware: Option<HardwareFormat>,
    /// Position entendue dans la piste, d'après l'horloge du périphérique.
    pub position_seconds: f64,
    /// Durée annoncée par le fichier, sinon estimée (MP3 sans en-tête : taille sur débit).
    pub duration_seconds: Option<f64>,
    /// Trames matérielles jouées depuis le dernier déplacement (compteur brut de l'horloge).
    pub played_hardware_frames: u64,
    /// Instant de lecture de ce compteur (pour mesurer le rythme de l'horloge).
    #[cfg_attr(feature = "serde", serde(skip))]
    pub clock_sampled_at: Option<Instant>,
    /// Trames écrites pas encore entendues.
    pub latency_frames: u64,
    /// Entrées après la piste en cours.
    pub queued: usize,
    /// Audio décodé d'avance, en secondes.
    pub buffered_seconds: f64,
    /// Volume logiciel, de 0 à 1.
    pub volume: f32,
    /// Réglages de l'égaliseur (`None` : désactivé).
    pub equalizer: Option<EqualizerSettings>,
    /// L'égaliseur agit sur ce qu'on entend (faux en DSD ou avec des réglages neutres).
    pub equalizer_active: bool,
    /// Vitesse de lecture (1 : normale).
    pub speed: f32,
    /// Boucle A-B de la piste entendue (`AudioPlayer::set_loop`).
    pub loop_range: Option<LoopRange>,
    /// Tags portés par le flux entendu (radio Ogg chaînée : morceau en cours) ; `None`
    /// pour un fichier, dont les tags se lisent à part.
    pub stream_tags: Option<Tags>,
    pub last_error: Option<String>,
}

/// Ce que le lecteur fait du son de la piste entendue, du fichier jusqu'au format joué.
/// L'égaliseur, la vitesse et le volume sont donnés à part dans `PlayerStatus`, la
/// conversion par la sortie dans `HardwareFormat`.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct PlaybackChain {
    /// Codec ; `None` quand le flux ne le dit pas (Ogg reçu en flux).
    pub codec: Option<AudioCodec>,
    /// Format décodé, avant toute conversion.
    pub decoded: AudioSpec,
    /// DSD converti en PCM à cette fréquence (la sortie ne prend pas le DSD).
    pub dsd_to_pcm: Option<u32>,
    /// Coefficients du passe-bas (fenêtre de Blackman) de cette conversion.
    pub dsd_filter_taps: Option<u32>,
    /// Multicanal réduit en stéréo (ITU-R BS.775).
    pub downmixed: bool,
    /// DSD multicanal réduit en stéréo puis recodé en DSD (`MultichannelDsd::StereoDsd`) :
    /// le DAC reçoit du DSD, mais plus le flux d'origine. Va avec `downmixed`.
    pub dsd_remodulated: bool,
    /// Canaux envoyés quand la sortie refuse ceux du fichier : mono dupliqué, canaux
    /// ajoutés en silence (HDMI). Les échantillons ne sont pas convertis.
    pub expanded_to: Option<u16>,
    /// Rééchantillonné depuis cette fréquence, vers celle de `PlayerStatus::source`.
    pub resampled_from: Option<u32>,
    /// Gain ReplayGain appliqué, en dB (préampli compris).
    pub replay_gain_db: Option<f32>,
    /// Sortie demandée non obtenue : pourquoi (périphérique occupé, DoP refusé…).
    pub fallback: Option<OutputFallback>,
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub enum PlayerEvent {
    /// Une piste devient audible ; `gapless` : enchaînée sans rouvrir le périphérique.
    TrackStarted { item: QueueItemId, path: PathBuf, hardware: HardwareFormat, gapless: bool },
    /// Une piste a été entièrement jouée.
    TrackEnded { item: QueueItemId, path: PathBuf },
    /// Plus rien à jouer.
    QueueFinished,
    Error { item: Option<QueueItemId>, path: Option<PathBuf>, message: String },
    /// La sortie a cessé de répondre (DAC débranché…) : la lecture reprend là où on
    /// l'entendait, sur la même sortie si elle revient, sinon sur celle par défaut.
    OutputLost { message: String },
    /// Les tags du flux entendu changent (radio Ogg chaînée : nouveau morceau), au moment
    /// où on l'entend. Aussi rendus par `PlayerStatus::stream_tags`.
    TagsChanged { item: QueueItemId, path: PathBuf, tags: Tags },
    /// Retour au début de la boucle A-B (`AudioPlayer::set_loop`) : on entend de nouveau la
    /// piste depuis `position_seconds`. Ni `TrackEnded`, ni `TrackStarted`.
    Looped { item: QueueItemId, path: PathBuf, position_seconds: f64 },
    /// La musique est revenue après un silence dû à la lecture (disque, réseau ou piste
    /// suivante trop lents), d'au moins 300 ms. `position_seconds` : où la piste `item`
    /// reprend ; `silence_seconds` : durée entendue du silence. En DSD, la carte a reçu
    /// du silence DSD pendant ce temps (le DAC garde le DSD).
    BufferUnderrun { item: QueueItemId, path: PathBuf, position_seconds: f64, silence_seconds: f64 },
}

/// Blocs au plus dans le tampon (chacun dure au moins 50 ms).
const RING_CHUNKS: usize = 4096;

struct Inner {
    commands: Sender<PlayerCommand>,
    status: Arc<Mutex<PlayerStatus>>,
    queue: SharedQueue,
    events: Arc<EventHub>,
    /// Abonnement par défaut (`next_event`, `try_event`).
    default_events: Mutex<EventSubscription>,
    next_id: AtomicU64,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        let _ = self.commands.send(PlayerCommand::Shutdown);
        for thread in self.threads.get_mut().unwrap_or_else(PoisonError::into_inner).drain(..) {
            let _ = thread.join();
        }
    }
}

/// Lecteur local. Cloner la poignée est gratuit ; toutes les copies pilotent le même lecteur.
#[derive(Clone)]
pub struct AudioPlayer {
    inner: Arc<Inner>,
}

impl AudioPlayer {
    /// Démarre les threads de lecture avec les réglages par défaut ; le périphérique n'est
    /// ouvert qu'à la première lecture.
    pub fn new(output: OutputOptions) -> io::Result<Self> {
        Self::with_options(PlayerOptions { output, ..PlayerOptions::default() })
    }

    pub fn with_options(options: PlayerOptions) -> io::Result<Self> {
        Self::with_output(options, system_opener(), None)
    }

    /// Avec des sources fournies par l'application : pour les chemins qu'elle reconnaît
    /// (radio en cours, fichier encore en téléchargement), le flux à lire à la place du
    /// fichier. Un flux en direct n'a ni durée ni déplacement.
    pub fn with_sources(options: PlayerOptions, sources: SourceProvider) -> io::Result<Self> {
        Self::with_output(options, system_opener(), Some(sources))
    }

    #[cfg(test)]
    pub(super) fn with_opener(options: PlayerOptions, opener: OutputOpener) -> io::Result<Self> {
        Self::with_output(options, opener, None)
    }

    /// Avec une sortie fournie par l'application (`opener`), appelée à chaque format ; les
    /// sources comme pour `with_sources`.
    pub fn with_output(options: PlayerOptions, opener: OutputOpener, sources: Option<SourceProvider>) -> io::Result<Self> {
        if let Some(settings) = &options.equalizer {
            settings.validate()?;
        }
        let (command_sender, command_receiver) = mpsc::channel();
        let (decode_sender, decode_receiver) = mpsc::channel();
        let status = Arc::new(Mutex::new(PlayerStatus { volume: options.volume.clamp(0.0, 1.0), equalizer: options.equalizer.clone(), speed: clamp_speed(options.speed), ..PlayerStatus::default() }));
        let queue: SharedQueue = Arc::new(Mutex::new(QueueModel::default()));
        let events = Arc::new(EventHub::default());
        let default_events = Mutex::new(events.subscribe());
        let (filled_producer, filled_consumer) = spsc_queue::<SampleChunk>(RING_CHUNKS);
        let (free_producer, free_consumer) = spsc_queue::<SampleChunk>(RING_CHUNKS);
        let ring = Arc::new(RingState::new());
        let decoder = DecodeThread::new(decode_receiver, Arc::clone(&events), Arc::clone(&status), Arc::clone(&queue), filled_producer, free_consumer, Arc::clone(&ring), options.clone(), sources);
        let output = OutputThread::new(command_receiver, decode_sender, Arc::clone(&events), Arc::clone(&status), Arc::clone(&queue), filled_consumer, free_producer, Arc::clone(&ring), options, opener);
        let decode_thread = std::thread::Builder::new().name("karbon-audio-decode".into()).spawn(move || decoder.run())?;
        let _ = ring.decode_thread.set(decode_thread.thread().clone());
        let output_thread = std::thread::Builder::new().name("karbon-audio-output".into()).spawn(move || output.run())?;
        let _ = ring.output_thread.set(output_thread.thread().clone());
        Ok(Self {
            inner: Arc::new(Inner {
                commands: command_sender,
                status,
                queue,
                events,
                default_events,
                next_id: AtomicU64::new(1),
                threads: Mutex::new(vec![output_thread, decode_thread]),
            }),
        })
    }

    fn send(&self, command: PlayerCommand) -> io::Result<()> {
        self.inner.commands.send(command).map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "Le thread de lecture est arrêté"))
    }

    fn new_items(&self, tracks: impl IntoIterator<Item = TrackRef>) -> Vec<QueueItem> {
        tracks
            .into_iter()
            .map(|TrackRef { path, track, range }| QueueItem { id: QueueItemId(self.inner.next_id.fetch_add(1, Ordering::Relaxed)), path, track, range })
            .collect()
    }

    /// Modifie la file puis prévient la sortie.
    fn edit<T>(&self, change: impl FnOnce(&mut QueueModel) -> T) -> io::Result<T> {
        let result = {
            let mut queue = lock(&self.inner.queue);
            let result = change(&mut queue);
            queue.revision += 1;
            result
        };
        self.send(PlayerCommand::QueueChanged)?;
        Ok(result)
    }

    // ----- Lecture -----

    /// Remplace la file par ce fichier et le joue.
    pub fn play(&self, track: impl Into<TrackRef>) -> io::Result<QueueItemId> {
        Ok(self.play_all([track.into()], 0)?[0])
    }

    /// Remplace la file par ces fichiers et joue celui d'indice `start`.
    pub fn play_all(&self, tracks: impl IntoIterator<Item = impl Into<TrackRef>>, start: usize) -> io::Result<Vec<QueueItemId>> {
        let items = self.new_items(tracks.into_iter().map(Into::into));
        let ids: Vec<QueueItemId> = items.iter().map(|item| item.id).collect();
        let Some(&first) = ids.get(start.min(ids.len().saturating_sub(1))) else {
            self.stop()?;
            return Ok(ids);
        };
        {
            let mut queue = lock(&self.inner.queue);
            queue.items = items;
            // En cours dès la demande : un `enqueue` qui suit ne relance pas la lecture.
            queue.current = Some(first);
            queue.revision += 1;
        }
        self.send(PlayerCommand::Start { item: first, frame: 0 })?;
        Ok(ids)
    }

    /// Joue une entrée de la file ; faux si elle n'y est pas.
    pub fn jump(&self, item: QueueItemId) -> io::Result<bool> {
        {
            let mut queue = lock(&self.inner.queue);
            if queue.index_of(item).is_none() {
                return Ok(false);
            }
            queue.current = Some(item);
        }
        self.send(PlayerCommand::Start { item, frame: 0 })?;
        Ok(true)
    }

    pub fn next(&self) -> io::Result<()> {
        self.send(PlayerCommand::Next)
    }

    /// Piste précédente, ou début de la piste en cours après 3 s de lecture.
    pub fn previous(&self) -> io::Result<()> {
        self.send(PlayerCommand::Previous)
    }

    pub fn pause(&self) -> io::Result<()> {
        self.send(PlayerCommand::Pause)
    }

    pub fn resume(&self) -> io::Result<()> {
        self.send(PlayerCommand::Resume)
    }

    pub fn toggle_pause(&self) -> io::Result<()> {
        match self.status().state {
            PlaybackState::Paused => self.resume(),
            _ => self.pause(),
        }
    }

    pub fn seek(&self, seconds: f64) -> io::Result<()> {
        self.send(PlayerCommand::Seek(seconds.max(0.0)))
    }

    /// Arrête la lecture ; la file est gardée. La sortie reste ouverte le temps de
    /// `keep_output_after_stop`.
    pub fn stop(&self) -> io::Result<()> {
        self.send(PlayerCommand::Stop)
    }

    /// Rend la sortie au système tout de suite : gardée après un arrêt, ou ouverte pendant
    /// une pause (la reprise la rouvre). Sans effet pendant la lecture.
    pub fn release_output(&self) -> io::Result<()> {
        self.send(PlayerCommand::ReleaseOutput)
    }

    // ----- File -----

    /// Ajoute en fin de file (enchaîné sans blanc si le format est identique) ; démarre la
    /// lecture si rien ne jouait.
    pub fn enqueue(&self, track: impl Into<TrackRef>) -> io::Result<QueueItemId> {
        Ok(self.enqueue_all([track.into()])?[0])
    }

    pub fn enqueue_all(&self, tracks: impl IntoIterator<Item = impl Into<TrackRef>>) -> io::Result<Vec<QueueItemId>> {
        let items = self.new_items(tracks.into_iter().map(Into::into));
        let ids: Vec<QueueItemId> = items.iter().map(|item| item.id).collect();
        // Décidé sous le verrou de la file : `play` y a déjà inscrit sa piste, même si le
        // thread de lecture n'a pas encore traité l'ordre.
        let start = self.edit(|queue| {
            let idle = queue.current.is_none();
            queue.items.extend(items);
            let first = ids.first().copied().filter(|_| idle);
            if first.is_some() {
                queue.current = first;
            }
            first
        })?;
        if let Some(first) = start {
            self.send(PlayerCommand::Start { item: first, frame: 0 })?;
        }
        Ok(ids)
    }

    /// Ajoute juste après la piste en cours.
    pub fn enqueue_next(&self, track: impl Into<TrackRef>) -> io::Result<QueueItemId> {
        let item = self.new_items([track.into()]).remove(0);
        let id = item.id;
        self.edit(|queue| {
            let at = queue.current.and_then(|current| queue.index_of(current)).map_or(queue.items.len(), |index| index + 1);
            queue.items.insert(at, item);
        })?;
        Ok(id)
    }

    /// Retire une entrée ; si c'est celle qu'on entend, la suivante est jouée.
    pub fn remove(&self, item: QueueItemId) -> io::Result<bool> {
        let (present, current, next) = {
            let queue = lock(&self.inner.queue);
            let index = queue.index_of(item);
            let next = index.and_then(|index| queue.items.get(index + 1)).map(|item| item.id);
            (index.is_some(), queue.current, next)
        };
        if !present {
            return Ok(false);
        }
        if current == Some(item) {
            match next {
                Some(next) => self.send(PlayerCommand::Start { item: next, frame: 0 })?,
                None => self.send(PlayerCommand::Stop)?,
            }
        }
        self.edit(|queue| queue.items.retain(|entry| entry.id != item))?;
        Ok(true)
    }

    /// Déplace une entrée à la place `index`.
    pub fn move_item(&self, item: QueueItemId, index: usize) -> io::Result<bool> {
        self.edit(|queue| match queue.index_of(item) {
            Some(from) => {
                let entry = queue.items.remove(from);
                let to = index.min(queue.items.len());
                queue.items.insert(to, entry);
                true
            }
            None => false,
        })
    }

    /// Vide la file, sauf la piste en cours.
    pub fn clear_queue(&self) -> io::Result<()> {
        self.edit(|queue| {
            let current = queue.current;
            queue.items.retain(|entry| Some(entry.id) == current);
        })
    }

    pub fn set_repeat(&self, repeat: RepeatMode) -> io::Result<()> {
        self.edit(|queue| queue.repeat = repeat)
    }

    /// Boucle A-B sur l'entrée `item` : arrivée à la fin de `range`, la lecture reprend à son
    /// début, sans fin, sans blanc et à l'échantillon près (`None` : plus de boucle). Vaut
    /// quel que soit le mode de répétition, passe avant la piste suivante, et suit l'entrée
    /// tant qu'elle est dans la file. Posée, déplacée ou retirée pendant la lecture : effet
    /// immédiat. Fin passée depuis plus d'une seconde (déplacement au-delà) : la piste va
    /// jusqu'à sa fin, puis reprend au début de la boucle. Sans effet sur un flux en direct.
    /// Faux si l'entrée n'est pas dans la file.
    pub fn set_loop(&self, item: QueueItemId, range: Option<LoopRange>) -> io::Result<bool> {
        range.map_or(Ok(()), LoopRange::validate)?;
        if lock(&self.inner.queue).index_of(item).is_none() {
            return Ok(false);
        }
        self.send(PlayerCommand::SetLoop { item, range })?;
        Ok(true)
    }

    pub fn queue(&self) -> QueueSnapshot {
        lock(&self.inner.queue).snapshot()
    }

    // ----- Réglages -----

    /// Volume logiciel, de 0 à 1 (entendu aussitôt, sans clic). À 1, les échantillons sont intacts.
    pub fn set_volume(&self, volume: f32) -> io::Result<()> {
        self.send(PlayerCommand::SetVolume(volume))
    }

    /// ReplayGain : appliqué tout de suite (la piste entendue est reprise là où elle en est).
    pub fn set_replay_gain(&self, settings: ReplayGainSettings) -> io::Result<()> {
        self.send(PlayerCommand::SetReplayGain(settings))
    }

    /// Fondu enchaîné (`None` : enchaînement sans blanc), pour les transitions à venir.
    pub fn set_crossfade(&self, settings: Option<CrossfadeSettings>) -> io::Result<()> {
        self.send(PlayerCommand::SetCrossfade(settings))
    }

    /// Égaliseur paramétrique (`None` : désactivé), entendu aussitôt : fondu de 20 ms entre
    /// l'ancien et le nouveau réglage. Ignoré sur le DSD.
    pub fn set_equalizer(&self, settings: Option<EqualizerSettings>) -> io::Result<()> {
        if let Some(settings) = &settings {
            settings.validate()?;
        }
        self.send(PlayerCommand::SetEqualizer(settings))
    }

    /// Vitesse de lecture, de 0,5 à 3 (1 : normale), sans changer la hauteur ; entendue
    /// aussitôt. Ignorée sur le DSD. La position suit la piste (elle avance plus vite).
    pub fn set_speed(&self, speed: f32) -> io::Result<()> {
        self.send(PlayerCommand::SetSpeed(speed))
    }

    // ----- État et événements -----

    pub fn status(&self) -> PlayerStatus {
        self.inner.status.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Nouvel abonnement aux événements (un par client, par tâche…).
    pub fn subscribe(&self) -> EventSubscription {
        self.inner.events.subscribe()
    }

    /// Événement en attente sur l'abonnement par défaut.
    pub fn try_event(&self) -> Option<PlayerEvent> {
        self.inner.default_events.lock().unwrap_or_else(PoisonError::into_inner).try_next()
    }

    /// Attend le prochain événement de l'abonnement par défaut au plus `timeout`.
    pub fn next_event(&self, timeout: Duration) -> Option<PlayerEvent> {
        self.inner.default_events.lock().unwrap_or_else(PoisonError::into_inner).next_timeout(timeout)
    }
}

#[cfg(test)]
#[path = "audio_player_tests.rs"]
mod tests;
