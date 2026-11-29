//! Table des échantillons (paquets) d'une piste : positions, tailles et horodatages.
//! Construite depuis stts/stsc/stsz/stz2/stco/co64, puis complétée par les fragments (trun).
//! Les tables restent compactes : morceaux (chunks) et plages de durées, jamais un
//! horodatage par paquet. Toutes les tailles proviennent de boxes déjà bornées en mémoire.

use super::mpeg4_box::{FieldReader, child};
use crate::decoder::invalid_data;
use std::io;

/// Nombre maximal d'échantillons d'une piste.
const MAX_SAMPLES: u64 = u32::MAX as u64;

#[derive(Debug, Clone)]
enum SampleSizes {
    Constant(u32),
    Variable(Vec<u32>),
}

/// Morceau : échantillons contigus dans le fichier.
#[derive(Debug, Clone, Copy)]
struct Chunk {
    offset: u64,
    first: u32,
}

/// Plage d'échantillons de même durée.
#[derive(Debug, Clone, Copy)]
struct TimeRun {
    first: u32,
    start: u64,
    delta: u32,
}

#[derive(Debug, Clone)]
pub(crate) struct SampleTable {
    sizes: SampleSizes,
    /// Morceaux non vides, par premier échantillon croissant.
    chunks: Vec<Chunk>,
    times: Vec<TimeRun>,
    count: u32,
    duration: u64,
}

/// Échantillon prêt à lire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SampleInfo {
    pub index: u32,
    pub offset: u64,
    pub size: u32,
    pub time: u64,
    pub duration: u32,
}

/// Position de lecture séquentielle dans la table.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SampleCursor {
    index: u32,
    chunk: usize,
    offset: u64,
    run: usize,
    time: u64,
}

impl SampleCursor {
    pub(crate) fn index(&self) -> u32 {
        self.index
    }
}

fn read_sizes(stbl: &[u8]) -> io::Result<(SampleSizes, u64)> {
    if let Some(stsz) = child(stbl, b"stsz") {
        // Table vidée (fichiers d'étiquettes sans audio) : aucun échantillon.
        if stsz.len() < 12 {
            return Ok((SampleSizes::Variable(Vec::new()), 0));
        }
        let mut reader = FieldReader::new(stsz);
        reader.full_box()?;
        let size = reader.u32()?;
        let count = u64::from(reader.u32()?);
        if size != 0 {
            return Ok((SampleSizes::Constant(size), count));
        }
        // Liste tronquée : seuls les échantillons décrits sont lisibles.
        let count = count.min(reader.remaining() as u64 / 4);
        let sizes = (0..count)
            .map(|_| reader.u32())
            .collect::<io::Result<Vec<_>>>()?;
        return Ok((SampleSizes::Variable(sizes), count));
    }
    let Some(stz2) = child(stbl, b"stz2") else {
        return Err(invalid_data("Table stsz MPEG-4 absente"));
    };
    let mut reader = FieldReader::new(stz2);
    reader.full_box()?;
    reader.skip(3)?;
    let field_size = reader.u8()?;
    let count = u64::from(reader.u32()?);
    let data = reader.rest();
    let available = match field_size {
        4 => data.len() as u64 * 2,
        8 => data.len() as u64,
        16 => data.len() as u64 / 2,
        _ => return Err(invalid_data("Largeur stz2 MPEG-4 invalide")),
    };
    let count = count.min(available) as usize;
    let sizes = (0..count)
        .map(|index| match field_size {
            4 => u32::from(data[index / 2] >> (4 * (1 - index % 2)) & 0x0F),
            8 => u32::from(data[index]),
            _ => u32::from(u16::from_be_bytes([data[2 * index], data[2 * index + 1]])),
        })
        .collect();
    Ok((SampleSizes::Variable(sizes), count as u64))
}

fn read_chunk_offsets(stbl: &[u8]) -> io::Result<Vec<u64>> {
    let (data, wide) = match (child(stbl, b"stco"), child(stbl, b"co64")) {
        (Some(stco), _) => (stco, false),
        (None, Some(co64)) => (co64, true),
        (None, None) => return Err(invalid_data("Table stco MPEG-4 absente")),
    };
    let mut reader = FieldReader::new(data);
    reader.full_box()?;
    let width = if wide { 8 } else { 4 };
    let count = (reader.u32()? as usize).min(reader.remaining() / width);
    (0..count)
        .map(|_| {
            if wide {
                reader.u64()
            } else {
                reader.u32().map(u64::from)
            }
        })
        .collect()
}

