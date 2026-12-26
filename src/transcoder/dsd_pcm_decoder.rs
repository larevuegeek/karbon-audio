//! Décodeur DSD vu comme un décodeur PCM flottant : pour les sorties qui n'acceptent ni DSD
//! natif ni DoP. DSD → 352,8 kHz (table FIR) → fréquence visée (rééchantillonneur).

use super::dsd_to_pcm::DsdToPcm;
use crate::decoder::{AudioBlock, AudioDecoder, AudioPlanes, AudioSpec, SampleFormat};
use crate::resampler::{AudioResampler, ResamplerQuality};
use std::io;

pub struct DsdPcmDecoder {
    inner: Box<dyn AudioDecoder>,
    dsd_rate: u32,
    channels: usize,
    converter: DsdToPcm,
    resampler: AudioResampler,
    quality: ResamplerQuality,
    spec: AudioSpec,
    intermediate: Vec<Vec<f32>>,
    planes: Vec<Vec<f32>>,
    finished: bool,
}

impl DsdPcmDecoder {
    /// Le décodeur DSD d'origine (sa position est celle atteinte).
    pub fn into_inner(self) -> Box<dyn AudioDecoder> {
        self.inner
    }

    /// Filtres repartis de zéro (amorçage de quelques dixièmes de milliseconde), sans
    /// déplacer la source.
    pub(crate) fn reset(&mut self) -> io::Result<()> {
        self.converter = DsdToPcm::new(self.dsd_rate, self.channels)?;
        self.resampler = AudioResampler::with_quality(self.converter.output_rate(), self.spec.sample_rate, self.channels, self.quality);
        self.finished = false;
        Ok(())
    }

    /// Coefficients du premier filtre (passe-bas de Blackman, avant le rééchantillonneur).
    pub fn filter_taps(&self) -> u32 {
        self.converter.filter_taps()
    }

    /// `sample_rate` : fréquence PCM rendue (176 400 Hz conseillé pour du DSD64).
    pub fn new(inner: Box<dyn AudioDecoder>, sample_rate: u32) -> io::Result<Self> {
        Self::with_quality(inner, sample_rate, ResamplerQuality::Fast)
    }

    /// Même conversion, le passage de 352,8 kHz à `sample_rate` fait à la qualité voulue.
    pub fn with_quality(inner: Box<dyn AudioDecoder>, sample_rate: u32, quality: ResamplerQuality) -> io::Result<Self> {
        let source = inner.spec();
        if source.format != SampleFormat::Dsd {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Source DSD attendue"));
        }
        let channels = usize::from(source.channels);
        let converter = DsdToPcm::new(source.sample_rate, channels)?;
        let resampler = AudioResampler::with_quality(converter.output_rate(), sample_rate, channels, quality);
        Ok(Self {
            inner,
            dsd_rate: source.sample_rate,
            channels,
            converter,
            resampler,
            quality,
            spec: AudioSpec {
                sample_rate,
                channels: source.channels,
                format: SampleFormat::Float,
            },
            intermediate: vec![Vec::new(); channels],
            planes: vec![Vec::new(); channels],
            finished: false,
        })
    }
}

impl AudioDecoder for DsdPcmDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn total_frames(&self) -> Option<u64> {
        self.inner
            .total_frames()
            .map(|bits| bits * u64::from(self.spec.sample_rate) / u64::from(self.dsd_rate))
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        for plane in &mut self.planes {
            plane.clear();
        }
        while self.planes[0].is_empty() {
            if self.finished {
                return Ok(None);
            }
            match self.inner.next_block()? {
                Some(block) => {
                    let bytes = block.frames / 8;
                    let AudioPlanes::Dsd(source) = block.planes else {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, "Bloc DSD attendu"));
                    };
                    let inputs: Vec<&[u8]> = source.iter().map(|plane| &plane[..bytes]).collect();
                    for plane in &mut self.intermediate {
                        plane.clear();
                    }
                    self.converter.process(&inputs, &mut self.intermediate);
                    let inputs: Vec<&[f32]> = self.intermediate.iter().map(Vec::as_slice).collect();
                    self.resampler.process(&inputs, &mut self.planes);
                }
                None => {
                    self.resampler.flush(&mut self.planes);
                    self.finished = true;
                }
            }
        }
        Ok(Some(AudioBlock {
            spec: self.spec,
            frames: self.planes[0].len(),
            planes: AudioPlanes::Float(&self.planes),
        }))
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let bits = frame * u64::from(self.dsd_rate) / u64::from(self.spec.sample_rate);
        let reached = self.inner.seek(bits)?;
        self.reset()?;
        Ok(reached * u64::from(self.spec.sample_rate) / u64::from(self.dsd_rate))
    }
}
