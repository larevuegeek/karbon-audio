//! Lecture d'un fichier Monkey's Audio natif (.ape) : trames repérées par la table des
//! positions, lues d'un bloc, puis décodées par tranches. Les tags (APEv2, ID3) sont ignorés.
//! Les octets du flux sont rangés en mots de 32 bits petit-boutistes ; une trame commence à
//! un octet quelconque de son premier mot, l'alignement étant compté depuis la trame 0.
//! Fichier tronqué : les blocs entièrement décodés sont rendus, puis le flux s'arrête.
//! CRC de trame faux : les blocs sont rendus tels que décodés (comme FFmpeg), l'erreur est
//! signalée à l'appel suivant, puis le décodage peut reprendre. L'empreinte MD5 du fichier
//! (≥ 3.98) est vérifiée en fin de lecture linéaire depuis le début.

use super::ape_frame_decoder::ApeFrameDecoder;
use super::ape_header::{ApeHeader, read_ape_header};
use crate::decoder::md5::Md5;
use crate::decoder::{
    AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, ReadSeek, SampleFormat, invalid_data,
};
use std::io::{self, Read, SeekFrom};

/// Marge lue après la fin annoncée des données : l'avance du décodeur d'intervalle.
const TAIL_MARGIN: u64 = 64;

/// Contrôle MD5 en cours : seulement pour une lecture linéaire depuis le début.
struct Md5Check {
    md5: Md5,
    /// Prochain octet du fichier à ajouter.
    next: u64,
}

pub struct ApeDecoder {
    source: Box<dyn ReadSeek>,
    header: ApeHeader,
    spec: AudioSpec,
    frame: ApeFrameDecoder,
    /// Octets de la trame courante, dans l'ordre du flux.
    data: Vec<u8>,
    /// La trame courante dépasse la fin du fichier.
    truncated: bool,
    /// Prochaine trame à lire.
    next_frame: usize,
    /// Échantillons à retirer avant le prochain bloc rendu (après un déplacement).
    skip: u64,
    md5: Option<Md5Check>,
    finished: bool,
    /// CRC faux sur la trame dont les derniers blocs viennent d'être rendus : signalé à
    /// l'appel suivant, le décodage pouvant ensuite reprendre à la trame suivante.
    pending: Option<io::Error>,
    /// Au moins un bloc rendu depuis l'ouverture ou le dernier déplacement.
    produced: bool,
}

impl ApeDecoder {
    pub fn from_source(mut source: Box<dyn ReadSeek>) -> io::Result<Self> {
        let header = read_ape_header(&mut source)?;
        let spec = AudioSpec {
            sample_rate: header.sample_rate,
            channels: header.channels,
            format: SampleFormat::Int { bits: header.bits as u8 },
        };
        let mut decoder = Self {
            frame: ApeFrameDecoder::new(&header),
            source,
            header,
            spec,
            data: Vec::new(),
            truncated: false,
            next_frame: 0,
            skip: 0,
            md5: None,
            finished: false,
            pending: None,
            produced: false,
        };
        decoder.start_md5()?;
        Ok(decoder)
    }

    /// Ajoute l'en-tête WAV conservé (avant la première trame) à l'empreinte.
    fn start_md5(&mut self) -> io::Result<()> {
        self.md5 = None;
        let Some(region) = &self.header.md5 else {
            return Ok(());
        };
        let first = self.header.frame_offsets[0];
        if region.start > first || first > self.header.file_len {
            return Ok(());
        }
        let mut prefix = vec![0; (first - region.start) as usize];
        self.source.seek(SeekFrom::Start(region.start))?;
        self.source.read_exact(&mut prefix)?;
        let mut md5 = Md5::new();
        md5.update(&prefix);
        self.md5 = Some(Md5Check { md5, next: first });
        Ok(())
    }

    /// Ajoute à l'empreinte les octets `bytes`, lus à partir de `offset`.
    fn hash(&mut self, offset: u64, bytes: &[u8]) {
        let Some(region) = &self.header.md5 else { return };
        let end = region.end;
        let Some(check) = &mut self.md5 else { return };
        if offset > check.next {
            // Lecture non contiguë : contrôle abandonné.
            self.md5 = None;
            return;
        }
        let from = (check.next - offset) as usize;
        let to = (end.saturating_sub(offset) as usize).min(bytes.len());
        if from < to {
            check.md5.update(&bytes[from..to]);
            check.next = offset + to as u64;
        }
    }

    /// Fin du flux : complète l'empreinte (données de fin, en-tête, table) et la compare.
    fn finish_md5(&mut self) -> io::Result<()> {
        let (Some(mut check), Some(region)) = (self.md5.take(), self.header.md5.as_ref()) else {
            return Ok(());
        };
        if check.next < region.end {
            if region.end > self.header.file_len {
                return Ok(());
            }
            let mut rest = vec![0; (region.end - check.next) as usize];
            self.source.seek(SeekFrom::Start(check.next))?;
            self.source.read_exact(&mut rest)?;
            check.md5.update(&rest);
        }
        check.md5.update(&region.header);
        check.md5.update(&region.seek_table);
        if check.md5.finish() != region.digest {
            return Err(invalid_data("Empreinte MD5 du fichier APE incorrecte"));
        }
        Ok(())
    }

