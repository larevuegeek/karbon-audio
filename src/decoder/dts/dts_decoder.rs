//! Décodeur DTS Coherent Acoustics et DTS-HD : fichier `.dts` brut, conteneur DTS-HD
//! (`.dtshd`) ou DTS-CD (flux 14 bits rangé dans un WAVE PCM). Canaux dans l'ordre WAVE, sans
//! downmix. Sortie entière (16 ou 24 bits, bit à bit) pour un flux DTS-HD Master Audio (XLL),
//! flottante pour le Core et ses extensions avec perte (XCh, XXCh, X96, XBR) et pour le DTS
//! Express (LBR, sous-flux d'extension seul).
//!
//! Ligne de temps du flux : l'échantillon 0 est le premier de la première trame reconnue. En
//! mode gapless, un conteneur DTS-HD qui annonce le délai de l'encodeur et la durée d'origine
//! (chunk `AUPR-HDR`) ne rend que cette fenêtre.
//!
//! Corruption : une extension rejetée (CRC) est remplacée par la couche inférieure dans
//! `dts_frame`. Un paquet inutilisable (Core illisible, aucune couche décodable) est masqué par
//! du silence de même durée, puis l'historique des bancs est oublié comme après un
//! déplacement, si sa place dans le flux est sûre : flux d'écart et de taille de paquet
//! constants jusque-là, où l'écart au précédent paquet rendu est un multiple exact de cet
//! écart (paquets perdus compris, mot de synchronisation détruit) ; sinon paquet suivi
//! immédiatement d'un autre. (Un flux DTS-HD peut commencer par des paquets de taille
//! constante puis varier : l'écart des premiers paquets ne suffit pas.) Ailleurs (trame
//! tronquée par un montage, octets parasites, début ou fin du flux), le paquet n'est pas rendu
//! et n'occupe aucune durée, comme dans le décodeur de référence. Le repérage des trames pour
//! un déplacement ne les décode pas : dans un flux endommagé d'écart variable, la position
//! peut alors différer d'une trame après le dommage.
//!
//! Déplacement : position calculée quand les trames sont régulières (débit fixe), sinon index
//! clairsemé des trames vues ; les trames des 8192 échantillons qui précèdent la cible sont
//! décodées sans être rendues pour reconstituer l'historique du banc QMF, de l'ADPCM et du LFE
//! (et dépasser la reprise du premier paquet XLL). Un flux à débit variable (sous-flux
//! d'extension) annonce une durée estimée d'après ses premiers paquets.

use super::dts_frame::{DtsFormat, DtsLayout, FrameDecoder};
use super::dts_stream::{DtsStream, FrameMark};
use crate::decoder::{
    AudioBlock, AudioDecoder, AudioSpec, DecoderOptions, ReadSeek, SampleFormat, unsupported,
};
use crate::source::codec::dts::DTS_HD_MAGIC;
use crate::tags::id3_detector::skip_id3_tag;
use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom};

/// Écart minimal, en trames, entre deux entrées de l'index de déplacement.
const INDEX_STEP: u64 = 16;
/// Chunks lus au plus dans l'en-tête d'un conteneur DTS-HD.
const MAX_CHUNKS: usize = 64;
/// Échantillons décodés sans être rendus avant une cible de déplacement : l'historique ADPCM
/// (entier) converge en deçà, le rendu est alors identique à celui d'un décodage linéaire.
const PRIMING_SAMPLES: u64 = 8192;
/// Paquets lus à l'ouverture pour estimer la durée d'un flux à débit variable.
const ESTIMATE_PACKETS: usize = 32;
/// Paquets masqués au plus d'un coup (perte d'une longue plage du flux).
const MAX_CONCEALED: u64 = 1024;

/// Fenêtre annoncée par un conteneur DTS-HD, en échantillons à `sample_rate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Trim {
    sample_rate: u32,
    padding: u64,
    length: u64,
}

