//! Écriture RIFF/WAVE PCM : en-tête puis échantillons entrelacés little-endian.
//! WAVE_FORMAT_EXTENSIBLE au-delà de 2 canaux ou de 16 bits, comme le recommande Microsoft.

/// Codage des échantillons écrits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WavSampleFormat {
    /// Entier signé de `bits` bits (8 : non signé, convention WAVE), conteneur arrondi à l'octet.
    Int { bits: u8 },
    Float32,
}

impl WavSampleFormat {
    pub fn container_bytes(self) -> u16 {
        match self {
            Self::Int { bits } => u16::from(bits).div_ceil(8),
            Self::Float32 => 4,
        }
    }
}

/// En-tête WAVE. `data_len` inconnu (flux réseau) : tailles à 0xFFFFFFFF, lues jusqu'à la fin.
pub fn wav_header(sample_rate: u32, channels: u16, format: WavSampleFormat, data_len: Option<u64>) -> Vec<u8> {
    let bytes = format.container_bytes();
    let align = channels * bytes;
    let extensible = channels > 2 || bytes > 2;
    let fmt_len: u32 = if extensible { 40 } else { 16 };
    let data_size = data_len.map_or(u32::MAX, |len| u32::try_from(len).unwrap_or(u32::MAX));
    let riff_size = data_len.map_or(u32::MAX, |len| {
        u32::try_from(len + 4 + 8 + u64::from(fmt_len) + 8).unwrap_or(u32::MAX)
    });

    let mut header = Vec::with_capacity(68);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&riff_size.to_le_bytes());
    header.extend_from_slice(b"WAVE");
    header.extend_from_slice(b"fmt ");
    header.extend_from_slice(&fmt_len.to_le_bytes());
    let code: u16 = match format {
        WavSampleFormat::Int { .. } => 1,
        WavSampleFormat::Float32 => 3,
    };
    header.extend_from_slice(&(if extensible { 0xFFFE } else { code }).to_le_bytes());
    header.extend_from_slice(&channels.to_le_bytes());
    header.extend_from_slice(&sample_rate.to_le_bytes());
    header.extend_from_slice(&(sample_rate * u32::from(align)).to_le_bytes());
    header.extend_from_slice(&align.to_le_bytes());
    header.extend_from_slice(&(bytes * 8).to_le_bytes());
    if extensible {
        let valid_bits = match format {
            WavSampleFormat::Int { bits } => u16::from(bits),
            WavSampleFormat::Float32 => 32,
        };
        header.extend_from_slice(&22u16.to_le_bytes());
        header.extend_from_slice(&valid_bits.to_le_bytes());
        header.extend_from_slice(&channel_mask(channels).to_le_bytes());
        // GUID KSDATAFORMAT_SUBTYPE_PCM / IEEE_FLOAT : code puis suffixe commun.
        header.extend_from_slice(&u32::from(code).to_le_bytes());
        header.extend_from_slice(&[0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71]);
    }
    header.extend_from_slice(b"data");
    header.extend_from_slice(&data_size.to_le_bytes());
    header
}

/// Disposition des haut-parleurs usuelle selon le nombre de canaux (ordre WAVE / FLAC).
fn channel_mask(channels: u16) -> u32 {
    match channels {
        1 => 0x4,
        2 => 0x3,
        3 => 0x7,
        4 => 0x33,
        5 => 0x37,
        6 => 0x3F,
        7 => 0x70F,
        8 => 0x63F,
        _ => 0,
    }
}

/// Entrelace des plans entiers (alignés à droite sur `bits`) en octets little-endian.
pub fn write_wav_int(planes: &[&[i32]], bits: u8, output: &mut Vec<u8>) {
    let frames = planes.first().map_or(0, |plane| plane.len());
    let width = usize::from(bits).div_ceil(8);
    // Dans le conteneur, l'échantillon est aligné à gauche (bits utiles en poids fort).
    let shift = width as u32 * 8 - u32::from(bits);
    output.reserve(frames * planes.len() * width);
    for frame in 0..frames {
        for plane in planes {
            let value = plane[frame] << shift;
            if width == 1 {
                // WAVE 8 bits : non signé, 128 = silence.
                output.push((value as u8) ^ 0x80);
            } else {
                output.extend_from_slice(&value.to_le_bytes()[..width]);
            }
        }
    }
}

pub fn write_wav_float(planes: &[&[f32]], output: &mut Vec<u8>) {
    let frames = planes.first().map_or(0, |plane| plane.len());
    output.reserve(frames * planes.len() * 4);
    for frame in 0..frames {
        for plane in planes {
            output.extend_from_slice(&plane[frame].to_le_bytes());
        }
    }
}
