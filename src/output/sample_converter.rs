//! Conversion d'un bloc planaire (un tampon par canal) vers le flux entrelacé attendu par le
//! périphérique, en une seule passe et sans allocation.
//!
//! Principe pour les entiers : l'échantillon est d'abord aligné à gauche dans un `i32`
//! (`s << (32 - bits)`), puis on garde les octets de poids fort dont le conteneur a besoin.
//! Élargir (16 → 24 ou 32 bits) ajoute des zéros : la valeur est intacte (bit-perfect).
//! Rétrécir (24 → 16) tronque, sans dither : réservé aux replis.
//!
//! Flottants vers entiers : arrondi au plus proche, précédé sur demande d'un dither TPDF
//! (somme de deux bruits uniformes, ±1 LSB) pour les cibles de 24 bits ou moins.

use super::audio_output::{HardwareFormat, HardwareSample, output_unsupported};
use super::dop_encoder::DopEncoder;
use crate::decoder::{AudioBlock, AudioPlanes, AudioSpec, SampleFormat};
use std::io;

pub struct SampleConverter {
    source: AudioSpec,
    target: HardwareSample,
    channels: usize,
    dop: Option<DopEncoder>,
    /// État du générateur de dither ; `None` : arrondi simple.
    dither: Option<std::cell::Cell<u32>>,
}

impl SampleConverter {
    pub fn new(source: AudioSpec, format: &HardwareFormat) -> io::Result<Self> {
        if source.channels != format.channels {
            return Err(output_unsupported(format!(
                "Nombre de canaux différent entre la source ({}) et la sortie ({}) : le mixage n'est pas fait ici",
                source.channels, format.channels
            )));
        }
        let dop = match (source.format, format.dop) {
            (SampleFormat::Dsd, true) => Some(DopEncoder::new(usize::from(source.channels), format.sample)?),
            (SampleFormat::Dsd, false) => {
                return Err(output_unsupported(
                    "Flux DSD sans DoP : convertir d'abord le DSD en PCM",
                ));
            }
            (_, true) => return Err(output_unsupported("DoP demandé pour une source qui n'est pas en DSD")),
            _ => None,
        };
        Ok(Self { source, target: format.sample, channels: usize::from(source.channels), dop, dither: None })
    }

    pub fn set_dither(&mut self, enabled: bool) {
        self.dither = enabled.then(|| std::cell::Cell::new(0x9E37_79B9));
    }

    /// Taille d'une trame de sortie en octets.
    pub fn frame_bytes(&self) -> usize {
        self.target.bytes() * self.channels
    }

    /// Convertit les trames du bloc à partir de `offset` (trames source) dans `out`, autant
    /// qu'il peut en contenir. Renvoie `(trames source consommées, trames écrites dans out)`.
    pub fn convert(
        &mut self,
        block: &AudioBlock<'_>,
        offset: usize,
        out: &mut [u8],
    ) -> io::Result<(usize, usize)> {
        // Entiers et flottants peuvent alterner (volume logiciel) ; fréquence, canaux et
        // nature DSD doivent rester ceux de l'ouverture.
        let dsd = |spec: &AudioSpec| spec.format == SampleFormat::Dsd;
        if block.spec.sample_rate != self.source.sample_rate || block.spec.channels != self.source.channels || dsd(&block.spec) != dsd(&self.source) {
            return Err(output_unsupported(
                "Le format du bloc a changé en cours de flux : rouvrir la sortie",
            ));
        }
        if offset >= block.frames {
            return Ok((0, 0));
        }
        if let Some(dop) = &mut self.dop {
            return dop.encode(block, offset, out);
        }
        let frames = (block.frames - offset).min(out.len() / self.frame_bytes());
        let out = &mut out[..frames * self.frame_bytes()];
        match block.planes {
            AudioPlanes::Int(planes) => {
                let bits = match block.spec.format {
                    SampleFormat::Int { bits } if (1..=32).contains(&bits) => bits,
                    _ => return Err(output_unsupported("Profondeur entière invalide (1 à 32 bits)")),
                };
                write_int(planes, block.frames, self.channels, offset, frames, bits, self.target, out)?;
            }
            AudioPlanes::Float(planes) => {
                write_float(planes, block.frames, self.channels, offset, frames, self.target, self.dither.as_ref(), out)?;
            }
            AudioPlanes::Dsd(_) => return Err(output_unsupported("DSD reçu sans encodeur DoP")),
        }
        Ok((frames, frames))
    }

    /// Remplit `out` de silence numérique (motif DSD 0x69 en DoP).
    pub fn silence(&mut self, out: &mut [u8]) {
        match &mut self.dop {
            Some(dop) => dop.silence(out),
            None => out.fill(0),
        }
    }

    /// Oublie l'état entre deux blocs (octet DSD en attente) après un déplacement.
    pub fn reset(&mut self) {
        if let Some(dop) = &mut self.dop {
            dop.reset();
        }
    }
}

