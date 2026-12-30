//! Interface du décodeur : unités d'accès en entrée, plans PCM en sortie.

use super::truehd_error::Error;
use super::truehd_filter::MAX_FRAMES;
use super::truehd_layout::{Layout, MAX_CHANNELS};
use super::truehd_major_sync::MajorSync;
use super::truehd_matrix::{PLANES, Samples};
use super::truehd_substream::Substream;
use super::truehd_units::{self as units, Units};

/// Un paquet M2TS groupe quelques dizaines d'unités ; borne la mémoire d'un tampon hostile.
pub(super) const MAX_UNITS: usize = 1024;
const SUBSTREAMS: usize = 3;

/// Mixage voulu, parmi ceux que l'encodeur a prévus. S'il manque au flux, le plus proche
/// qui a moins de canaux est rendu : [`Block::layout`] dit lequel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presentation {
    /// Deux canaux, un seul sous-flux : le moins coûteux.
    Stereo,
    /// Six canaux au plus.
    #[cfg(test)]
    Surround,
    /// Huit canaux au plus.
    Full,
}

/// Description des échantillons décodés (`Decoder::planes`).
#[derive(Debug, Clone, Copy)]
pub struct Block {
    pub sample_rate: u32,
    pub layout: Layout,
    /// Échantillons par canal.
    pub frames: usize,
    /// Échantillons par canal d'une unité d'accès.
    pub unit_frames: usize,
}

/// Ce que la dernière synchronisation majeure a établi.
#[derive(Clone, Copy)]
struct Format {
    sync: MajorSync,
    layout: Layout,
    /// Plan rendu pour chaque place annoncée par le flux.
    planes: [usize; MAX_CHANNELS],
}

pub struct Decoder {
    wanted: Presentation,
    format: Option<Format>,
    substreams: [Substream; SUBSTREAMS],
    samples: Box<Samples>,
    output: Vec<Vec<i32>>,
    /// Contrôle sans perte en cours ; `None` s'il manque des échantillons à l'intervalle.
    check: Option<u32>,
    verified: Option<bool>,
}

impl Decoder {
    pub fn new(presentation: Presentation) -> Self {
        Self {
            wanted: presentation,
            format: None,
            substreams: Default::default(),
            samples: Box::new([[0; MAX_FRAMES]; PLANES]),
            output: Vec::new(),
            check: None,
            verified: None,
        }
    }

    /// Échantillons du dernier appel réussi : un plan par canal, dans l'ordre de `layout`, en
    /// entiers signés de 24 bits alignés à droite.
    pub fn planes(&self) -> &[Vec<i32>] {
        &self.output
    }

    /// Contrôle sans perte de l'encodeur, transmis une fois par synchronisation majeure : il
    /// porte sur les échantillons rendus depuis la précédente, avant l'unité qui le porte.
    /// `None` si le dernier tampon n'en contient pas.
    #[cfg(test)]
    pub fn verified(&self) -> Option<bool> {
        self.verified
    }

    /// Oublie le flux en cours, après un saut : la prochaine unité utile est une
    /// synchronisation majeure.
    pub fn reset(&mut self) {
        self.format = None;
        self.check = None;
    }

    /// Décode une ou plusieurs unités d'accès entières et consécutives.
    ///
    /// `Ok(None)` tant qu'aucune synchronisation majeure n'est passée. Une erreur fait perdre
    /// tout le tampon ; le décodage reprend à la synchronisation majeure suivante.
    pub fn push(&mut self, access_unit: &[u8]) -> Result<Option<Block>, Error> {
        self.output.iter_mut().for_each(Vec::clear);
        self.verified = None;
        // Le format survit à une fin de flux annoncée dans le tampon.
        let mut decoded = None;
        for (index, unit) in Units::new(access_unit).enumerate() {
            let result = match unit {
                _ if index == MAX_UNITS => Err(Error::Unsupported("tampon trop long")),
                Ok(unit) => self.decode_unit(unit),
                Err(error) => Err(error),
            };
            match result {
                Ok(format) => decoded = format.or(decoded),
                Err(error) => {
                    self.reset();
                    return Err(error);
                }
            }
        }
        Ok(decoded.map(|Format { sync, layout, .. }| Block {
            sample_rate: sync.sample_rate,
            layout,
            frames: self.output.first().map_or(0, Vec::len),
            unit_frames: sync.frames,
        }))
    }

