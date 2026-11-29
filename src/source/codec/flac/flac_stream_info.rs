//! Contenu de STREAMINFO : paramètres du flux FLAC, communs au format natif et à Ogg FLAC.
//! Les 34 octets sont fournis par le lecteur du conteneur ; aucune lecture de fichier ici.
//! Référence : RFC 9639, section 8.2.

use std::io;

pub(crate) const STREAM_INFO_LEN: usize = 34;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FlacStreamInfo {
    /// Taille minimale d'un bloc, en échantillons par canal (la dernière trame peut être plus courte).
    pub min_block_size: u16,
    /// Taille maximale d'un bloc : dimensionne les tampons du décodeur.
    pub max_block_size: u16,
    /// Taille minimale d'une trame en octets ; 0 signifie inconnue.
    pub min_frame_size: u32,
    /// Taille maximale d'une trame en octets ; 0 signifie inconnue.
    pub max_frame_size: u32,
    pub sample_rate: u32,
    pub channels: u8,
    pub bits_per_sample: u8,
    /// Échantillons par canal ; 0 signifie inconnu (flux diffusé en direct, par exemple).
    pub total_samples: u64,
    /// MD5 des échantillons décodés ; seize zéros signifient absent.
    pub md5: [u8; 16],
}

impl FlacStreamInfo {
    #[cfg(any(test, feature = "compare-symphonia"))]
    pub(crate) fn has_md5(&self) -> bool {
        self.md5 != [0; 16]
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) fn parse_flac_stream_info(content: &[u8]) -> io::Result<FlacStreamInfo> {
    let Some(content) = content.get(..STREAM_INFO_LEN) else {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "STREAMINFO tronqué",
        ));
    };

    let min_block_size = u16::from_be_bytes([content[0], content[1]]);
    let max_block_size = u16::from_be_bytes([content[2], content[3]]);
    let min_frame_size = u32::from_be_bytes([0, content[4], content[5], content[6]]);
    let max_frame_size = u32::from_be_bytes([0, content[7], content[8], content[9]]);

    // Les huit octets suivants regroupent quatre champs qui ne tombent pas sur des octets :
    // fréquence (20 bits), canaux - 1 (3), profondeur - 1 (5), total d'échantillons (36).
    let packed = u64::from_be_bytes(content[10..18].try_into().unwrap());
    let sample_rate = (packed >> 44) as u32;
    let channels = ((packed >> 41) & 0x07) as u8 + 1;
    let bits_per_sample = ((packed >> 36) & 0x1F) as u8 + 1;
    let total_samples = packed & 0x0F_FFFF_FFFF;

    let md5 = content[18..34].try_into().unwrap();

    // Les tailles de bloc annoncées ne sont que des indications : chaque trame porte la sienne
    // et le décodeur agrandit ses tampons si besoin. Des encodeurs fautifs écrivent 0 (65 536
    // ne tient pas sur 16 bits) ou des valeurs sous 16 ; libFLAC décode ces flux, nous aussi.
    // Restent refusées les valeurs qui empêchent d'interpréter le flux.
    if min_frame_size != 0 && max_frame_size != 0 && min_frame_size > max_frame_size {
        return Err(invalid("Taille de trame FLAC minimale supérieure à la maximale"));
    }
    if sample_rate == 0 {
        return Err(invalid("Fréquence FLAC nulle"));
    }
    if bits_per_sample < 4 {
        return Err(invalid("Profondeur FLAC inférieure à 4 bits"));
    }

    Ok(FlacStreamInfo {
        min_block_size,
        max_block_size,
        min_frame_size,
        max_frame_size,
        sample_rate,
        channels,
        bits_per_sample,
        total_samples,
        md5,
    })
}

#[cfg(test)]
#[path = "flac_stream_info_tests.rs"]
mod tests;
