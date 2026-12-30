//! Paquets TrueHD ou MLP d'un conteneur (Matroska `A_TRUEHD`, `A_MLP`) : un paquet = une unité
//! d'accès, de 1/1200 s (1/1102,5 s pour les multiples de 44,1 kHz).

use super::truehd_decoder::{Block, Decoder, MAX_UNITS, Presentation};
use super::truehd_error::Error;
use super::truehd_units::Units;
use crate::decoder::{AudioBlock, AudioPlanes, AudioSpec, PacketDecoder, SampleFormat, invalid_data};
use std::io;

/// Unités d'accès entre deux synchronisations majeures, au plus (Dolby, § 3).
pub(crate) const MAX_SYNC_INTERVAL: usize = 128;

pub(crate) struct TrueHdPacketDecoder {
    decoder: Decoder,
    spec: AudioSpec,
    /// Sortie du mixage stéréo que porte le flux.
    stereo: AudioSpec,
    unit_frames: usize,
    silence: Vec<Vec<i32>>,
}

fn spec_of(block: &Block) -> AudioSpec {
    AudioSpec {
        sample_rate: block.sample_rate,
        channels: block.layout.channels() as u16,
        // Les flux de 16 ou 20 bits sortent aussi calés sur 24 : la profondeur d'origine n'est
        // pas annoncée.
        format: SampleFormat::Int { bits: 24 },
    }
}

/// Sortie d'une présentation et échantillons par unité, si le paquet permet de commencer.
fn probe(packet: &[u8], presentation: Presentation) -> Result<Option<(AudioSpec, usize)>, Error> {
    let mut decoder = Decoder::new(presentation);
    Ok(decoder.push(packet)?.map(|block| (spec_of(&block), block.unit_frames)))
}

impl TrueHdPacketDecoder {
    /// La disposition de sortie est celle de la première synchronisation majeure décodable,
    /// dans la présentation la plus complète ; le décodeur repart ensuite du début.
    pub(crate) fn new<'a>(packets: impl IntoIterator<Item = &'a [u8]>) -> io::Result<Self> {
        let mut first_error = None;
        for packet in packets {
            let found = probe(packet, Presentation::Full).and_then(|full| Ok(full.zip(probe(packet, Presentation::Stereo)?)));
            match found {
                Ok(Some(((spec, unit_frames), (stereo, _)))) => {
                    return Ok(Self {
                        decoder: Decoder::new(Presentation::Full),
                        spec,
                        stereo,
                        unit_frames,
                        silence: vec![Vec::new(); usize::from(spec.channels)],
                    });
                }
                Ok(None) => {}
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        Err(first_error.map_or_else(|| invalid_data("Aucune synchronisation TrueHD"), io::Error::from))
    }

    /// Échantillons par canal d'une unité d'accès.
    pub(crate) fn unit_frames(&self) -> u64 {
        self.unit_frames as u64
    }
}

impl PacketDecoder for TrueHdPacketDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    /// Un paquet abîmé fait attendre la synchronisation majeure suivante, comme un départ au
    /// milieu du flux. Ce qui manque est rendu muet : la durée de la piste est conservée.
    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        let decoded = self.decoder.push(packet).ok().flatten();
        // Autre disposition en cours de flux : la sortie n'en change pas, muette elle aussi.
        let decoded = decoded.filter(|block| spec_of(block) == self.spec).map(|block| block.frames);
        let (frames, planes) = match decoded {
            Some(frames) => (frames, self.decoder.planes()),
            None => {
                let units = Units::new(packet).take(MAX_UNITS).filter(Result::is_ok).count().max(1);
                let frames = units * self.unit_frames;
                self.silence.iter_mut().for_each(|plane| plane.resize(frames, 0));
                (frames, &self.silence[..])
            }
        };
        Ok(AudioBlock { spec: self.spec, frames, planes: AudioPlanes::Int(planes) })
    }

    fn reset(&mut self) {
        self.decoder.reset();
    }

    fn select_stereo(&mut self) -> bool {
        if self.spec.channels <= 2 {
            return false;
        }
        self.decoder = Decoder::new(Presentation::Stereo);
        self.spec = self.stereo;
        self.silence.resize_with(usize::from(self.spec.channels), Vec::new);
        true
    }
}

#[cfg(test)]
#[path = "truehd_packet_decoder_tests.rs"]
mod tests;