pub struct DtsDecoder {
    stream: DtsStream,
    frame: FrameDecoder,
    spec: AudioSpec,
    /// Fenêtre rendue sur la ligne de temps du flux : [first, end[.
    first: u64,
    end: Option<u64>,
    total: Option<u64>,
    /// Premier échantillon de la prochaine trame lue.
    stream_position: u64,
    /// Aucun échantillon antérieur n'est rendu (amorçage après un déplacement).
    output_from: u64,
    /// (position dans la source, premier échantillon), croissant.
    index: Vec<(u64, u64)>,
    samples_per_frame: u64,
    /// Écart des deux premières trames dans la source.
    spacing: Option<u64>,
    layout: DtsLayout,
    finished: bool,
    /// Écart des paquets pour le masquage (voir `open`), taille du premier paquet, et vrai tant
    /// que tous les paquets décodés l'ont eue (écart constant fiable).
    grid: Option<u64>,
    packet_length: u64,
    constant: bool,
    /// Position du dernier paquet rendu ou masqué depuis l'ouverture ou un déplacement.
    previous: Option<u64>,
    /// Dernier paquet inutilisable, en attente du suivant pour décider de son masquage.
    failed: Option<FrameMark>,
    /// Paquets de silence à rendre (de `silent_samples` échantillons) avant `held`.
    silent: u64,
    silent_samples: u64,
    /// Paquet lu (normalisé dans le flux) dont le décodage attend la fin du masquage.
    held: Option<FrameMark>,
    /// Paquets masqués (mesures).
    #[cfg(test)]
    pub(super) concealed: u64,
}

impl DtsDecoder {
    /// Fichier DTS brut, éventuellement précédé d'une étiquette ID3v2, ou conteneur DTS-HD
    /// dont seul le chunk `STRMDATA` est lu.
    pub fn from_source(mut source: Box<dyn ReadSeek>, options: DecoderOptions) -> io::Result<Self> {
        let end = source.seek(SeekFrom::End(0))?;
        source.seek(SeekFrom::Start(0))?;
        let mut header = Vec::with_capacity(16);
        (&mut source).take(16).read_to_end(&mut header)?;
        if header.starts_with(DTS_HD_MAGIC) {
            let (start, length, trim) = read_dts_hd_chunks(&mut source, end)?;
            return Self::open(source, start, length, trim.filter(|_| options.gapless));
        }
        skip_id3_tag(&mut source, &mut header)?;
        let start = source.stream_position()? - header.len() as u64;
        Self::open(source, start, end - start, None)
    }

    /// Flux DTS occupant `length` octets à partir de `start` (chunk data d'un WAVE).
    pub fn from_range(source: Box<dyn ReadSeek>, start: u64, length: u64) -> io::Result<Self> {
        Self::open(source, start, length, None)
    }

