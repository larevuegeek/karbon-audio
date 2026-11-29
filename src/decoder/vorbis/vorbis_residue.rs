//! Résidus Vorbis (section 8) : types 0, 1 et 2, décodés par passes et par partitions.
//! Une fin de paquet arrête le décodage en gardant les valeurs déjà lues.

use super::vorbis_bit_reader::VorbisBitReader;
use super::vorbis_codebook::VorbisCodebook;
use crate::decoder::invalid_data;
use std::io;

pub(crate) struct VorbisResidue {
    kind: u16,
    begin: usize,
    end: usize,
    partition_size: usize,
    classifications: usize,
    classbook: usize,
    /// Livre de chaque classe pour chacune des huit passes.
    books: Vec<[Option<u8>; 8]>,
    passes: usize,
}

/// Tampons de travail partagés par les résidus, réutilisés d'un paquet à l'autre.
#[derive(Default)]
pub(crate) struct ResidueScratch {
    classes: Vec<u8>,
    interleaved: Vec<f32>,
}

/// Fin de paquet : arrêt du décodage, valeurs lues conservées.
macro_rules! or_stop {
    ($expression:expr) => {
        match $expression {
            Ok(value) => value,
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(error) => return Err(error),
        }
    };
}

impl VorbisResidue {
    pub(crate) fn read(
        reader: &mut VorbisBitReader<'_>,
        codebooks: &[VorbisCodebook],
    ) -> io::Result<Self> {
        let kind = reader.read(16)? as u16;
        if kind > 2 {
            return Err(invalid_data("Type de résidu Vorbis invalide"));
        }
        let begin = reader.read(24)? as usize;
        let end = reader.read(24)? as usize;
        let partition_size = reader.read(24)? as usize + 1;
        let classifications = reader.read(6)? as usize + 1;
        let classbook = reader.read(8)? as usize;
        if classbook >= codebooks.len() {
            return Err(invalid_data("Livre de classes de résidu Vorbis invalide"));
        }
        if end < begin {
            return Err(invalid_data("Bornes de résidu Vorbis incohérentes"));
        }
        let mut cascades = Vec::with_capacity(classifications);
        for _ in 0..classifications {
            let low = reader.read(3)?;
            let high = if reader.read_bool()? { reader.read(5)? } else { 0 };
            cascades.push((high << 3) | low);
        }
        let mut books = Vec::with_capacity(classifications);
        let mut passes = 0;
        for cascade in cascades {
            let mut class_books = [None; 8];
            for (pass, book) in class_books.iter_mut().enumerate() {
                if cascade & (1 << pass) != 0 {
                    let value = reader.read(8)? as usize;
                    if value >= codebooks.len() {
                        return Err(invalid_data("Livre de résidu Vorbis invalide"));
                    }
                    *book = Some(value as u8);
                    passes = passes.max(pass + 1);
                }
            }
            books.push(class_books);
        }
        Ok(Self {
            kind,
            begin,
            end,
            partition_size,
            classifications,
            classbook,
            books,
            passes,
        })
    }

    /// Taille des tampons de travail pour `channels` canaux et des demi-blocs de `half` valeurs.
    pub(crate) fn reserve(&self, scratch: &mut ResidueScratch, channels: usize, half: usize) {
        let (length, vectors) = if self.kind == 2 {
            (half * channels, 1)
        } else {
            (half, channels)
        };
        let partitions = (self.end.min(length) - self.begin.min(length)) / self.partition_size;
        let classes = partitions * vectors;
        if scratch.classes.len() < classes {
            scratch.classes.resize(classes, 0);
        }
        if self.kind == 2 && scratch.interleaved.len() < length {
            scratch.interleaved.resize(length, 0.0);
        }
    }

