//! Pistes Matroska (élément `Tracks`) : choix de la piste audio et configuration du codec
//! d'après `CodecID` et `CodecPrivate`.

use super::ebml::{children, float, string, uint};
use crate::decoder::invalid_data;
use crate::source::codec::AudioCodec;
use crate::source::codec::pcm::PcmEncoding;
use std::io;

pub(crate) mod id {
    pub const TRACK_ENTRY: u32 = 0xAE;
    pub const TRACK_NUMBER: u32 = 0xD7;
    pub const TRACK_TYPE: u32 = 0x83;
    pub const FLAG_ENABLED: u32 = 0xB9;
    pub const CODEC_ID: u32 = 0x86;
    pub const CODEC_PRIVATE: u32 = 0x63A2;
    pub const CODEC_DELAY: u32 = 0x56AA;
    pub const SEEK_PRE_ROLL: u32 = 0x56BB;
    pub const AUDIO: u32 = 0xE1;
    pub const SAMPLING_FREQUENCY: u32 = 0xB5;
    pub const OUTPUT_SAMPLING_FREQUENCY: u32 = 0x78B5;
    pub const CHANNELS: u32 = 0x9F;
    pub const BIT_DEPTH: u32 = 0x6264;
    pub const CONTENT_ENCODINGS: u32 = 0x6D80;
    pub const CONTENT_ENCODING: u32 = 0x6240;
    pub const CONTENT_ENCODING_TYPE: u32 = 0x5033;
    pub const CONTENT_COMPRESSION: u32 = 0x5034;
    pub const CONTENT_COMP_ALGO: u32 = 0x4254;
    pub const CONTENT_COMP_SETTINGS: u32 = 0x4255;
}

const TRACK_TYPE_AUDIO: u64 = 2;
/// Algorithme « retrait d'en-tête » : un préfixe commun retiré de chaque trame.
const COMP_HEADER_STRIPPING: u64 = 3;

/// Configuration nécessaire au décodeur, d'après `CodecID` et `CodecPrivate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MatroskaCodec {
    /// `OpusHead` complet.
    Opus { head: Vec<u8> },
    /// Paquets d'identification et de configuration (le commentaire est ignoré).
    Vorbis { identification: Vec<u8>, setup: Vec<u8> },
    /// STREAMINFO (34 octets).
    Flac { stream_info: Vec<u8> },
    /// AudioSpecificConfig, reconstitué d'après le `CodecID` des anciens fichiers.
    Aac { audio_specific_config: Vec<u8> },
    /// Cookie ALAC.
    Alac { cookie: Vec<u8> },
    /// Configuration lue dans la première trame.
    Ac3 { eac3: bool },
    /// Disposition lue dans les premiers paquets (Core, XLL, LBR…).
    Dts,
    /// TrueHD ou MLP : disposition lue dans la première synchronisation majeure.
    TrueHd,
    MpegAudio,
    Pcm { encoding: PcmEncoding },
    /// Version du format des blocs (`CodecPrivate`, 2 octets).
    WavPack { version: u16 },
    /// Profondeur de la piste (8, 16 ou 24 bits).
    Tta { bits: u16 },
    /// Codec connu de Matroska mais non décodé ici.
    Other,
}

#[derive(Debug, Clone)]
pub(crate) struct MatroskaTrack {
    pub number: u64,
    pub codec_id: String,
    pub codec: MatroskaCodec,
    pub sample_rate: u32,
    pub channels: u16,
    /// Délai intrinsèque du codec (amorce), en nanosecondes.
    pub codec_delay: u64,
    /// Durée à décoder avant une position cherchée (Opus : 80 ms), en nanosecondes.
    pub seek_pre_roll: u64,
    /// Préfixe retiré de chaque trame (`ContentCompAlgo` 3), à remettre en tête.
    pub header_strip: Option<Vec<u8>>,
}