impl SampleTable {
    /// Table vide, à compléter par des fragments.
    pub(crate) fn empty() -> Self {
        Self {
            sizes: SampleSizes::Variable(Vec::new()),
            chunks: Vec::new(),
            times: Vec::new(),
            count: 0,
            duration: 0,
        }
    }

    pub(crate) fn from_stbl(stbl: &[u8]) -> io::Result<Self> {
        let (sizes, size_count) = read_sizes(stbl)?;
        let offsets = read_chunk_offsets(stbl)?;

        // Correspondance échantillons → morceaux (stsc), premier morceau numéroté à partir de 1.
        let stsc = child(stbl, b"stsc").ok_or_else(|| invalid_data("Table stsc MPEG-4 absente"))?;
        let mut reader = FieldReader::new(stsc);
        reader.full_box()?;
        let entries = (reader.u32()? as usize).min(reader.remaining() / 12);
        let mut groups = Vec::with_capacity(entries);
        for _ in 0..entries {
            let first_chunk = reader.u32()?;
            let per_chunk = reader.u32()?;
            reader.skip(4)?;
            if first_chunk == 0
                || groups
                    .last()
                    .is_some_and(|&(previous, _)| first_chunk < previous)
            {
                return Err(invalid_data("Table stsc MPEG-4 invalide"));
            }
            groups.push((first_chunk, per_chunk));
        }
        let mut chunks = Vec::new();
        let mut total = 0u64;
        'groups: for (index, &(first_chunk, per_chunk)) in groups.iter().enumerate() {
            let end = groups.get(index + 1).map_or(offsets.len(), |&(next, _)| {
                (next as usize - 1).min(offsets.len())
            });
            for &offset in offsets.get(first_chunk as usize - 1..end).unwrap_or(&[]) {
                if total >= size_count.min(MAX_SAMPLES) {
                    break 'groups;
                }
                if per_chunk > 0 {
                    chunks.push(Chunk {
                        offset,
                        first: total as u32,
                    });
                    total += u64::from(per_chunk);
                }
            }
        }

