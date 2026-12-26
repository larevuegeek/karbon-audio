//! Décodeur d'une piste qui peut tourner en boucle : arrivé à B (ou à la fin), il se replace
//! à A et le flux continue comme si de rien n'était. Placé sous toutes les conversions (DSD →
//! PCM, rééchantillonnage) : leurs filtres ne voient pas le raccord.
//!
//! Les sauts faits sont retenus : la source de la piste en déduit la place entendue, et peut
//! revenir en arrière quand la boucle change alors que la suite est déjà décodée. Un
//! déplacement lent à A (disque, codec) est préparé d'avance par un second décodeur.

use crate::decoder::{AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, SampleFormat};
use crate::tags::Tags;
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Ouvre un second décodeur de la même piste.
pub(super) type DecoderOpener = Arc<dyn Fn() -> io::Result<Box<dyn AudioDecoder>> + Send + Sync>;

/// Retour à A plus lent que ceci : les suivants se préparent d'avance.
const SLOW_JUMP: Duration = Duration::from_millis(200);
/// Sauts retenus ; la réserve de la sortie en porte bien moins.
const MAX_JUMPS: usize = 4096;

/// Saut fait après `read` trames lues : la suite vient de la trame `frame` de la piste.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Jump {
    pub read: u64,
    pub frame: u64,
}

/// Boucle et place d'un [`LoopDecoder`], en trames du décodeur. `read` compte tout ce qui a
/// été lu depuis le départ, tours compris.
#[derive(Debug, Clone)]
pub(super) struct LoopState {
    /// Début et fin (`None` : fin de la piste).
    range: Option<(u64, Option<u64>)>,
    /// Prochaine trame à lire dans la piste.
    position: u64,
    read: u64,
    origin: Jump,
    jumps: VecDeque<Jump>,
    /// Retour en arrière : sauts à refaire, puis la boucle s'applique après `hold` trames lues.
    replay: VecDeque<Jump>,
    hold: u64,
    /// Le décodeur est à placer sur `position` avant de lire.
    misplaced: bool,
    /// Rien de lu depuis le dernier retour à A.
    fresh_lap: bool,
}

impl Default for LoopState {
    fn default() -> Self {
        Self::starting_at(None, 0)
    }
}

impl LoopState {
    fn starting_at(range: Option<(u64, Option<u64>)>, position: u64) -> Self {
        Self { range, position, read: 0, origin: Jump { read: 0, frame: position }, jumps: VecDeque::new(), replay: VecDeque::new(), hold: 0, misplaced: false, fresh_lap: false }
    }

    pub fn set_range(&mut self, range: Option<(u64, Option<u64>)>) {
        self.range = range;
    }

    pub fn is_looping(&self) -> bool {
        self.range.is_some()
    }

    /// Dernier saut fait quand `read` trames étaient lues, ou le départ.
    fn last_jump(&self, read: u64) -> Jump {
        self.jumps.iter().rev().find(|jump| jump.read <= read).copied().unwrap_or(self.origin)
    }

    /// Sauts faits, du plus récent au plus ancien.
    pub fn recent_jumps(&self) -> impl Iterator<Item = Jump> {
        self.jumps.iter().rev().copied()
    }

    pub fn origin(&self) -> Jump {
        self.origin
    }

    /// Part de la trame `position` comme si `read` autres étaient déjà lues ; la boucle
    /// s'applique après `hold` trames lues.
    pub fn resume(&mut self, position: u64, read: u64, hold: u64) {
        *self = Self { read, hold, origin: Jump { read, frame: position }, misplaced: true, ..Self::starting_at(self.range, position) };
    }

    /// La boucle `range` peut s'appliquer telle quelle à ce qui suit `read` trames lues : rien
    /// de lu d'avance n'est à refaire.
    pub fn follows(&self, read: u64, range: Option<(u64, Option<u64>)>) -> bool {
        let last = self.last_jump(self.read);
        let place = last.frame + read.saturating_sub(last.read);
        let crossed = range.and_then(|(_, end)| end).is_some_and(|end| place < end && end <= self.position);
        last.read <= read.max(self.origin.read) && !crossed
    }

    /// Reprend la lecture après `start` trames lues, par le même chemin jusqu'à `hold`, puis
    /// selon la boucle.
    pub fn rewind(&mut self, start: u64, hold: u64) {
        let start = start.max(self.origin.read);
        let last = self.last_jump(start);
        self.replay = self.jumps.iter().filter(|jump| (start + 1..=hold).contains(&jump.read)).copied().collect();
        self.jumps.retain(|jump| jump.read <= start);
        self.position = last.frame + (start - last.read);
        self.read = start;
        self.hold = hold;
        self.misplaced = true;
        self.fresh_lap = false;
    }