    fn open(
        source: Box<dyn ReadSeek>,
        start: u64,
        length: u64,
        trim: Option<Trim>,
    ) -> io::Result<Self> {
        let end = start.saturating_add(length);
        let (mut stream, _) = DtsStream::open(source, start, end)?;
        let mut frame = FrameDecoder::new();
        // La disposition de sortie est celle du premier paquet décodable (du premier paquet
        // XLL d'un flux qui en annonce).
        let mut marks = Vec::new();
        let layout = loop {
            let Some(mark) = stream.next_frame(true)? else {
                return Err(unsupported("Aucune trame DTS décodable"));
            };
            marks.push(mark);
            let _ = frame.decode(stream.frame_data());
            if let Some(layout) = frame.layout() {
                break layout;
            }
        };
        while marks.len() < ESTIMATE_PACKETS {
            match stream.next_frame(false)? {
                Some(mark) => marks.push(mark),
                None => break,
            }
        }
        let origin = marks[0].offset;
        let samples_per_frame = layout.output_samples(marks[0].samples).max(1);
        // Écart des deux premières trames, constant à débit fixe : il donne la durée. À débit
        // variable, durée estimée d'après l'écart moyen des premiers paquets.
        let regular = marks
            .windows(2)
            .all(|pair| pair[1].offset - pair[0].offset == marks[1].offset - origin);
        let spacing = marks
            .get(1)
            .filter(|second| second.offset > origin && regular)
            .map(|second| second.offset - origin);
        // Grille du masquage : plus petit écart des premiers paquets, si tous les autres en sont
        // des multiples (paquets perdus dès le début compris).
        let grid = marks
            .windows(2)
            .map(|pair| pair[1].offset - pair[0].offset)
            .min()
            .filter(|&step| {
                step > 0
                    && marks
                        .windows(2)
                        .all(|pair| (pair[1].offset - pair[0].offset).is_multiple_of(step))
            });
        let stream_length = match (spacing, marks.last()) {
            (Some(spacing), _) => (end - origin) / spacing * samples_per_frame,
            (None, Some(last)) if marks.len() > 1 && last.offset > origin => {
                let average = (last.offset - origin) as f64 / (marks.len() - 1) as f64;
                ((end - origin) as f64 / average) as u64 * samples_per_frame
            }
            _ => samples_per_frame,
        };
        // Fenêtre du conteneur, ramenée à la fréquence du Core décodé.
        let (first, window_end) = match trim {
            Some(trim) if trim.sample_rate > 0 => {
                let scale = |value: u64| {
                    value * u64::from(layout.sample_rate) / u64::from(trim.sample_rate)
                };
                let first = scale(trim.padding);
                (first, Some(first + scale(trim.length)))
            }
            _ => (0, None),
        };
        let total = window_end
            .unwrap_or(stream_length)
            .min(stream_length)
            .saturating_sub(first);
        frame.restart();
        stream.reposition(origin)?;
        Ok(Self {
            stream,
            frame,
            spec: AudioSpec {
                sample_rate: layout.sample_rate,
                channels: layout.channels() as u16,
                format: match layout.format {
                    DtsFormat::Float => SampleFormat::Float,
                    DtsFormat::Int(bits) => SampleFormat::Int { bits },
                },
            },
            first,
            end: window_end,
            total: Some(total),
            stream_position: 0,
            output_from: 0,
            index: vec![(origin, 0)],
            samples_per_frame,
            spacing,
            layout,
            finished: false,
            grid,
            packet_length: marks[0].length,
            constant: grid.is_some(),
            previous: None,
            failed: None,
            silent: 0,
            silent_samples: 0,
            held: None,
            #[cfg(test)]
            concealed: 0,
        })
    }

    /// Paquets perdus ou inutilisables avant `mark`, à masquer par du silence, et durée de
    /// chacun (voir l'en-tête du module) ; le dernier paquet masqué devient le précédent.
    fn missing_before(&mut self, mark: &FrameMark) -> (u64, u64) {
        let failed = self.failed.take();
        let Some(previous) = self.previous else {
            return (0, 0);
        };
        match (self.grid.filter(|_| self.constant), failed) {
            (Some(spacing), _) => {
                let distance = mark.offset.saturating_sub(previous);
                if distance <= spacing || !distance.is_multiple_of(spacing) {
                    return (0, 0);
                }
                let missing = (distance / spacing - 1).min(MAX_CONCEALED);
                self.previous = Some(mark.offset - spacing);
                (missing, self.samples_per_frame)
            }
            (None, Some(failed)) if mark.offset == failed.offset + failed.length => {
                self.previous = Some(failed.offset);
                (1, self.layout.output_samples(failed.samples))
            }
            _ => (0, 0),
        }
    }

    /// Fenêtre rendue du paquet de `decoded` échantillons commençant à `sample` : nombre
    /// d'échantillons rendus (le début retiré du paquet), ou `None` s'il n'en reste aucun.
    fn render_window(&mut self, sample: u64, decoded: usize) -> Option<usize> {
        let low = self.output_from.max(self.first).max(sample);
        let decoded_end = sample + decoded as u64;
        let high = self.end.map_or(decoded_end, |end| end.min(decoded_end));
        if high <= low {
            return None;
        }
        let start = (low - sample) as usize;
        if start > 0 {
            self.frame.shift(start);
        }
        Some((high - low) as usize)
    }

