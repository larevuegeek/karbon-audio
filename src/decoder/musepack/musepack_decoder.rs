//! Lecture d'un fichier Musepack (.mpc) SV7 ou SV8, d'après libmpcdec (BSD, voir
//! `musepack_tables.rs`). Le banc de synthèse retarde le signal de 481 échantillons : en mode
//! sans blanc (par défaut), ce retard et le silence initial de l'encodeur sont retirés et la
//! fin est coupée à la durée annoncée, en vidant le banc si besoin ; sinon toutes les trames
//! sont rendues telles quelles. Trame illisible : muette, l'erreur est signalée à l'appel
//! suivant. Déplacement exact ; en SV7, 32 trames sont décodées avant la cible pour que les
//! facteurs d'échelle (codés par écarts) convergent, comme libmpcdec.

use super::musepack_frame::FrameState;
use super::musepack_synthesis::Synthesis;
use crate::decoder::bit_reader::BitReader;
use crate::decoder::{AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, DecoderOptions, ReadSeek, SampleFormat, invalid_data};
use crate::source::format::musepack::{
    FRAME_LENGTH, MusepackHeader, MusepackVersion, SYNTH_DELAY, parse_packet_header, read_musepack_header, swap_words,
};
use std::io::{self, Seek, SeekFrom};

const FRAME: usize = FRAME_LENGTH as usize;
/// Trames décodées avant une cible SV7.
const SV7_WARM_UP: u64 = 32;
/// Fenêtre lue d'un coup dans un flux SV7.
const WINDOW_BYTES: usize = 1 << 20;