    /// Reprend l'état d'un décodeur remplacé (piste rouverte après une erreur).
    pub fn resume_from(&mut self, previous: &LoopState) {
        *self = previous.clone();
        self.misplaced = true;
    }

    fn jump(&mut self, frame: u64) {
        self.position = frame;
        self.misplaced = true;
        self.fresh_lap = true;
        self.jumps.push_back(Jump { read: self.read, frame });
        if self.jumps.len() > MAX_JUMPS
            && let Some(oldest) = self.jumps.pop_front()
        {
            self.origin = oldest;
        }
    }

    /// Trames à lire avant le prochain saut connu, et sa cible.
    fn next_jump(&self) -> Option<(u64, u64)> {
        if let Some(jump) = self.replay.front() {
            return Some((jump.read.saturating_sub(self.read), jump.frame));
        }
        let (start, end) = self.range?;
        let end = end?;
        let held = self.position + self.hold.saturating_sub(self.read);
        (held < end).then(|| (end - self.position, start))
    }

    /// Le décodeur a rendu `frames` trames ; `target` : cible du saut atteint.
    fn advance(&mut self, frames: u64, target: Option<u64>) {
        self.position += frames;
        self.read += frames;
        self.fresh_lap &= frames == 0;
        if let Some(target) = target {
            self.replay.pop_front();
            self.jump(target);
        }
    }

    /// Fin de la piste : retour à A, sauf si la boucle n'a rien rendu.
    fn wrap_at_end(&mut self) -> bool {
        let Some((start, _)) = self.range.filter(|_| !self.fresh_lap) else { return false };
        let target = self.replay.pop_front().map_or(start, |jump| jump.frame);
        self.jump(target);
        true
    }

    /// Le décodeur, replacé, est à la trame `reached`.
    fn placed(&mut self, reached: u64) {
        if let Some(last) = self.jumps.back_mut().filter(|last| last.read == self.read && last.frame == self.position) {
            last.frame = reached;
        }
        self.position = reached;
        self.misplaced = false;
    }
}

pub(super) type SharedLoop = Arc<Mutex<LoopState>>;

pub(super) fn lock(state: &SharedLoop) -> MutexGuard<'_, LoopState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Bloc copié hors du décodeur.
struct Head {
    spec: AudioSpec,
    frames: usize,
    ints: Vec<Vec<i32>>,
    floats: Vec<Vec<f32>>,
    bytes: Vec<Vec<u8>>,
}

impl Head {
    fn new(spec: AudioSpec, block: Option<AudioBlock<'_>>) -> Self {
        let channels = usize::from(spec.channels);
        let mut head = Self { spec, frames: 0, ints: vec![Vec::new(); channels], floats: vec![Vec::new(); channels], bytes: vec![Vec::new(); channels] };
        if let Some(block) = block {
            head.frames = block.frames;
            match block.planes {
                AudioPlanes::Int(planes) => head.ints = planes.to_vec(),
                AudioPlanes::Float(planes) => head.floats = planes.to_vec(),
                AudioPlanes::Dsd(planes) => head.bytes = planes.to_vec(),
            }
        }
        head
    }

    fn block(&self) -> AudioBlock<'_> {
        let planes = match self.spec.format {
            SampleFormat::Int { .. } => AudioPlanes::Int(&self.ints),
            SampleFormat::Float => AudioPlanes::Float(&self.floats),
            SampleFormat::Dsd => AudioPlanes::Dsd(&self.bytes),
        };
        AudioBlock { spec: self.spec, frames: self.frames, planes }
    }
}

/// Décodeur placé d'avance à la trame `at`, son premier bloc déjà décodé.
struct Spare {
    at: u64,
    ready: JoinHandle<io::Result<(Box<dyn AudioDecoder>, Head)>>,
}

impl Spare {
    fn prepare(at: u64, open: impl FnOnce() -> io::Result<Box<dyn AudioDecoder>> + Send + 'static) -> Option<Self> {
        let prepare = move || {
            let mut decoder = open()?;
            if decoder.seek(at)? != at {
                return Err(io::Error::other("Début de boucle hors d'atteinte"));
            }
            let spec = decoder.spec();
            let head = Head::new(spec, decoder.next_block()?);
            Ok((decoder, head))
        };
        let ready = std::thread::Builder::new().name("karbon-audio-loop".into()).spawn(prepare).ok()?;
        Some(Self { at, ready })
    }
}

