//! Lecture d'un fichier MPEG Audio brut : trames successives, suppression du délai et du
//! remplissage de l'encodeur (gapless) et déplacement exact à l'échantillon.
//!
//! Ligne de temps du flux : l'échantillon 0 est le premier de la première trame audio (la trame
//! Xing/Info n'en fait pas partie) ; chaque trame lue occupe sa durée, même si son décodage
//! échoue. En mode gapless, seule la fenêtre [délai, délai + durée annoncée[ est rendue, comme
//! le fait Symphonia : délai = délai LAME + 529, durée = trames Xing × échantillons par trame
//! − délai − remplissage (ou trames VBRI × échantillons par trame). Sans durée annoncée, la
//! fin n'est jamais coupée (Symphonia coupe alors d'après une durée estimée par le débit, ce
//! qui peut retirer la dernière trame).
//!
//! Déplacement : les trames sont comptées depuis un index clairsemé de positions déjà vues
//! (aucun horodatage dans le flux), puis le décodage reprend quelques trames avant la cible
//! pour reconstituer le réservoir de bits, le recouvrement de l'IMDCT et le banc polyphase :
//! les échantillons rendus sont alors identiques à ceux d'un décodage linéaire.
//!
//! Déplacement rapide (`seek_near`, lecture) : loin au-delà des positions connues, saut à
//! la position estimée (table Xing, ou proportion des octets) plutôt que tout lire. Les
//! positions sont alors estimées jusqu'au prochain déplacement exact : ni index, ni coupe
//! du remplissage final (mieux vaut quelques millisecondes de silence qu'une fin coupée).

use super::mpeg_audio_frame_decoder::MpegFrameDecoder;
use super::mpeg_audio_header::FrameHeader;
use crate::decoder::{AudioBlock, AudioDecoder, AudioSpec, DecoderOptions, ReadSeek};
use crate::source::format::mpeg_audio::{MpegAudioReader, MpegFrame, PROBE_CHUNK};
use std::collections::VecDeque;
use std::io;

/// Écart minimal, en trames, entre deux entrées de l'index de déplacement.
const INDEX_STEP: u64 = 16;
/// Trames conservées pendant la recherche d'une cible (réservoir de 511 octets au plus).
const SCAN_WINDOW: usize = 64;
/// Écart (en trames) au-delà des positions connues à partir duquel `seek_near` saute.
const JUMP_FRAMES: u64 = 2_000;
/// Trames décodées sans être rendues après un saut : réservoir, recouvrement, polyphase.
const JUMP_PRIMING: u64 = 2;

/// Trame repérée pendant une recherche : position, premier échantillon et réservoir.
#[derive(Debug, Clone, Copy)]
struct FrameMark {
    offset: u64,
    sample: u64,
    duration: u64,
    /// Octets de données principales apportés au réservoir.
    payload: usize,
    /// Octets repris des trames précédentes.
    main_data_begin: usize,
}

pub struct MpegAudioDecoder {
    reader: MpegAudioReader,
    frame: MpegFrameDecoder,
    /// Fenêtre rendue sur la ligne de temps du flux : [first, end[.
    first: u64,
    end: Option<u64>,
    total: Option<u64>,
    /// Durée mesurée, ou déduite de la taille des données et du débit de la première trame,
    /// sans en-tête Xing ni VBRI juste.
    estimated: Option<u64>,
    /// Premier échantillon du flux de la prochaine trame lue.
    stream_position: u64,
    /// Aucun échantillon antérieur n'est rendu (amorçage après un déplacement).
    output_from: u64,
    /// Index de déplacement : (position dans le fichier, premier échantillon), croissant.
    index: Vec<(u64, u64)>,
    /// Durée du flux entier (trames d'information exclues), pour les sauts estimés.
    stream_samples: Option<u64>,
    /// Positions estimées depuis le dernier saut.
    approximate: bool,
    samples_per_frame: u64,
    finished: bool,
}

impl MpegAudioDecoder {
    #[cfg(test)]
    pub fn open(path: impl AsRef<std::path::Path>, options: DecoderOptions) -> io::Result<Self> {
        Self::from_source(Box::new(std::fs::File::open(path)?), options)
    }