    /// Décode les résidus des canaux `channels` sur `half` valeurs chacun.
    pub(crate) fn decode(
        &self,
        reader: &mut VorbisBitReader<'_>,
        codebooks: &[VorbisCodebook],
        channels: &[usize],
        silent: &[bool],
        residues: &mut [Vec<f32>],
        half: usize,
        scratch: &mut ResidueScratch,
    ) -> io::Result<()> {
        self.reserve(scratch, channels.len(), half);
        let decoded = channels.iter().any(|&channel| !silent[channel]);
        if self.kind == 2 && channels.len() == 2 {
            // Cas courant du stéréo couplé : entrelacement résolu à l'écriture.
            let (first, second) = (channels[0], channels[1]);
            let (low, high) = residues.split_at_mut(second);
            let mut target = Stereo {
                left: &mut low[first][..half],
                right: &mut high[0][..half],
            };
            target.left.fill(0.0);
            target.right.fill(0.0);
            if decoded {
                self.decode_vectors(reader, codebooks, &mut target, 2 * half, &mut scratch.classes)?;
            }
            return Ok(());
        }
        if self.kind == 2 {
            let length = half * channels.len();
            let mut target = Interleaved {
                values: &mut scratch.interleaved[..length],
            };
            target.values.fill(0.0);
            if decoded {
                self.decode_vectors(reader, codebooks, &mut target, length, &mut scratch.classes)?;
            }
            let stride = channels.len();
            for (position, &channel) in channels.iter().enumerate() {
                let residue = &mut residues[channel][..half];
                for (value, &sample) in residue
                    .iter_mut()
                    .zip(target.values[position..].iter().step_by(stride))
                {
                    *value = sample;
                }
            }
            return Ok(());
        }
        for &channel in channels {
            residues[channel][..half].fill(0.0);
        }
        if !decoded {
            return Ok(());
        }
        let mut target = Channels {
            residues,
            channels,
            silent,
            format0: self.kind == 0,
        };
        self.decode_vectors(reader, codebooks, &mut target, half, &mut scratch.classes)
    }

    /// Décodage par passes et partitions, commun aux trois types.
    fn decode_vectors<T: ResidueTarget>(
        &self,
        reader: &mut VorbisBitReader<'_>,
        codebooks: &[VorbisCodebook],
        target: &mut T,
        length: usize,
        classes: &mut [u8],
    ) -> io::Result<()> {
        let begin = self.begin.min(length);
        let end = self.end.min(length);
        let size = self.partition_size;
        let partitions = (end - begin) / size;
        if partitions == 0 {
            return Ok(());
        }
        let vectors = target.count();
        let classbook = &codebooks[self.classbook];
        let per_word = classbook.dimensions();
        let classifications = self.classifications as u32;
        for pass in 0..self.passes {
            let mut partition = 0;
            while partition < partitions {
                if pass == 0 {
                    for vector in 0..vectors {
                        if target.silent(vector) {
                            continue;
                        }
                        let mut value = or_stop!(classbook.decode(reader));
                        let row = &mut classes[vector * partitions..(vector + 1) * partitions];
                        for index in (0..per_word).rev() {
                            if let Some(class) = row.get_mut(partition + index) {
                                *class = (value % classifications) as u8;
                            }
                            value /= classifications;
                        }
                    }
                }
                for _ in 0..per_word {
                    if partition >= partitions {
                        break;
                    }
                    let offset = begin + partition * size;
                    for vector in 0..vectors {
                        if target.silent(vector) {
                            continue;
                        }
                        let class = usize::from(classes[vector * partitions + partition]);
                        let Some(book) = self.books[class][pass] else {
                            continue;
                        };
                        let codebook = &codebooks[usize::from(book)];
                        or_stop!(target.decode_partition(vector, reader, codebook, offset, size));
                    }
                    partition += 1;
                }
            }
        }
        Ok(())
    }
}

/// Destination des vecteurs décodés : un vecteur par canal (types 0 et 1) ou un seul
/// vecteur entrelacé (type 2).
trait ResidueTarget {
    fn count(&self) -> usize;
    fn silent(&self, vector: usize) -> bool;
    fn decode_partition(
        &mut self,
        vector: usize,
        reader: &mut VorbisBitReader<'_>,
        codebook: &VorbisCodebook,
        offset: usize,
        size: usize,
    ) -> io::Result<()>;
}

struct Channels<'a> {
    residues: &'a mut [Vec<f32>],
    channels: &'a [usize],
    silent: &'a [bool],
    format0: bool,
}