impl MatroskaTrack {
    /// Codec de la sonde.
    pub(crate) fn audio_codec(&self) -> AudioCodec {
        let id = self.codec_id.as_str();
        match id {
            "A_OPUS" => AudioCodec::Opus,
            "A_VORBIS" => AudioCodec::Vorbis,
            "A_FLAC" => AudioCodec::Flac,
            "A_ALAC" => AudioCodec::Alac,
            "A_EAC3" => AudioCodec::Eac3,
            "A_MPEG/L1" => AudioCodec::Mp1,
            "A_MPEG/L2" => AudioCodec::Mp2,
            "A_MPEG/L3" => AudioCodec::Mp3,
            "A_WAVPACK4" => AudioCodec::WavPack,
            "A_TTA1" => AudioCodec::Tta,
            "A_TRUEHD" => AudioCodec::TrueHd,
            "A_MLP" => AudioCodec::Mlp,
            _ if id == "A_AAC" || id.starts_with("A_AAC/") => AudioCodec::Aac,
            _ if id == "A_AC3" || id.starts_with("A_AC3/") => AudioCodec::Ac3,
            _ if id == "A_DTS" || id.starts_with("A_DTS/") => AudioCodec::Dts,
            _ if id.starts_with("A_PCM/") => AudioCodec::Pcm,
            _ => AudioCodec::Unknown,
        }
    }
}

/// Paquets laçés à la manière de Xiph (CodecPrivate de Vorbis) : nombre − 1, tailles en
/// sommes d'octets 255, puis les paquets (le dernier occupe le reste).
fn xiph_packets(bytes: &[u8]) -> Option<Vec<&[u8]>> {
    let count = usize::from(*bytes.first()?) + 1;
    let mut position = 1;
    let mut sizes = Vec::with_capacity(count);
    for _ in 1..count {
        let mut size = 0usize;
        loop {
            let byte = *bytes.get(position)?;
            position += 1;
            size += usize::from(byte);
            if byte != 255 {
                break;
            }
        }
        sizes.push(size);
    }
    let mut packets = Vec::with_capacity(count);
    for size in sizes {
        packets.push(bytes.get(position..position.checked_add(size)?)?);
        position += size;
    }
    packets.push(bytes.get(position..)?);
    Some(packets)
}

const AAC_RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];

/// AudioSpecificConfig des anciens identifiants (`A_AAC/MPEG4/LC/SBR`…), sans CodecPrivate.
fn legacy_aac_config(codec_id: &str, rate: u32, output_rate: u32, channels: u16) -> Option<Vec<u8>> {
    let profile = codec_id.split('/').nth(2)?;
    let object_type: u32 = match profile {
        "MAIN" => 1,
        "LC" => 2,
        "SSR" => 3,
        "LTP" => 4,
        _ => return None,
    };
    let index = |rate: u32| AAC_RATES.iter().position(|&value| value == rate).map(|index| index as u32);
    let rate_index = index(rate)?;
    let channels = u32::from(channels.min(7));
    if codec_id.ends_with("/SBR") {
        // SBR explicite et hiérarchique : type 5, fréquence du cœur, canaux, fréquence de
        // sortie, puis le type du cœur (27 bits, complétés à 32).
        let output = index(if output_rate > 0 { output_rate } else { rate * 2 })?;
        let bits = (5 << 27) | (rate_index << 23) | (channels << 19) | (output << 15) | (object_type << 10);
        return Some(bits.to_be_bytes().to_vec());
    }
    let bits = ((object_type << 11) | (rate_index << 7) | (channels << 3)) as u16;
    Some(bits.to_be_bytes().to_vec())
}

