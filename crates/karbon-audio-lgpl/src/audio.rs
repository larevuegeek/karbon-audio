//! Types échangés avec karbon-audio : blocs PCM planaires empruntant les tampons du décodeur.
//! Mêmes formes que `karbon_audio::decoder` (sans le DSD), pour que l'adaptateur de
//! karbon-audio n'ait rien à copier.

use std::io;

/// Représentation des échantillons d'un bloc.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleFormat {
    /// Entiers signés alignés à droite dans un `i32` (WMA Lossless).
    Int { bits: u8 },
    /// Flottants normalisés autour de [-1, 1].
    Float,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioSpec {
    pub sample_rate: u32,
    pub channels: u16,
    pub format: SampleFormat,
}

/// Tampons d'un bloc, un par canal. Seuls les `frames` premiers éléments sont valides.
#[derive(Debug, Clone, Copy)]
pub enum AudioPlanes<'a> {
    Int(&'a [Vec<i32>]),
    Float(&'a [Vec<f32>]),
}

#[derive(Debug, Clone, Copy)]
pub struct AudioBlock<'a> {
    pub spec: AudioSpec,
    /// Nombre d'échantillons par canal.
    pub frames: usize,
    pub planes: AudioPlanes<'a>,
}

impl<'a> AudioBlock<'a> {
    pub fn int_plane(&self, channel: usize) -> Option<&'a [i32]> {
        match self.planes {
            AudioPlanes::Int(planes) => planes.get(channel).map(|plane| &plane[..self.frames]),
            AudioPlanes::Float(_) => None,
        }
    }

    pub fn float_plane(&self, channel: usize) -> Option<&'a [f32]> {
        match self.planes {
            AudioPlanes::Float(planes) => planes.get(channel).map(|plane| &plane[..self.frames]),
            AudioPlanes::Int(_) => None,
        }
    }
}

/// Décodeur d'un codec seul, alimenté en paquets par le lecteur de conteneur.
pub trait PacketDecoder: Send {
    fn spec(&self) -> AudioSpec;

    /// Décode un paquet complet. Un bloc vide (`frames == 0`) est permis.
    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>>;

    /// Oublie l'état dépendant des paquets précédents, après un déplacement.
    fn reset(&mut self);

    /// Retour au premier paquet du flux : état d'un décodeur neuf (par défaut `reset`).
    fn restart(&mut self) {
        self.reset();
    }
}

pub(crate) fn invalid_data(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) fn unsupported(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message)
}