fn read_full(source: &mut dyn ReadSeek, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match source.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// Flux SV7 : mots de 32 bits remis dans l'ordre, trames de taille quelconque en bits.
struct Sv7Stream {
    words_offset: u64,
    frames: u64,
    /// Position (en bits depuis le début des mots) de chaque trame connue.
    positions: Vec<u64>,
    window_start: u64,
    window: Vec<u8>,
}

impl Sv7Stream {
    /// Charge les octets `[byte, byte + len)` du flux de mots (au moins), alignés sur un mot.
    fn ensure(&mut self, source: &mut dyn ReadSeek, byte: u64, len: usize) -> io::Result<()> {
        let end = byte + len as u64;
        if byte >= self.window_start && end <= self.window_start + self.window.len() as u64 {
            return Ok(());
        }
        let start = byte / 4 * 4;
        let size = (len + 8).max(WINDOW_BYTES).div_ceil(4) * 4;
        self.window.resize(size, 0);
        source.seek(SeekFrom::Start(self.words_offset + start))?;
        let filled = read_full(source, &mut self.window)?;
        // Au-delà de la fin du fichier : des zéros, que le contrôle de taille écartera.
        self.window[filled..].fill(0);
        swap_words(&mut self.window);
        self.window_start = start;
        Ok(())
    }

    /// Taille en bits de la trame qui commence au bit `position` (champ de 20 bits).
    fn frame_size(&mut self, source: &mut dyn ReadSeek, position: u64) -> io::Result<u64> {
        self.ensure(source, position / 8, 8)?;
        let mut reader = BitReader::new(&self.window[(position / 8 - self.window_start) as usize..]);
        reader.skip_bits((position % 8) as usize)?;
        Ok(u64::from(reader.read_bits(20)?))
    }

    /// Position de la trame `index`, en indexant les précédentes au besoin.
    fn position(&mut self, source: &mut dyn ReadSeek, index: u64) -> io::Result<Option<u64>> {
        while self.positions.len() as u64 <= index {
            if self.positions.len() as u64 >= self.frames {
                return Ok(None);
            }
            let last = *self.positions.last().unwrap();
            let size = self.frame_size(source, last)?;
            self.positions.push(last + 20 + size);
        }
        Ok(Some(self.positions[index as usize]))
    }
}

/// Flux SV8 : paquets audio de `2^block_power` trames, la première étant une trame clé.
struct Sv8Stream {
    block_power: u32,
    /// Position de chaque paquet audio connu.
    blocks: Vec<u64>,
    /// Position du paquet qui suit le dernier indexé (`None` : fin du flux atteinte).
    scan: Option<u64>,
    file_len: u64,
    payload: Vec<u8>,
    /// Paquet chargé et bit de la prochaine trame dans son contenu.
    loaded: Option<u64>,
    bit: usize,
}

impl Sv8Stream {
    /// Position du paquet audio `index`, en indexant les précédents au besoin.
    fn block(&mut self, source: &mut dyn ReadSeek, index: u64) -> io::Result<Option<u64>> {
        while self.blocks.len() as u64 <= index {
            let Some(mut position) = self.scan else { return Ok(None) };
            loop {
                let mut bytes = [0u8; 12];
                source.seek(SeekFrom::Start(position))?;
                let available = read_full(source, &mut bytes)?;
                let Some((key, header_len, size)) = parse_packet_header(&bytes[..available]) else {
                    self.scan = None;
                    break;
                };
                let next = position + header_len as u64 + size;
                if &key == b"SE" || next > self.file_len {
                    self.scan = None;
                    break;
                }
                if &key == b"AP" {
                    self.blocks.push(position);
                    self.scan = Some(next);
                    break;
                }
                position = next;
            }
        }
        Ok(Some(self.blocks[index as usize]))
    }

    /// Charge le contenu du paquet audio `index`.
    fn load(&mut self, source: &mut dyn ReadSeek, index: u64) -> io::Result<bool> {
        let Some(position) = self.block(source, index)? else { return Ok(false) };
        let mut bytes = [0u8; 12];
        source.seek(SeekFrom::Start(position))?;
        let available = read_full(source, &mut bytes)?;
        let (_, header_len, size) = parse_packet_header(&bytes[..available]).ok_or_else(|| invalid_data("Paquet Musepack invalide"))?;
        self.payload.resize(size as usize, 0);
        source.seek(SeekFrom::Start(position + header_len as u64))?;
        if read_full(source, &mut self.payload)? < self.payload.len() {
            return Ok(false);
        }
        self.loaded = Some(index);
        self.bit = 0;
        Ok(true)
    }
}

enum Stream {
    Sv7(Sv7Stream),
    Sv8(Sv8Stream),
}

pub struct MusepackDecoder {
    source: Box<dyn ReadSeek>,
    stream: Stream,
    frame: FrameState,
    synthesis: Synthesis,
    spec: AudioSpec,
    planes: Vec<Vec<f32>>,
    /// Prochaine trame à décoder.
    next_frame: u64,
    /// Échantillons rendus, sur la ligne de temps du banc de synthèse.
    start: u64,
    end: u64,
    position: u64,
    /// Fin des données : les trames suivantes vident le banc.
    exhausted: bool,
    pending: Option<io::Error>,
}

impl MusepackDecoder {
    pub fn from_source(mut source: Box<dyn ReadSeek>, options: DecoderOptions) -> io::Result<Self> {
        let header: MusepackHeader = read_musepack_header(&mut source)?;
        let file_len = source.seek(SeekFrom::End(0))?;
        let (stream, sv8, frames) = match header.version {
            MusepackVersion::Sv7 { words_offset, first_bit, frames } => (
                Stream::Sv7(Sv7Stream { words_offset, frames, positions: vec![first_bit], window_start: 0, window: Vec::new() }),
                false,
                frames,
            ),
            MusepackVersion::Sv8 { first_packet, block_power } => (
                Stream::Sv8(Sv8Stream {
                    block_power,
                    blocks: Vec::new(),
                    scan: Some(first_packet),
                    file_len,
                    payload: Vec::new(),
                    loaded: None,
                    bit: 0,
                }),
                true,
                (SYNTH_DELAY + header.samples).div_ceil(FRAME_LENGTH),
            ),
        };
        let (start, end) = if options.gapless {
            (SYNTH_DELAY + header.initial_silence, SYNTH_DELAY + header.samples)
        } else {
            (0, frames * FRAME_LENGTH)
        };
        let channels = usize::from(header.channels);
        Ok(Self {
            source,
            stream,
            frame: FrameState::new(sv8, header.max_band, header.mid_side),
            synthesis: Synthesis::new(),
            spec: AudioSpec { sample_rate: header.sample_rate, channels: header.channels, format: SampleFormat::Float },
            planes: vec![vec![0.0; FRAME]; channels.max(2)],
            next_frame: 0,
            start,
            end,
            position: start,
            exhausted: false,
            pending: None,
        })
    }

    /// Lit la trame `index` ; `Ok(false)` à la fin des données.
    fn read_frame(&mut self, index: u64) -> io::Result<bool> {
        match &mut self.stream {
            Stream::Sv7(stream) => {
                let Some(position) = stream.position(self.source.as_mut(), index)? else { return Ok(false) };
                let size = stream.frame_size(self.source.as_mut(), position)?;
                let begin = position + 20;
                stream.ensure(self.source.as_mut(), begin / 8, (size / 8 + 8) as usize)?;
                let mut reader = BitReader::new(&stream.window[(begin / 8 - stream.window_start) as usize..]);
                reader.skip_bits((begin % 8) as usize)?;
                let before = reader.position();
                if stream.positions.len() as u64 == index + 1 && index + 1 < stream.frames {
                    stream.positions.push(begin + size);
                }
                self.frame.read(&mut reader, false)?;
                if (reader.position() - before) as u64 != size {
                    return Err(invalid_data("Taille de trame Musepack incohérente"));
                }
                Ok(true)
            }
            Stream::Sv8(stream) => {
                let per_block = 1u64 << stream.block_power;
                let block = index >> stream.block_power;
                let key_frame = index.is_multiple_of(per_block);
                if (stream.loaded != Some(block) || key_frame) && !stream.load(self.source.as_mut(), block)? {
                    return Ok(false);
                }
                let offset = stream.bit;
                let mut reader = BitReader::new(&stream.payload[offset / 8..]);
                reader.skip_bits(offset % 8)?;
                let result = self.frame.read(&mut reader, key_frame);
                stream.bit = offset / 8 * 8 + reader.position();
                result.map(|()| true)
            }
        }
    }

    /// Décode la trame `index` dans les plans ; la synthèse n'est faite que si la trame est
    /// rendue ou précède immédiatement une trame rendue.
    fn decode_frame(&mut self, index: u64) {
        let target = self.position / FRAME_LENGTH;
        if !self.exhausted {
            match self.read_frame(index) {
                Ok(true) => self.synthesis.requantize(&self.frame),
                Ok(false) => {
                    self.exhausted = true;
                    self.synthesis.clear_bands();
                }
                Err(error) => {
                    self.synthesis.clear_bands();
                    self.pending.get_or_insert(error);
                }
            }
        } else {
            self.synthesis.clear_bands();
        }
        if index + 1 >= target {
            self.synthesis.synthesize(&mut self.planes);
        }
    }
}

impl AudioDecoder for MusepackDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn total_frames(&self) -> Option<u64> {
        Some(self.end - self.start)
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        if let Some(error) = self.pending.take() {
            return Err(error);
        }
        loop {
            if self.position >= self.end {
                return Ok(None);
            }
            let index = self.next_frame;
            self.next_frame += 1;
            self.decode_frame(index);
            let frame_start = index * FRAME_LENGTH;
            let low = self.position.max(frame_start);
            let high = self.end.min(frame_start + FRAME_LENGTH);
            if low >= high {
                if let Some(error) = self.pending.take() {
                    return Err(error);
                }
                continue;
            }
            let skip = (low - frame_start) as usize;
            if skip > 0 {
                for plane in &mut self.planes {
                    plane.copy_within(skip..FRAME, 0);
                }
            }
            self.position = high;
            let channels = usize::from(self.spec.channels);
            return Ok(Some(AudioBlock {
                spec: self.spec,
                frames: (high - low) as usize,
                planes: AudioPlanes::Float(&self.planes[..channels]),
            }));
        }
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let target = frame.min(self.end - self.start);
        let position = self.start + target;
        let target_frame = position / FRAME_LENGTH;
        let first = match &self.stream {
            Stream::Sv7(_) => {
                let first = target_frame.saturating_sub(SV7_WARM_UP);
                self.frame.reset_scale_factors(first > 0);
                first
            }
            Stream::Sv8(stream) => target_frame >> stream.block_power << stream.block_power,
        };
        if let Stream::Sv8(stream) = &mut self.stream {
            stream.loaded = None;
        }
        self.synthesis.reset();
        self.next_frame = first;
        self.position = position;
        self.exhausted = false;
        self.pending = None;
        Ok(target)
    }
}