fn codec_config(
    codec_id: &str,
    private: &[u8],
    rate: u32,
    output_rate: u32,
    channels: u16,
    bit_depth: u64,
) -> io::Result<MatroskaCodec> {
    Ok(match codec_id {
        "A_OPUS" => MatroskaCodec::Opus { head: private.to_vec() },
        "A_VORBIS" => {
            let packets = xiph_packets(private).filter(|packets| packets.len() == 3);
            let packets = packets.ok_or_else(|| invalid_data("En-têtes Vorbis Matroska invalides"))?;
            MatroskaCodec::Vorbis { identification: packets[0].to_vec(), setup: packets[2].to_vec() }
        }
        "A_FLAC" => {
            // `fLaC`, puis l'en-tête du bloc STREAMINFO (type 0, 34 octets).
            let info = private
                .strip_prefix(b"fLaC")
                .filter(|rest| rest.len() >= 38 && rest[0] & 0x7F == 0)
                .ok_or_else(|| invalid_data("STREAMINFO FLAC Matroska absent"))?;
            MatroskaCodec::Flac { stream_info: info[4..38].to_vec() }
        }
        "A_ALAC" => MatroskaCodec::Alac { cookie: private.to_vec() },
        "A_EAC3" => MatroskaCodec::Ac3 { eac3: true },
        "A_TRUEHD" | "A_MLP" => MatroskaCodec::TrueHd,
        "A_MPEG/L1" | "A_MPEG/L2" | "A_MPEG/L3" => MatroskaCodec::MpegAudio,
        "A_TTA1" => MatroskaCodec::Tta { bits: u16::try_from(bit_depth).unwrap_or(0) },
        "A_WAVPACK4" => MatroskaCodec::WavPack {
            version: private.get(..2).map_or(0x403, |bytes| u16::from_le_bytes([bytes[0], bytes[1]])),
        },
        "A_PCM/INT/LIT" | "A_PCM/INT/BIG" | "A_PCM/FLOAT/IEEE" => {
            let bytes = u8::try_from(bit_depth / 8).unwrap_or(0);
            let little_endian = codec_id != "A_PCM/INT/BIG";
            match (codec_id, bit_depth) {
                ("A_PCM/FLOAT/IEEE", 32 | 64) => MatroskaCodec::Pcm { encoding: PcmEncoding::Float { bytes, little_endian } },
                // Comme FFmpeg : l'entier 8 bits est non signé dans les deux boutismes.
                (_, 8) if codec_id != "A_PCM/FLOAT/IEEE" => {
                    MatroskaCodec::Pcm { encoding: PcmEncoding::Int { bytes, little_endian, unsigned: true } }
                }
                (_, 16 | 24 | 32) if codec_id != "A_PCM/FLOAT/IEEE" => {
                    MatroskaCodec::Pcm { encoding: PcmEncoding::Int { bytes, little_endian, unsigned: false } }
                }
                _ => MatroskaCodec::Other,
            }
        }
        id if id == "A_AAC" || id.starts_with("A_AAC/") => {
            let config = if private.len() >= 2 { Some(private.to_vec()) } else { legacy_aac_config(id, rate, output_rate, channels) };
            MatroskaCodec::Aac {
                audio_specific_config: config.ok_or_else(|| invalid_data("Configuration AAC Matroska absente"))?,
            }
        }
        id if id == "A_AC3" || id.starts_with("A_AC3/") => MatroskaCodec::Ac3 { eac3: false },
        id if id == "A_DTS" || id.starts_with("A_DTS/") => MatroskaCodec::Dts,
        _ => MatroskaCodec::Other,
    })
}

/// Préfixe de retrait d'en-tête ; `Err` pour une compression (zlib…) ou un chiffrement.
fn read_content_encodings(bytes: &[u8]) -> io::Result<Option<Vec<u8>>> {
    let mut strip = None;
    for (element, encoding) in children(bytes) {
        if element != id::CONTENT_ENCODING {
            continue;
        }
        let mut kind = 0;
        let mut compression = None;
        for (element, value) in children(encoding) {
            match element {
                id::CONTENT_ENCODING_TYPE => kind = uint(value),
                id::CONTENT_COMPRESSION => compression = Some(value),
                _ => {}
            }
        }
        let Some(compression) = compression.filter(|_| kind == 0) else {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "Piste Matroska chiffrée"));
        };
        // Algorithme par défaut : zlib.
        let (mut algorithm, mut settings) = (0, Vec::new());
        for (element, value) in children(compression) {
            match element {
                id::CONTENT_COMP_ALGO => algorithm = uint(value),
                id::CONTENT_COMP_SETTINGS => settings = value.to_vec(),
                _ => {}
            }
        }
        if algorithm != COMP_HEADER_STRIPPING {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "Compression Matroska non prise en charge"));
        }
        strip = Some(settings);
    }
    Ok(strip)
}