/// Recopie chaque canal à sa place dans les trames entrelacées. `encode` transforme un
/// échantillon en ses `N` octets de sortie ; monomorphisé, il est inliné dans la boucle.
fn interleave<T: Copy, const N: usize>(
    planes: &[Vec<T>],
    block_frames: usize,
    channels: usize,
    offset: usize,
    frames: usize,
    out: &mut [u8],
    encode: impl Fn(T) -> [u8; N],
) -> io::Result<()> {
    let stride = N * channels;
    for channel in 0..channels {
        let plane = planes
            .get(channel)
            .and_then(|plane| plane.get(..block_frames))
            .and_then(|plane| plane.get(offset..offset + frames))
            .ok_or_else(|| output_unsupported("Bloc incomplet : canal ou trames manquants"))?;
        let lane = out.get_mut(channel * N..).unwrap_or_default();
        for (bytes, &sample) in lane.chunks_mut(stride).zip(plane) {
            bytes[..N].copy_from_slice(&encode(sample));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_int(
    planes: &[Vec<i32>],
    block_frames: usize,
    channels: usize,
    offset: usize,
    frames: usize,
    bits: u8,
    target: HardwareSample,
    out: &mut [u8],
) -> io::Result<()> {
    let shift = 32 - u32::from(bits);
    // Aligné à gauche : la valeur pleine échelle devient ±2^31, quel que soit `bits`.
    let left = move |sample: i32| sample.wrapping_shl(shift);
    match target {
        HardwareSample::S16Le => interleave(planes, block_frames, channels, offset, frames, out, |s| {
            ((left(s) >> 16) as i16).to_le_bytes()
        }),
        HardwareSample::S24Packed => interleave(planes, block_frames, channels, offset, frames, out, |s| {
            let [_, low, mid, high] = left(s).to_le_bytes();
            [low, mid, high]
        }),
        HardwareSample::S24In32Low => interleave(planes, block_frames, channels, offset, frames, out, |s| {
            (left(s) >> 8).to_le_bytes()
        }),
        HardwareSample::S32Le => interleave(planes, block_frames, channels, offset, frames, out, |s| {
            left(s).to_le_bytes()
        }),
        // Exact jusqu'à 24 bits : la mantisse d'un f32 en contient 24, et diviser par 2^31 est exact.
        HardwareSample::F32Le => interleave(planes, block_frames, channels, offset, frames, out, |s| {
            (left(s) as f32 * (1.0 / 2_147_483_648.0)).to_le_bytes()
        }),
    }
}

/// Bruit TPDF dans [-1, 1[ LSB (xorshift32 : suffisant pour un dither, sans dépendance).
fn tpdf(state: &std::cell::Cell<u32>) -> f64 {
    let uniform = || {
        let mut value = state.get();
        value ^= value << 13;
        value ^= value >> 17;
        value ^= value << 5;
        state.set(value);
        f64::from(value >> 8) * (1.0 / 16_777_216.0) - 0.5
    };
    uniform() + uniform()
}

#[allow(clippy::too_many_arguments)]
fn write_float(
    planes: &[Vec<f32>],
    block_frames: usize,
    channels: usize,
    offset: usize,
    frames: usize,
    target: HardwareSample,
    dither: Option<&std::cell::Cell<u32>>,
    out: &mut [u8],
) -> io::Result<()> {
    // Arrondi au plus proche (après dither éventuel) puis écrêtage : un flottant hors de
    // [-1, 1] sature au lieu de boucler.
    let quantize = |sample: f32, full_scale: f64| -> i32 {
        let noise = match dither {
            Some(state) if full_scale <= 8_388_608.0 => tpdf(state),
            _ => 0.0,
        };
        (f64::from(sample) * full_scale + noise).round().clamp(-full_scale, full_scale - 1.0) as i32
    };
    match target {
        HardwareSample::S16Le => interleave(planes, block_frames, channels, offset, frames, out, |s| {
            (quantize(s, 32_768.0) as i16).to_le_bytes()
        }),
        HardwareSample::S24Packed => interleave(planes, block_frames, channels, offset, frames, out, |s| {
            let [low, mid, high, _] = quantize(s, 8_388_608.0).to_le_bytes();
            [low, mid, high]
        }),
        HardwareSample::S24In32Low => interleave(planes, block_frames, channels, offset, frames, out, |s| {
            quantize(s, 8_388_608.0).to_le_bytes()
        }),
        HardwareSample::S32Le => interleave(planes, block_frames, channels, offset, frames, out, |s| {
            quantize(s, 2_147_483_648.0).to_le_bytes()
        }),
        HardwareSample::F32Le => interleave(planes, block_frames, channels, offset, frames, out, |s| {
            s.to_le_bytes()
        }),
    }
}

#[cfg(test)]
#[path = "sample_converter_tests.rs"]
mod tests;