    /// Oublie le masquage en cours (déplacement, nouveau départ).
    fn forget_concealment(&mut self) {
        self.previous = None;
        self.failed = None;
        self.silent = 0;
        self.held = None;
    }

    fn remember(&mut self, offset: u64, sample: u64) {
        let last = self.index.last().map_or(0, |&(_, last)| last);
        if sample >= last + INDEX_STEP * self.samples_per_frame {
            self.index.push((offset, sample));
        }
    }

    /// Trame où reprendre le décodage pour rendre `target`, ou `None` après la fin du flux.
    fn locate(&mut self, target: u64) -> io::Result<Option<(u64, u64)>> {
        let primed = (target / self.samples_per_frame)
            .saturating_sub(PRIMING_SAMPLES.div_ceil(self.samples_per_frame));
        // Trames d'écart constant (DTS-CD, débit fixe) : position calculée, vérifiée par la
        // présence d'une trame de même durée à cet endroit et à celui de la cible.
        if let Some(spacing) = self.spacing {
            let origin = self.index[0].0;
            let target_frame = target / self.samples_per_frame;
            let duration = Some(self.samples_per_frame);
            let layout = self.layout;
            let at = |stream: &mut DtsStream, frame: u64| -> io::Result<Option<u64>> {
                Ok(stream
                    .frame_at(origin + frame * spacing)?
                    .map(|mark| layout.output_samples(mark.samples)))
            };
            if at(&mut self.stream, target_frame)? == duration
                && at(&mut self.stream, primed)? == duration
            {
                return Ok(Some((
                    origin + primed * spacing,
                    primed * self.samples_per_frame,
                )));
            }
        }
        let found = self.index.partition_point(|&(_, sample)| sample <= target);
        let (offset, sample) = self.index[found.saturating_sub(2)];
        self.stream.reposition(offset)?;
        self.stream_position = sample;
        let mut window: VecDeque<(u64, u64)> = VecDeque::new();
        loop {
            let Some(mark) = self.stream.next_frame(false)? else {
                return Ok(None);
            };
            let sample = self.stream_position;
            self.stream_position += self.layout.output_samples(mark.samples);
            self.remember(mark.offset, sample);
            window.push_back((mark.offset, sample));
            // Garder de quoi amorcer : les trames couvrant `PRIMING_SAMPLES` avant la cible.
            while window.len() > 1 && window[1].1 + PRIMING_SAMPLES <= target {
                window.pop_front();
            }
            if target < self.stream_position {
                return Ok(window.front().copied());
            }
        }
    }
}

/// Chunks du conteneur DTS-HD : identifiant de 8 octets, taille sur 64 bits gros-boutiste.
/// Renvoie la plage du chunk `STRMDATA` (les trames, sans la trame de « blackout » qui suit) et
/// la fenêtre du chunk `AUPR-HDR` : fréquence (24 bits après 3 octets), trames (32),
/// échantillons par trame (16), échantillons d'origine (40), masque des canaux (16), délai de
/// l'encodeur (16).
fn read_dts_hd_chunks(
    source: &mut Box<dyn ReadSeek>,
    end: u64,
) -> io::Result<(u64, u64, Option<Trim>)> {
    let mut position = 0u64;
    let mut stream = None;
    let mut trim = None;
    for _ in 0..MAX_CHUNKS {
        if position.saturating_add(16) > end {
            break;
        }
        let mut chunk = [0u8; 16];
        source.seek(SeekFrom::Start(position))?;
        source.read_exact(&mut chunk)?;
        let size = u64::from_be_bytes(chunk[8..16].try_into().unwrap_or_default());
        let content = position + 16;
        match &chunk[..8] {
            b"STRMDATA" => stream = Some((content, size.min(end - content))),
            b"AUPR-HDR" if size >= 21 => {
                let mut fields = [0u8; 21];
                source.read_exact(&mut fields)?;
                let number = |range: std::ops::Range<usize>| {
                    fields[range]
                        .iter()
                        .fold(0u64, |value, &byte| (value << 8) | u64::from(byte))
                };
                trim = Some(Trim {
                    sample_rate: number(3..6) as u32,
                    length: number(12..17),
                    padding: number(19..21),
                });
            }
            _ => {}
        }
        position = content.saturating_add(size);
    }
    let (start, length) = stream.ok_or_else(|| unsupported("Chunk STRMDATA DTS-HD absent"))?;
    Ok((start, length, trim))
}