    pub fn from_source(source: Box<dyn ReadSeek>, options: DecoderOptions) -> io::Result<Self> {
        Self::open_reader(MpegAudioReader::open(source)?, options)
    }

    /// Flux (radio, fichier en téléchargement), pris au besoin en cours de route.
    pub(crate) fn from_stream(source: Box<dyn ReadSeek>, options: DecoderOptions) -> io::Result<Self> {
        Self::open_reader(MpegAudioReader::open_with(source, true)?, options)
    }

    fn open_reader(mut reader: MpegAudioReader, options: DecoderOptions) -> io::Result<Self> {
        let audio_offset = reader.audio_offset();
        // Le format du flux est celui de la première trame audio, le layer celui de la
        // première trame lue (comme le lecteur de référence).
        let first_audio = reader.next_frame()?.map(|frame| frame.header);
        reader.reposition(audio_offset)?;
        let first_header = *reader.first_header();
        let mut header = first_audio.unwrap_or(first_header);
        header.layer = first_header.layer;

        let samples_per_frame = first_header.samples() as u64;
        let info = reader.info().clone();
        let announced = info
            .xing_frames
            .map(|frames| u64::from(frames) * samples_per_frame);
        let (first, end) = if options.gapless {
            let delay = u64::from(info.delay);
            match (announced, info.vbri_frames) {
                (Some(total), _) => {
                    let length = total.saturating_sub(delay + u64::from(info.padding));
                    (delay, Some(delay + length))
                }
                (None, Some(frames)) => (delay, Some(u64::from(frames) * samples_per_frame)),
                (None, None) => (delay, None),
            }
        } else {
            (0, None)
        };
        let total = match end {
            Some(end) => Some(end.saturating_sub(first)),
            None => announced.or(info
                .vbri_frames
                .map(|frames| u64::from(frames) * samples_per_frame)),
        };
        let audio_bytes = reader.data_end().saturating_sub(audio_offset);
        let measured = reader.measure().map(|measure| measure.samples());
        let by_bitrate = (header.bitrate > 0 && !reader.is_unbounded()).then(|| (u128::from(audio_bytes) * 8 * u128::from(header.sample_rate) / u128::from(header.bitrate)) as u64);
        let estimated = total.or(measured.map(|samples| samples.saturating_sub(first))).or(by_bitrate);
        let stream_samples = announced.or(info.vbri_frames.map(|frames| u64::from(frames) * samples_per_frame)).or(measured).or(by_bitrate);
        Ok(Self {
            frame: MpegFrameDecoder::new(&header),
            reader,
            first,
            end,
            total,
            estimated,
            stream_position: 0,
            output_from: 0,
            index: vec![(audio_offset, 0)],
            stream_samples,
            approximate: false,
            samples_per_frame,
            finished: false,
        })
    }

    /// Ajoute une entrée à l'index si la trame dépasse la dernière connue d'au moins un pas.
    fn remember(&mut self, offset: u64, sample: u64) {
        if self.approximate {
            return;
        }
        let last = self.index.last().map_or(0, |&(_, last)| last);
        if sample >= last + INDEX_STEP * self.samples_per_frame {
            self.index.push((offset, sample));
        }
    }

    fn next_frame(&mut self) -> io::Result<Option<(MpegFrame, u64)>> {
        let Some(frame) = self.reader.next_frame()? else {
            return Ok(None);
        };
        let sample = self.stream_position;
        self.stream_position += frame.header.samples() as u64;
        self.remember(frame.offset, sample);
        Ok(Some((frame, sample)))
    }

    /// Position estimée dans le fichier de l'échantillon `target` du flux.
    fn offset_of(&self, target: u64) -> Option<u64> {
        let (base, bytes) = self.audio_bytes()?;
        if let Some(measure) = self.reader.measure() {
            return Some(base + (measure.place(target) * bytes as f64) as u64);
        }
        let percent = (target as f64 / self.stream_samples? as f64 * 100.0).clamp(0.0, 100.0);
        let fraction = match self.toc() {
            Some(toc) => toc_fraction(toc, percent),
            None => percent / 100.0,
        };
        Some(base + (fraction * bytes as f64) as u64)
    }

