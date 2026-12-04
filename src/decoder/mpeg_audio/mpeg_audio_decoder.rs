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
    /// Durée déduite de la taille des données et du débit de la première trame, sans en-tête
    /// Xing ni VBRI.
    estimated: Option<u64>,
    /// Premier échantillon du flux de la prochaine trame lue.
    stream_position: u64,
    /// Aucun échantillon antérieur n'est rendu (amorçage après un déplacement).
    output_from: u64,
    /// Index de déplacement : (position dans le fichier, premier échantillon), croissant.
    index: Vec<(u64, u64)>,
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
        let estimated = total.or_else(|| {
            (header.bitrate > 0 && !reader.is_unbounded()).then(|| (u128::from(audio_bytes) * 8 * u128::from(header.sample_rate) / u128::from(header.bitrate)) as u64)
        });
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
            samples_per_frame,
            finished: false,
        })
    }

    /// Ajoute une entrée à l'index si la trame dépasse la dernière connue d'au moins un pas.
    fn remember(&mut self, offset: u64, sample: u64) {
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
            let high = self
                .end
                .map_or(sample + duration, |end| end.min(sample + duration));
            if let Some(end) = self.end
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
}

#[cfg(test)]
#[path = "mpeg_audio_decoder_tests.rs"]
mod tests;