impl AudioDecoder for DtsDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn total_frames(&self) -> Option<u64> {
        self.total
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        loop {
            if self.finished {
                return Ok(None);
            }
            if self.end.is_some_and(|end| self.stream_position >= end) {
                self.finished = true;
                return Ok(None);
            }
            if self.silent > 0 {
                self.silent -= 1;
                let sample = self.stream_position;
                self.stream_position += self.silent_samples;
                let decoded = self.frame.conceal(self.silent_samples as usize);
                #[cfg(test)]
                {
                    self.concealed += 1;
                }
                let Some(frames) = self.render_window(sample, decoded) else {
                    continue;
                };
                return Ok(Some(AudioBlock {
                    spec: self.spec,
                    frames,
                    planes: self.frame.planes(),
                }));
            }
            let mark = match self.held.take() {
                Some(mark) => mark,
                None => match self.stream.next_frame(true)? {
                    Some(mark) => mark,
                    None => {
                        self.finished = true;
                        return Ok(None);
                    }
                },
            };
            let (missing, samples) = self.missing_before(&mark);
            if missing > 0 {
                // Silence d'abord, puis ce paquet, décodé sans l'historique d'avant la perte.
                self.silent = missing;
                self.silent_samples = samples;
                self.held = Some(mark);
                self.frame.reset();
                continue;
            }
            let sample = self.stream_position;
            // Paquet illisible : la synchronisation reprend juste après son mot de
            // synchronisation (trame tronquée par un montage, dont la taille annoncée couvre le
            // début de la suivante) ; le paquet suivant décide de son masquage.
            let Ok(decoded) = self.frame.decode(self.stream.frame_data()) else {
                if self.previous.is_some() {
                    self.failed = Some(mark);
                }
                self.stream.resync_after(mark.offset)?;
                continue;
            };
            self.previous = Some(mark.offset);
            self.constant &= mark.length == self.packet_length;
            self.stream_position += self.layout.output_samples(mark.samples);
            self.remember(mark.offset, sample);
            let Some(frames) = self.render_window(sample, decoded) else {
                continue;
            };
            return Ok(Some(AudioBlock {
                spec: self.spec,
                frames,
                planes: self.frame.planes(),
            }));
        }
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let mut target = self.first.saturating_add(frame);
        if let Some(end) = self.end {
            target = target.min(end);
        }
        self.forget_concealment();
        let located = self.locate(target)?;
        // Reprise au premier paquet : état d'un décodage linéaire, bruit X96 et LBR compris ;
        // plus loin, le bruit de remplissage X96 ou LBR (générateur pseudo-aléatoire continu)
        // diffère, comme après un déplacement dans le décodeur de référence.
        if located.is_some_and(|(offset, _)| offset == self.index[0].0) {
            self.frame.restart();
        } else {
            self.frame.reset();
        }
        match located {
            Some((offset, sample)) => {
                self.stream.reposition(offset)?;
                self.stream_position = sample;
                self.output_from = target;
                self.finished = false;
                Ok(target - self.first)
            }
            None => {
                // Au-delà de la fin du flux : plus rien à rendre.
                self.finished = true;
                self.output_from = self.stream_position;
                Ok(self.stream_position.max(self.first) - self.first)
            }
        }
    }
}

#[cfg(test)]
#[path = "dts_decoder_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "dts_decoder_lbr_tests.rs"]
mod lbr_tests;

#[cfg(test)]
#[path = "dts_crc_measure_tests.rs"]
mod crc_measure;

#[cfg(test)]
#[path = "dts_corruption_tests.rs"]
mod corruption_tests;