    /// Échantillon estimé du flux à la position `offset` du fichier.
    fn sample_at(&self, offset: u64) -> Option<u64> {
        let (base, bytes) = self.audio_bytes()?;
        let fraction = (offset.saturating_sub(base) as f64 / bytes as f64).clamp(0.0, 1.0);
        if let Some(measure) = self.reader.measure() {
            return Some(measure.sample(fraction));
        }
        let percent = match self.toc() {
            Some(toc) => toc_percent(toc, fraction),
            None => fraction * 100.0,
        };
        Some((percent / 100.0 * self.stream_samples? as f64) as u64)
    }

    /// Table des positions. Au 1/256 du fichier près (14 s pour une heure) : inutile à débit constant.
    fn toc(&self) -> Option<&[u8; 100]> {
        let info = self.reader.info();
        info.xing_toc.as_ref().filter(|_| !info.constant_bitrate)
    }

    /// Début et taille des données audio (flux de longueur connue).
    fn audio_bytes(&self) -> Option<(u64, u64)> {
        let base = self.reader.audio_offset();
        let bytes = self.reader.data_end().checked_sub(base).filter(|&bytes| bytes > 0 && !self.reader.is_unbounded())?;
        Some((base, bytes))
    }

    /// Repère la trame contenant `target` (échantillon du flux) et celle où reprendre le
    /// décodage. Renvoie `None` si le flux se termine avant.
    fn locate(&mut self, target: u64) -> io::Result<Option<FrameMark>> {
        // Partir d'une entrée de l'index au moins deux pas avant la cible.
        let found = self.index.partition_point(|&(_, sample)| sample <= target);
        let (offset, sample) = self.index[found.saturating_sub(3)];
        self.reader.reposition(offset)?;
        self.stream_position = sample;
        let mut window: VecDeque<FrameMark> = VecDeque::with_capacity(SCAN_WINDOW);
        loop {
            let Some((frame, sample)) = self.next_frame()? else {
                return Ok(None);
            };
            let header = frame.header;
            let data = self.reader.frame_data(&frame);
            let mark = frame_mark(&header, data, frame.offset, sample);
            if window.len() == SCAN_WINDOW {
                window.pop_front();
            }
            window.push_back(mark);
            if target < sample + mark.duration {
                break;
            }
        }
        // Les deux trames précédant la cible amorcent le recouvrement et le banc polyphase ;
        // chacune des trois doit trouver ses données principales dans le réservoir.
        let last = window.len() - 1;
        let mut start = last.saturating_sub(2);
        for index in last.saturating_sub(2)..=last {
            let mut needed = window[index].main_data_begin;
            let mut cursor = index;
            while needed > 0 && cursor > 0 {
                cursor -= 1;
                needed = needed.saturating_sub(window[cursor].payload);
            }
            start = start.min(cursor);
        }
        Ok(Some(window[start]))
    }
}

/// Proportion des octets à `percent` % de la durée, d'après la table Xing.
fn toc_fraction(toc: &[u8; 100], percent: f64) -> f64 {
    let index = (percent.floor() as usize).min(99);
    let low = f64::from(toc[index]);
    let high = if index < 99 { f64::from(toc[index + 1]) } else { 256.0 };
    (low + (high - low) * (percent - index as f64)).clamp(0.0, 256.0) / 256.0
}

/// Pourcentage de la durée à la proportion `fraction` des octets (inverse de `toc_fraction`).
fn toc_percent(toc: &[u8; 100], fraction: f64) -> f64 {
    let byte = fraction * 256.0;
    // Début du palier quand plusieurs entrées valent `byte` (début de fichier silencieux…).
    let above = toc.partition_point(|&value| f64::from(value) < byte);
    let index = if toc.get(above).is_some_and(|&value| f64::from(value) == byte) { above } else { above.saturating_sub(1) };
    let low = f64::from(toc[index]);
    let high = if index < 99 { f64::from(toc[index + 1]) } else { 256.0 };
    let within = if high > low { ((byte - low) / (high - low)).clamp(0.0, 1.0) } else { 0.0 };
    (index as f64 + within).min(100.0)
}