    /// Rend le format de l'unité décodée ; `None` si le décodage n'a pas encore commencé.
    fn decode_unit(&mut self, unit: &[u8]) -> Result<Option<Format>, Error> {
        let major = units::major_sync(unit, self.wanted)?;
        let (sync, major_size) = match (major, self.format) {
            (Some(major), _) => major,
            (None, Some(format)) => (format.sync, 0),
            (None, None) => return Ok(None),
        };

        let last = sync.selected.ilog2() as usize;
        let mut end: Option<(usize, bool)> = None;
        let mut expected_check = None;
        units::for_each_segment(unit, &sync, major_size, |index, segment| {
            if major.is_some() && !segment.restarts {
                return Err(Error::Invalid("synchronisation majeure sans redémarrage"));
            }
            let substream = self
                .substreams
                .get_mut(index)
                .ok_or(Error::Unsupported("sous-flux d'objets"))?;
            let decoded = substream.decode(segment, &mut self.samples, sync.frames)?;
            let this_end = (decoded.frames, decoded.end_of_stream);
            if end.replace(this_end).is_some_and(|other| other != this_end) {
                return Err(Error::Invalid("sous-flux de durées différentes"));
            }
            if index == last {
                expected_check = decoded.expected_check;
            }
            Ok(())
        })?;
        let (frames, end_of_stream) = end.unwrap_or_default();
        if frames != sync.frames && !end_of_stream {
            return Err(Error::Invalid("unité incomplète"));
        }

        let substream = &mut self.substreams[last];
        let format = match (major, self.format) {
            (None, Some(format)) => format,
            _ => new_format(sync, substream.channels())?,
        };
        if self
            .format
            .is_some_and(|old| (old.sync, old.layout) != (format.sync, format.layout))
        {
            // Un bloc n'a qu'un format : ce qui précède dans ce tampon est abandonné.
            self.output.iter_mut().for_each(Vec::clear);
        }
        if let Some(expected) = expected_check {
            if let Some(check) = self.check {
                let intact = check.to_le_bytes().iter().fold(0, |all, byte| all ^ byte) == expected;
                self.verified = Some(self.verified.unwrap_or(true) && intact);
            }
            self.check = Some(0);
        }
        self.output.resize_with(substream.channels(), Vec::new);
        substream.rematrix(&mut self.samples, frames);
        self.emit(&format, last, frames);

        self.format = (!end_of_stream).then_some(format);
        if end_of_stream {
            self.check = None;
        }
        Ok(Some(format))
    }

    /// Décale et range les canaux dans les plans de sortie.
    fn emit(&mut self, format: &Format, last: usize, frames: usize) {
        let substream = &self.substreams[last];
        let mut check = 0;
        for (channel, &place) in substream.assignment().iter().enumerate() {
            let shift = substream.output_shifts()[channel];
            let mut xor = 0;
            self.output[format.planes[place]].extend(self.samples[channel][..frames].iter().map(
                |&sample| {
                    let sample = if shift < 0 {
                        sample >> -shift
                    } else {
                        sample << shift
                    };
                    xor ^= sample;
                    sample << 8 >> 8
                },
            ));
            check ^= (xor as u32 & 0xFF_FFFF) << channel;
        }
        self.check = self.check.map(|all| all ^ check);
    }
}

/// La disposition annoncée fait foi si elle a le bon nombre de canaux.
fn new_format(sync: MajorSync, channels: usize) -> Result<Format, Error> {
    let layout = match channels {
        _ if sync.layout.channels() == channels => sync.layout,
        1 => Layout::MONO,
        2 => Layout::STEREO,
        _ => return Err(Error::Invalid("nombre de canaux")),
    };
    let (layout, planes) = layout.sorted();
    Ok(Format {
        sync,
        layout,
        planes,
    })
}

#[cfg(test)]
#[path = "truehd_decoder_tests.rs"]
mod tests;
