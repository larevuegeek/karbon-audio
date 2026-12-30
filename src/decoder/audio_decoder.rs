//! Contrat commun des décodeurs : blocs PCM planaires produits à la demande (« pull »).
//! La sortie (carte son, flux réseau, transcodage) appelle `next_block` à son rythme ;
//! le bloc emprunte les tampons internes du décodeur : aucune allocation par bloc.

use crate::tags::Tags;
use std::io;

/// Représentation des échantillons d'un bloc.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SampleFormat {
    /// Entiers signés alignés à droite dans un `i32` : 24 bits → -8 388 608 à 8 388 607.
    /// Les codecs sans perte (FLAC, ALAC, PCM entier) restent dans ce domaine : bit-perfect.
    Int { bits: u8 },
    /// Flottants normalisés autour de [-1, 1] : codecs avec perte et PCM flottant.
    Float,
    /// DSD 1 bit : octets MSB-first, le premier échantillon dans le bit de poids fort.
    /// `sample_rate` est alors la fréquence en bits (2 822 400 pour DSD64).
    Dsd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AudioSpec {
    pub sample_rate: u32,
    pub channels: u16,
    pub format: SampleFormat,
}

/// Tampons d'un bloc, un par canal. Seuls les `frames` premiers éléments sont valides
/// (pour DSD : les `frames / 8` premiers octets).
#[derive(Debug, Clone, Copy)]
pub enum AudioPlanes<'a> {
    Int(&'a [Vec<i32>]),
    Float(&'a [Vec<f32>]),
    Dsd(&'a [Vec<u8>]),
}

#[derive(Debug, Clone, Copy)]
pub struct AudioBlock<'a> {
    pub spec: AudioSpec,
    /// Nombre d'échantillons par canal (de bits par canal pour DSD).
    pub frames: usize,
    pub planes: AudioPlanes<'a>,
}

impl<'a> AudioBlock<'a> {
    pub fn int_plane(&self, channel: usize) -> Option<&'a [i32]> {
        match self.planes {
            AudioPlanes::Int(planes) => planes.get(channel).map(|plane| &plane[..self.frames]),
            _ => None,
        }
    }

    pub fn float_plane(&self, channel: usize) -> Option<&'a [f32]> {
        match self.planes {
            AudioPlanes::Float(planes) => planes.get(channel).map(|plane| &plane[..self.frames]),
            _ => None,
        }
    }

    pub fn dsd_plane(&self, channel: usize) -> Option<&'a [u8]> {
        match self.planes {
            AudioPlanes::Dsd(planes) => planes
                .get(channel)
                .map(|plane| &plane[..self.frames.div_ceil(8)]),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecoderOptions {
    /// Retirer le délai et le remplissage de l'encodeur (MP3 LAME, AAC iTunes…) pour un
    /// enchaînement sans blanc. Sans effet sur les codecs sans perte.
    pub gapless: bool,
}

impl Default for DecoderOptions {
    fn default() -> Self {
        Self { gapless: true }
    }
}

pub trait AudioDecoder: Send {
    fn spec(&self) -> AudioSpec;

    /// Durée totale en échantillons par canal, si le conteneur l'annonce.
    fn total_frames(&self) -> Option<u64>;

    /// Durée estimée quand le conteneur ne l'annonce pas (MP3 à débit constant sans en-tête
    /// Xing : taille des données sur débit). Par défaut `total_frames`.
    fn estimated_total_frames(&self) -> Option<u64> {
        self.total_frames()
    }

    /// Bloc suivant, ou `None` à la fin du flux.
    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>>;

    /// Positionne le flux pour que le prochain bloc commence exactement à `frame`
    /// (borné à la fin du flux). Renvoie la position effective.
    fn seek(&mut self, frame: u64) -> io::Result<u64>;

    /// Déplacement rapide, pour la lecture : peut s'arrêter près de `frame` sans lire tout
    /// ce qui précède. La position rendue est alors estimée (MP3 sans horodatage : saut
    /// d'après la table Xing ou le débit). Par défaut, `seek`.
    fn seek_near(&mut self, frame: u64) -> io::Result<u64> {
        self.seek(frame)
    }

    /// Demande le mixage stéréo que l'encodeur a prévu, si le flux en porte un distinct du
    /// multicanal (TrueHD, MLP) : bien moins de calcul qu'un décodage complet réduit ensuite.
    /// À appeler avant le premier bloc. Vrai s'il est choisi : `spec` a alors changé. Sinon rien
    /// ne change, et une réduction reste à faire (`dsp::DownmixedDecoder`).
    fn select_stereo(&mut self) -> bool {
        false
    }

    /// Tags portés par le flux lui-même, qui changent en cours de lecture (radio Ogg
    /// chaînée : un maillon par morceau). Rendus une seule fois, juste après le premier bloc
    /// qu'ils concernent ; `None` sinon.
    fn take_stream_tags(&mut self) -> Option<Tags> {
        None
    }
}

/// Décodeur d'un codec seul, alimenté en paquets par le lecteur de conteneur (Ogg, MPEG-4…).
pub(crate) trait PacketDecoder: Send {
    fn spec(&self) -> AudioSpec;

    /// Décode un paquet complet. Un bloc vide (`frames == 0`) est permis : amorçage Vorbis…
    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>>;

    /// Oublie l'état dépendant des paquets précédents, après un déplacement.
    fn reset(&mut self);

    /// Retour au premier paquet du flux : état d'un décodeur neuf (par défaut `reset`).
    fn restart(&mut self) {
        self.reset();
    }

    /// Passe au mixage stéréo porté par le flux (voir `AudioDecoder::select_stereo`).
    fn select_stereo(&mut self) -> bool {
        false
    }

    /// Paquet perdu ou illisible de `frames` échantillons (0 : durée du dernier paquet) :
    /// masquage, reconstruit si possible avec la redondance de `next`, le paquet suivant
    /// (Opus : FEC). `None` : codec sans masquage.
    fn conceal(&mut self, _frames: usize, _next: Option<&[u8]>) -> Option<AudioBlock<'_>> {
        None
    }

    /// Structure du paquet valide, sans le décoder ; un paquet illisible est confié à
    /// `conceal` par les conteneurs qui connaissent sa durée (par défaut : toujours lisible).
    fn is_readable(&self, _packet: &[u8]) -> bool {
        true
    }
}

pub(crate) fn invalid_data(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) fn unsupported(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message)
}

/// Source de lecture d'un décodeur : fichier local, partage réseau ou tampon en mémoire.
pub trait ReadSeek: io::Read + io::Seek + Send {}
impl<T: io::Read + io::Seek + Send> ReadSeek for T {}