/// Position, durée et besoins en réservoir d'une trame.
fn frame_mark(header: &FrameHeader, data: &[u8], offset: u64, sample: u64) -> FrameMark {
    let (payload, main_data_begin) = if header.layer == 3 {
        let side = header.header_len() + header.side_info_len();
        let payload = header.frame_len.saturating_sub(side);
        let position = header.header_len();
        let begin = match (data.get(position), data.get(position + 1)) {
            (Some(&high), Some(&low)) if header.is_mpeg1() => {
                (usize::from(high) << 1) | usize::from(low >> 7)
            }
            (Some(&high), _) if !header.is_mpeg1() => usize::from(high),
            _ => 0,
        };
        (payload, begin)
    } else {
        (0, 0)
    };
    FrameMark {
        offset,
        sample,
        duration: header.samples() as u64,
        payload,
        main_data_begin,
    }
}

impl AudioDecoder for MpegAudioDecoder {
    fn spec(&self) -> AudioSpec {
        self.frame.spec()
    }

    fn total_frames(&self) -> Option<u64> {
        self.total
    }

    fn estimated_total_frames(&self) -> Option<u64> {
        self.estimated
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        // Positions estimées : la fin annoncée ne peut pas être placée.
        let end = if self.approximate { None } else { self.end };
        loop {
            if self.finished {
                return Ok(None);
            }
            let Some((frame, sample)) = self.next_frame()? else {
                self.finished = true;
                return Ok(None);
            };
            let duration = frame.header.samples() as u64;
            let low = self.first.max(self.output_from).max(sample);
            let high = end.map_or(sample + duration, |end| end.min(sample + duration));
            if let Some(end) = end
                && sample >= end
            {
                self.finished = true;
                return Ok(None);
            }
            let header = frame.header;
            // Changement du nombre de canaux : retenu seulement s'il dure (la trame suivante a le
            // même mode, cas des radios) ; une trame isolée est un parasite, abandonnée comme le
            // fait le lecteur de référence, sans toucher au réservoir de bits.
            if header.channels() != usize::from(self.frame.spec().channels)
                && !self
                    .reader
                    .buffered_header()
                    .is_some_and(|next| next.channels() == header.channels())
            {
                continue;
            }
            let data = self.reader.frame_data(&frame);
            // Une trame illisible est abandonnée, comme une erreur de décodage du lecteur de
            // référence : le flux continue à la trame suivante.
            if self.frame.decode_frame(data, &header).is_err() || high <= low {
                continue;
            }
            let start = (low - sample) as usize;
            let count = (high - low) as usize;
            return Ok(Some(self.frame.block(start, count)));
        }
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let mut target = self.first.saturating_add(frame);
        if let Some(end) = self.end {
            target = target.min(end);
        }
        self.approximate = false;
        self.reader.set_chunk(PROBE_CHUNK);
        let located = self.locate(target);
        self.reader.restore_chunk();
        self.frame.reset();
        match located? {
            Some(mark) => {
                self.reader.reposition(mark.offset)?;
                self.stream_position = mark.sample;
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

    fn seek_near(&mut self, frame: u64) -> io::Result<u64> {
        let mut target = self.first.saturating_add(frame);
        if let Some(end) = self.end {
            target = target.min(end);
        }
        // Près de ce qui est connu (ou en arrière) : le déplacement exact coûte peu.
        let known = self.index.last().map_or(0, |&(_, sample)| sample);
        let far = target > known + JUMP_FRAMES * self.samples_per_frame;
        let Some(offset) = far.then(|| self.offset_of(target)).flatten() else {
            return self.seek(frame);
        };
        self.reader.set_chunk(PROBE_CHUNK);
        let found = self.reader.resync(offset);
        self.reader.restore_chunk();
        let Some(sample) = found?.and_then(|found| self.sample_at(found)) else {
            return self.seek(frame);
        };
        self.frame.reset();
        self.approximate = true;
        self.stream_position = sample;
        self.output_from = sample + JUMP_PRIMING * self.samples_per_frame;
        self.finished = false;
        Ok(self.output_from.saturating_sub(self.first))
    }
}

#[cfg(test)]
#[path = "mpeg_audio_decoder_tests.rs"]
mod tests;