        // Durées (stts).
        let stts = child(stbl, b"stts").ok_or_else(|| invalid_data("Table stts MPEG-4 absente"))?;
        let mut reader = FieldReader::new(stts);
        reader.full_box()?;
        let entries = (reader.u32()? as usize).min(reader.remaining() / 8);
        let mut table = Self {
            sizes,
            chunks,
            times: Vec::with_capacity(entries),
            count: 0,
            duration: 0,
        };
        let mut timed = 0u64;
        for _ in 0..entries {
            let count = u64::from(reader.u32()?);
            let delta = reader.u32()?;
            let count = count.min(MAX_SAMPLES - timed);
            table.push_times(timed as u32, count, delta);
            timed += count;
        }
        table.count = timed.min(total).min(size_count).min(MAX_SAMPLES) as u32;
        table.duration = table.time_at(table.count);
        Ok(table)
    }

    fn push_times(&mut self, first: u32, count: u64, delta: u32) {
        if count == 0 {
            return;
        }
        let start = match self.times.last() {
            Some(run) => run
                .start
                .saturating_add(u64::from(first - run.first) * u64::from(run.delta)),
            None => 0,
        };
        if self.times.last().is_none_or(|run| run.delta != delta) {
            self.times.push(TimeRun {
                first,
                start,
                delta,
            });
        }
    }

    /// Ajoute une suite d'échantillons contigus (trun d'un fragment) : (taille, durée).
    pub(crate) fn append_run(&mut self, offset: u64, samples: &[(u32, u32)]) {
        let first = self.count;
        let room = (MAX_SAMPLES - u64::from(first)) as usize;
        let samples = &samples[..samples.len().min(room)];
        if samples.is_empty() {
            return;
        }
        if let SampleSizes::Constant(size) = self.sizes {
            self.sizes = SampleSizes::Variable(vec![size; first as usize]);
        }
        if let SampleSizes::Variable(sizes) = &mut self.sizes {
            sizes.truncate(first as usize);
            sizes.extend(samples.iter().map(|&(size, _)| size));
        }
        // Les tables du moov peuvent décrire plus d'échantillons que ceux retenus.
        self.chunks.truncate(self.chunk_count_before(first));
        self.times
            .truncate(self.times.partition_point(|run| run.first < first));
        for (index, &(_, duration)) in samples.iter().enumerate() {
            self.push_times(first + index as u32, 1, duration);
        }
        self.chunks.push(Chunk { offset, first });
        self.count = first + samples.len() as u32;
        self.duration = self.time_at(self.count);
    }

    /// Morceaux entièrement avant l'échantillon `first`.
    fn chunk_count_before(&self, first: u32) -> usize {
        self.chunks.partition_point(|chunk| chunk.first < first)
    }

    pub(crate) fn len(&self) -> u32 {
        self.count
    }

    /// Durée totale, en unités de la piste.
    pub(crate) fn duration(&self) -> u64 {
        self.duration
    }

    fn size(&self, index: u32) -> u32 {
        match &self.sizes {
            SampleSizes::Constant(size) => *size,
            SampleSizes::Variable(sizes) => sizes.get(index as usize).copied().unwrap_or(0),
        }
    }

    fn run_of(&self, index: u32) -> usize {
        self.times
            .partition_point(|run| run.first <= index)
            .saturating_sub(1)
    }

    /// Horodatage du début de l'échantillon `index` (fin de piste au-delà).
    pub(crate) fn time_at(&self, index: u32) -> u64 {
        match self.times.get(self.run_of(index)) {
            Some(run) if index >= run.first => run
                .start
                .saturating_add(u64::from(index - run.first) * u64::from(run.delta)),
            _ => 0,
        }
    }

    /// Échantillon contenant l'instant `time` (le nombre d'échantillons au-delà de la fin).
    pub(crate) fn sample_at_time(&self, time: u64) -> u32 {
        if time >= self.duration {
            return self.count;
        }
        let run = self
            .times
            .partition_point(|run| run.start <= time)
            .saturating_sub(1);
        let Some(current) = self.times.get(run) else {
            return 0;
        };
        let next_first = self
            .times
            .get(run + 1)
            .map_or(self.count, |next| next.first);
        let within = match current.delta {
            0 => 0,
            delta => (time - current.start) / u64::from(delta),
        };
        (u64::from(current.first) + within).min(u64::from(next_first.max(1) - 1)) as u32
    }

    /// Curseur placé sur l'échantillon `index`.
    pub(crate) fn cursor_at(&self, index: u32) -> SampleCursor {
        let index = index.min(self.count);
        let chunk = self
            .chunk_count_before(index.saturating_add(1))
            .saturating_sub(1);
        let mut offset = 0u64;
        if let Some(found) = self.chunks.get(chunk) {
            offset = found.offset;
            for previous in found.first..index {
                offset = offset.saturating_add(u64::from(self.size(previous)));
            }
        }
        let run = self.run_of(index);
        SampleCursor {
            index,
            chunk,
            offset,
            run,
            time: self.time_at(index),
        }
    }

    /// Échantillon sous le curseur, qui avance ensuite d'une position.
    pub(crate) fn next(&self, cursor: &mut SampleCursor) -> Option<SampleInfo> {
        if cursor.index >= self.count {
            return None;
        }
        // Passage au morceau suivant.
        while let Some(next) = self.chunks.get(cursor.chunk + 1) {
            if next.first > cursor.index {
                break;
            }
            cursor.chunk += 1;
            cursor.offset = next.offset;
        }
        while let Some(next) = self.times.get(cursor.run + 1) {
            if next.first > cursor.index {
                break;
            }
            cursor.run += 1;
        }
        let delta = self.times.get(cursor.run).map_or(0, |run| run.delta);
        let size = self.size(cursor.index);
        let info = SampleInfo {
            index: cursor.index,
            offset: cursor.offset,
            size,
            time: cursor.time,
            duration: delta,
        };
        cursor.index += 1;
        cursor.offset = cursor.offset.saturating_add(u64::from(size));
        cursor.time = cursor.time.saturating_add(u64::from(delta));
        Some(info)
    }
}
