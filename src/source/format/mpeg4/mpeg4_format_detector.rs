use crate::source::format::{AudioFileFormat, AudioFormatResult};

// Appelé après reconnaissance du préfixe par le détecteur commun.
pub(crate) fn detect_mpeg4_format(header: &[u8]) -> AudioFormatResult {
    if header.len() < 16 {
        return AudioFormatResult::NeedMoreData { minimum_len: 16 };
    }

    let box_size = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);

    if box_size == 1 {
        // Taille étendue : les octets 8 à 15 sont une taille, pas une marque.
        let extended_size = u64::from_be_bytes([
            header[8], header[9], header[10], header[11], header[12], header[13], header[14],
            header[15],
        ]);
        if extended_size < 24 || (extended_size - 24) % 4 != 0 {
            return AudioFormatResult::Unknown;
        }

        // La marque se trouve au-delà des 16 octets : famille à confirmer.
        return AudioFormatResult::Candidate(AudioFileFormat::Mpeg4);
    }

    // Une ftyp ordinaire fait 16 octets, puis zéro ou plusieurs marques de 4.
    // La taille 0 signifie que la box s'étend jusqu'à la fin du fichier.
    if box_size != 0 && (box_size < 16 || (box_size - 16) % 4 != 0) {
        return AudioFormatResult::Unknown;
    }

    return match &header[8..12] {
        b"M4A " | b"M4B " | b"M4P " | b"M4V " | b"mp41" | b"mp42" => {
            AudioFormatResult::Detected(AudioFileFormat::Mpeg4)
        }

        // Marques ISO génériques : elles peuvent aussi servir à d'autres usages.
        b"isom" | b"iso2" | b"iso3" | b"iso4" | b"iso5" | b"iso6" | b"iso7" | b"iso8" | b"iso9"
        | b"isoa" | b"isob" | b"isoc" | b"dash" => {
            AudioFormatResult::Candidate(AudioFileFormat::Mpeg4)
        }

        // Famille ISO utilisée par 3GPP/3GPP2 ; aucune déduction du codec.
        b"3g2a" | b"3g2b" | b"3gp4" | b"3gp5" | b"3gp6" | b"kddi" => {
            AudioFormatResult::Candidate(AudioFileFormat::Mpeg4)
        }

        _ => AudioFormatResult::Unknown,
    };
}