fn read_track(entry: &[u8]) -> io::Result<Option<MatroskaTrack>> {
    let (mut number, mut kind, mut enabled) = (0, 0, true);
    let (mut codec_id, mut private) = (String::new(), &[][..]);
    let (mut codec_delay, mut seek_pre_roll) = (0, 0);
    let (mut rate, mut output_rate, mut channels, mut bit_depth) = (8000.0, 0.0, 1, 0);
    let mut encodings = None;
    for (element, value) in children(entry) {
        match element {
            id::TRACK_NUMBER => number = uint(value),
            id::TRACK_TYPE => kind = uint(value),
            id::FLAG_ENABLED => enabled = uint(value) != 0,
            id::CODEC_ID => codec_id = string(value),
            id::CODEC_PRIVATE => private = value,
            id::CODEC_DELAY => codec_delay = uint(value),
            id::SEEK_PRE_ROLL => seek_pre_roll = uint(value),
            id::CONTENT_ENCODINGS => encodings = Some(value),
            id::AUDIO => {
                for (element, value) in children(value) {
                    match element {
                        id::SAMPLING_FREQUENCY => rate = float(value),
                        id::OUTPUT_SAMPLING_FREQUENCY => output_rate = float(value),
                        id::CHANNELS => channels = uint(value),
                        id::BIT_DEPTH => bit_depth = uint(value),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if kind != TRACK_TYPE_AUDIO || !enabled || number == 0 {
        return Ok(None);
    }
    let to_rate = |rate: f64| if rate >= 1.0 && rate <= f64::from(u32::MAX) { rate.round() as u32 } else { 0 };
    let (sample_rate, output_rate) = (to_rate(rate), to_rate(output_rate));
    let channels = u16::try_from(channels).ok().filter(|&channels| channels > 0);
    let channels = channels.ok_or_else(|| invalid_data("Nombre de canaux Matroska invalide"))?;
    let header_strip = match encodings {
        Some(bytes) => read_content_encodings(bytes)?,
        None => None,
    };
    let codec = codec_config(&codec_id, private, sample_rate, output_rate, channels, bit_depth)?;
    Ok(Some(MatroskaTrack {
        number,
        codec_id,
        codec,
        // Fréquence de sortie (SBR) quand elle est annoncée.
        sample_rate: if output_rate > 0 { output_rate } else { sample_rate },
        channels,
        codec_delay,
        seek_pre_roll,
        header_strip,
    }))
}

/// Première piste audio active dont le codec est décodé, à défaut la première piste audio.
pub(crate) fn read_audio_track(tracks: &[u8]) -> io::Result<MatroskaTrack> {
    let mut fallback = None;
    let mut first_error = None;
    for (element, entry) in children(tracks) {
        if element != id::TRACK_ENTRY {
            continue;
        }
        match read_track(entry) {
            Ok(Some(track)) if track.codec != MatroskaCodec::Other => return Ok(track),
            Ok(Some(track)) => {
                fallback.get_or_insert(track);
            }
            Ok(None) => {}
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    match (fallback, first_error) {
        (Some(track), _) => Ok(track),
        (None, Some(error)) => Err(error),
        (None, None) => Err(invalid_data("Aucune piste audio Matroska")),
    }
}

#[cfg(test)]
#[path = "matroska_track_tests.rs"]
mod tests;