    /// Lit la trame `index` ; `Ok(false)` si elle commence au-delà de la fin du fichier.
    fn load_frame(&mut self, index: usize) -> io::Result<bool> {
        let offsets = &self.header.frame_offsets;
        let base = offsets[0];
        let start = offsets[index];
        if start < base {
            return Err(invalid_data("Position de trame APE incohérente"));
        }
        let skip = (start - base) % 4;
        let aligned = start - skip;
        let last = index + 1 == self.header.total_frames as usize;
        let end = if !last {
            let next = offsets[index + 1];
            if next < start {
                return Err(invalid_data("Position de trame APE incohérente"));
            }
            let mut size = (next - aligned).div_ceil(4) * 4;
            if self.header.frame_bits.get(index + 1).is_some_and(|&bits| bits != 0) {
                size += 4;
            }
            aligned + size
        } else {
            let end = self.header.data_end.max(start).saturating_add(TAIL_MARGIN);
            aligned + (end.min(self.header.file_len).max(aligned) - aligned) / 4 * 4
        };
        if aligned >= self.header.file_len {
            return Ok(false);
        }
        // Dernière trame : coupée si les données annoncées dépassent la fin du fichier.
        self.truncated = end > self.header.file_len || (last && self.header.data_end > self.header.file_len);
        let available = (end.min(self.header.file_len) - aligned) as usize;
        self.data.clear();
        self.data.resize(available, 0);
        self.source.seek(SeekFrom::Start(aligned))?;
        let mut filled = 0;
        while filled < available {
            match self.source.read(&mut self.data[filled..]) {
                Ok(0) => break,
                Ok(count) => filled += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        if filled < available {
            self.truncated = true;
        }
        // Seuls les mots complets sont utilisables.
        self.data.truncate(filled / 4 * 4);
        let data = std::mem::take(&mut self.data);
        self.hash(aligned, &data);
        self.data = data;
        for word in self.data.as_chunks_mut::<4>().0 {
            word.reverse();
        }
        let extra_bits = self.header.frame_bits.get(index).map_or(0, |&bits| usize::from(bits));
        let blocks = self.header.frame_blocks(index) as usize;
        self.frame.begin(&self.data, skip as usize * 8 + extra_bits, blocks, self.truncated)?;
        Ok(true)
    }

    fn end_of_stream(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        if self.finished {
            return Ok(None);
        }
        self.finished = true;
        self.finish_md5()?;
        Ok(None)
    }

    /// Fin des données avant la fin annoncée : le flux s'arrête, sauf si rien n'a été rendu.
    fn stop_truncated(&mut self) -> io::Result<()> {
        self.md5 = None;
        self.next_frame = self.header.total_frames as usize;
        if self.produced {
            Ok(())
        } else {
            Err(invalid_data("Données audio APE absentes ou tronquées"))
        }
    }

    /// Erreur de trame : la trame est abandonnée, ou le flux s'arrête si elle est tronquée.
    fn frame_error(&mut self, error: io::Error) -> io::Result<()> {
        self.frame.abandon();
        self.md5 = None;
        if error.kind() != io::ErrorKind::UnexpectedEof {
            return Err(error);
        }
        if self.truncated {
            return self.stop_truncated();
        }
        // Données épuisées dans une trame complète : elles sont incohérentes.
        Err(invalid_data("Données de trame APE incohérentes"))
    }
}

impl AudioDecoder for ApeDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn total_frames(&self) -> Option<u64> {
        Some(self.header.total_samples())
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        if let Some(error) = self.pending.take() {
            return Err(error);
        }
        loop {
            if !self.frame.in_frame() {
                if self.next_frame >= self.header.total_frames as usize {
                    return self.end_of_stream();
                }
                let index = self.next_frame;
                self.next_frame += 1;
                match self.load_frame(index) {
                    Ok(true) => {}
                    Ok(false) => {
                        self.stop_truncated()?;
                        continue;
                    }
                    Err(error) => {
                        self.frame_error(error)?;
                        continue;
                    }
                }
            }
            let count = match self.frame.decode(&self.data, self.truncated) {
                Ok(count) => count,
                Err(error) => {
                    self.frame_error(error)?;
                    continue;
                }
            };
            if self.frame.take_corrupt() {
                self.pending = Some(invalid_data("CRC de trame APE incorrect"));
            }
            if self.skip >= count as u64 {
                self.skip -= count as u64;
                continue;
            }
            let skip = self.skip as usize;
            self.skip = 0;
            if skip > 0 {
                for plane in self.frame.planes_mut() {
                    plane.copy_within(skip..count, 0);
                }
            }
            let frames = count - skip;
            self.produced = true;
            return Ok(Some(AudioBlock {
                spec: self.spec,
                frames,
                planes: AudioPlanes::Int(self.frame.planes()),
            }));
        }
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let target = frame.min(self.header.total_samples());
        let blocks_per_frame = u64::from(self.header.blocks_per_frame);
        self.frame.abandon();
        self.finished = false;
        self.pending = None;
        self.produced = false;
        self.next_frame = (target / blocks_per_frame) as usize;
        self.skip = target % blocks_per_frame;
        if target == 0 {
            self.start_md5()?;
        } else {
            self.md5 = None;
        }
        Ok(target)
    }
}