impl ResidueTarget for Channels<'_> {
    fn count(&self) -> usize {
        self.channels.len()
    }

    fn silent(&self, vector: usize) -> bool {
        self.silent[self.channels[vector]]
    }

    fn decode_partition(
        &mut self,
        vector: usize,
        reader: &mut VorbisBitReader<'_>,
        codebook: &VorbisCodebook,
        offset: usize,
        size: usize,
    ) -> io::Result<()> {
        let output = &mut self.residues[self.channels[vector]][offset..offset + size];
        if self.format0 {
            decode_format0(reader, codebook, output)
        } else {
            decode_format1(reader, codebook, output)
        }
    }
}

struct Interleaved<'a> {
    values: &'a mut [f32],
}

impl ResidueTarget for Interleaved<'_> {
    fn count(&self) -> usize {
        1
    }

    fn silent(&self, _: usize) -> bool {
        false
    }

    fn decode_partition(
        &mut self,
        _: usize,
        reader: &mut VorbisBitReader<'_>,
        codebook: &VorbisCodebook,
        offset: usize,
        size: usize,
    ) -> io::Result<()> {
        decode_format1(reader, codebook, &mut self.values[offset..offset + size])
    }
}

/// Type 2 sur deux canaux : la valeur entrelacée `p` va au canal `p % 2`, rang `p / 2`.
struct Stereo<'a> {
    left: &'a mut [f32],
    right: &'a mut [f32],
}

impl ResidueTarget for Stereo<'_> {
    fn count(&self) -> usize {
        1
    }

    fn silent(&self, _: usize) -> bool {
        false
    }

    fn decode_partition(
        &mut self,
        _: usize,
        reader: &mut VorbisBitReader<'_>,
        codebook: &VorbisCodebook,
        offset: usize,
        size: usize,
    ) -> io::Result<()> {
        let dimensions = codebook.dimensions();
        let count = size / dimensions;
        if offset % 2 == 0 && dimensions % 2 == 0 {
            let pairs = dimensions / 2;
            let mut rank = offset / 2;
            for _ in 0..count {
                let vector = codebook.decode_vector(reader)?;
                let left = &mut self.left[rank..rank + pairs];
                let right = &mut self.right[rank..rank + pairs];
                for ((left, right), pair) in left.iter_mut().zip(right.iter_mut()).zip(vector.chunks_exact(2))
                {
                    *left += pair[0];
                    *right += pair[1];
                }
                rank += pairs;
            }
            return Ok(());
        }
        let mut position = offset;
        for _ in 0..count {
            for &value in codebook.decode_vector(reader)? {
                let side = if position % 2 == 0 {
                    &mut *self.left
                } else {
                    &mut *self.right
                };
                side[position / 2] += value;
                position += 1;
            }
        }
        Ok(())
    }
}

/// Type 0 : les composantes d'un vecteur sont espacées de `taille / dimensions`.
fn decode_format0(
    reader: &mut VorbisBitReader<'_>,
    codebook: &VorbisCodebook,
    output: &mut [f32],
) -> io::Result<()> {
    let step = output.len() / codebook.dimensions();
    for start in 0..step {
        let vector = codebook.decode_vector(reader)?;
        for (value, &add) in output[start..].iter_mut().step_by(step).zip(vector) {
            *value += add;
        }
    }
    Ok(())
}

/// Types 1 et 2 : vecteurs consécutifs.
#[inline(always)]
fn decode_format1(
    reader: &mut VorbisBitReader<'_>,
    codebook: &VorbisCodebook,
    output: &mut [f32],
) -> io::Result<()> {
    match codebook.dimensions() {
        2 => {
            for chunk in output.chunks_exact_mut(2) {
                let vector = codebook.decode_vector(reader)?;
                chunk[0] += vector[0];
                chunk[1] += vector[1];
            }
        }
        4 => {
            for chunk in output.chunks_exact_mut(4) {
                let vector = codebook.decode_vector(reader)?;
                chunk[0] += vector[0];
                chunk[1] += vector[1];
                chunk[2] += vector[2];
                chunk[3] += vector[3];
            }
        }
        dimensions => {
            for chunk in output.chunks_exact_mut(dimensions) {
                let vector = codebook.decode_vector(reader)?;
                for (value, &add) in chunk.iter_mut().zip(vector) {
                    *value += add;
                }
            }
        }
    }
    Ok(())
}