pub(super) struct LoopDecoder {
    inner: Box<dyn AudioDecoder>,
    state: SharedLoop,
    opener: Option<DecoderOpener>,
    spare: Option<Spare>,
    /// Premier bloc d'un second décodeur qui vient de prendre le relais.
    head: Option<Head>,
    /// Bloc rendu par `head`, et bloc vide rendu à la fin d'un tour.
    served: Head,
    /// Retour à A en cours de mesure.
    jumped_at: Option<Instant>,
}

impl LoopDecoder {
    /// `opener` : pour un second décodeur, si le retour à A est lent.
    pub fn new(inner: Box<dyn AudioDecoder>, opener: Option<DecoderOpener>) -> (Self, SharedLoop) {
        let state = SharedLoop::default();
        let served = Head::new(inner.spec(), None);
        (Self { inner, state: Arc::clone(&state), opener, spare: None, head: None, served, jumped_at: None }, state)
    }

    /// Place le décodeur là où la suite commence.
    fn place(&mut self) -> io::Result<()> {
        let mut state = lock(&self.state);
        if !state.misplaced {
            return Ok(());
        }
        let target = state.position;
        let looping = state.range.is_some_and(|(start, _)| start == target);
        self.head = None;
        self.jumped_at = looping.then(Instant::now);
        // Le décodeur préparé prend le relais ; l'ancien se prépare pour le tour suivant.
        if looping
            && let Some(spare) = self.spare.take().filter(|spare| spare.at == target)
            && let Ok(Ok((decoder, head))) = spare.ready.join()
        {
            let old = std::mem::replace(&mut self.inner, decoder);
            self.spare = Spare::prepare(target, move || Ok(old));
            self.head = Some(head);
            state.placed(target);
            return Ok(());
        }
        let reached = self.inner.seek(target)?;
        state.placed(reached);
        Ok(())
    }

    fn restart(&mut self, reached: u64) -> u64 {
        self.head = None;
        self.jumped_at = None;
        let mut state = lock(&self.state);
        *state = LoopState::starting_at(state.range, reached);
        reached
    }
}

impl AudioDecoder for LoopDecoder {
    fn spec(&self) -> AudioSpec {
        self.inner.spec()
    }

    fn total_frames(&self) -> Option<u64> {
        self.inner.total_frames()
    }

    fn estimated_total_frames(&self) -> Option<u64> {
        self.inner.estimated_total_frames()
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        self.place()?;
        let Self { inner, state, opener, spare, head, served, jumped_at } = self;
        let mut state = lock(state);
        let block = match head.take().filter(|head| head.frames > 0) {
            Some(head) => {
                *served = head;
                Some(served.block())
            }
            None => match inner.next_block()? {
                Some(block) => Some(block),
                None if state.wrap_at_end() => {
                    // Fin de la piste : un bloc vide, le suivant repart de A.
                    served.frames = 0;
                    return Ok(Some(served.block()));
                }
                None => None,
            },
        };
        let Some(mut block) = block else { return Ok(None) };
        if !state.is_looping() {
            *spare = None;
        } else if block.spec.format == SampleFormat::Dsd {
            // Dernier octet entamé : retiré, le DSD se raccorde par octets.
            block.frames &= !7;
        }
        let next = state.next_jump().filter(|&(left, _)| left <= block.frames as u64);
        if let Some((left, _)) = next {
            block.frames = left as usize;
        }
        state.advance(block.frames as u64, next.map(|(_, target)| target));
        if block.frames > 0
            && let Some(since) = jumped_at.take()
            && since.elapsed() >= SLOW_JUMP
            && spare.is_none()
            && let (Some(open), Some((start, _))) = (opener.clone(), state.range)
        {
            *spare = Spare::prepare(start, move || open());
        }
        Ok(Some(block))
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let reached = self.inner.seek(frame)?;
        Ok(self.restart(reached))
    }

    fn seek_near(&mut self, frame: u64) -> io::Result<u64> {
        // Une position estimée ferait manquer B de quelques dixièmes de seconde.
        if lock(&self.state).is_looping() {
            return self.seek(frame);
        }
        let reached = self.inner.seek_near(frame)?;
        Ok(self.restart(reached))
    }

    fn take_stream_tags(&mut self) -> Option<Tags> {
        self.inner.take_stream_tags()
    }
}

#[cfg(test)]
#[path = "loop_decoder_tests.rs"]
mod tests;
