//! Source d'une piste : ouverture (préchargée en mémoire si elle tient dans le budget),
//! puis chaîne de traitement propre à la piste — DSD converti en PCM si la sortie ne
//! l'accepte pas, rééchantillonnage, gain ReplayGain. Une chaîne neutre laisse passer les
//! échantillons intacts (entiers d'un FLAC, bit-perfect) ; sinon tout passe en flottant.

use super::play_queue::QueueItemId;
use super::sample_chunk::{SampleChunk, TrackInfo};
use crate::decoder::{AudioDecoder, AudioPlanes, AudioSpec, DecoderOptions, SampleFormat, StreamInput, StreamKind, TrackId, open_audio_decoder, open_audio_decoder_from, open_audio_track, open_stream_decoder};
use crate::resampler::{AudioResampler, ResamplerQuality};
use crate::tags::{Tags, read_tags, read_tags_from, read_track_tags};
use crate::transcoder::DsdPcmDecoder;
use std::fs;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Sources fournies par l'application : pour un chemin qu'elle reconnaît (radio en cours,
/// fichier encore en téléchargement), le flux à lire à la place du fichier ; `None` : lu
/// depuis le disque comme d'habitude.
pub type SourceProvider = Arc<dyn Fn(&Path) -> Option<io::Result<StreamInput>> + Send + Sync>;

/// Piste ouverte, pas encore jouée.
pub(super) struct PreparedTrack {
    pub path: PathBuf,
    pub decoder: Box<dyn AudioDecoder>,
    pub tags: Tags,
    /// Octets gardés en mémoire (0 : lue depuis le disque).
    pub preloaded: u64,
    /// Flux en direct : pas de déplacement, une reprise rouvre le flux.
    pub live: bool,
}

/// Ouvre une piste ; si elle tient dans `preload_budget`, le fichier entier est lu en
/// mémoire d'abord (le décodage ne touche alors plus le disque ni le réseau). Une piste
/// d'image SACD se lit toujours depuis le disque (l'image fait plusieurs gigaoctets).
pub(super) fn prepare_track(path: &Path, track: TrackId, preload_budget: u64, sources: Option<&SourceProvider>) -> io::Result<PreparedTrack> {
    let with_path = |error: io::Error| io::Error::new(error.kind(), format!("{} : {error}", path.display()));
    if track != TrackId::WHOLE {
        let decoder = open_audio_track(path, track, DecoderOptions::default()).map_err(with_path)?;
        let tags = read_track_tags(path, track).unwrap_or_default();
        return Ok(PreparedTrack { path: path.to_path_buf(), decoder, tags, preloaded: 0, live: false });
    }
    // Flux de l'application : ni préchargement ni tags (la fin n'est pas encore arrivée).
    if let Some(input) = sources.and_then(|provider| provider(path)) {
        let input = input.map_err(with_path)?;
        let live = input.kind == StreamKind::Live;
        let decoder = open_stream_decoder(input, DecoderOptions::default()).map_err(with_path)?;
        return Ok(PreparedTrack { path: path.to_path_buf(), decoder, tags: Tags::default(), preloaded: 0, live });
    }
    let size = fs::metadata(path).map_err(with_path)?.len();
    if preload_budget > 0 && size <= preload_budget {
        let bytes = fs::read(path).map_err(with_path)?;
        let tags = read_tags_from(Cursor::new(bytes.as_slice())).unwrap_or_default();
        let decoder = open_audio_decoder_from(Box::new(Cursor::new(bytes)), DecoderOptions::default()).map_err(with_path)?;
        return Ok(PreparedTrack { path: path.to_path_buf(), decoder, tags, preloaded: size, live: false });
    }
    let decoder = open_audio_decoder(path, DecoderOptions::default()).map_err(with_path)?;
    let tags = read_tags(path).unwrap_or_default();
    Ok(PreparedTrack { path: path.to_path_buf(), decoder, tags, preloaded: 0, live: false })
}

/// Conversions imposées par la sortie, apprises à l'ouverture du périphérique.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct OutputPlan {
    /// Fréquence que la sortie accepte (rééchantillonnage vers elle).
    pub rate: Option<u32>,
    /// DSD refusé : converti en PCM à cette fréquence.
    pub dsd_pcm_rate: Option<u32>,
    /// Multicanal refusé : réduit en stéréo (ITU-R BS.775).
    pub stereo: bool,
}

impl OutputPlan {
    /// Ce plan, complété par ce qu'un plan précédent imposait déjà (une sortie peut
    /// refuser le multicanal, puis la fréquence obtenue).
    pub(super) fn merged(self, previous: OutputPlan) -> OutputPlan {
        OutputPlan {
            rate: self.rate.or(previous.rate),
            dsd_pcm_rate: self.dsd_pcm_rate.or(previous.dsd_pcm_rate),
            stereo: self.stereo || previous.stereo,
        }
    }
}

/// Décodeur de la piste, enveloppé d'une conversion DSD → PCM si la sortie l'impose
/// (gardé à part pour être rendu tel quel).
enum SourceDecoder {
    Plain(Box<dyn AudioDecoder>),
    DsdPcm(Box<DsdPcmDecoder>),
}

impl SourceDecoder {
    fn get(&mut self) -> &mut dyn AudioDecoder {
        match self {
            SourceDecoder::Plain(decoder) => decoder.as_mut(),
            SourceDecoder::DsdPcm(decoder) => decoder.as_mut(),
        }
    }

    fn into_inner(self) -> Box<dyn AudioDecoder> {
        match self {
            SourceDecoder::Plain(decoder) => decoder,
            SourceDecoder::DsdPcm(decoder) => decoder.into_inner(),
        }
    }
}

pub(super) struct TrackSource {
    pub info: Arc<TrackInfo>,
    decoder: SourceDecoder,
    /// Tags et octets préchargés de la piste ouverte (rendus avec le décodeur).
    tags: Tags,
    preloaded: u64,
    /// Gain linéaire (absent : 1).
    gain: Option<f32>,
    resampler: Option<AudioResampler>,
    quality: ResamplerQuality,
    /// Format produit par le décodeur (avant traitement).
    source: AudioSpec,
    scratch: Vec<Vec<f32>>,
    resampled: Vec<Vec<f32>>,
    /// Coefficients de la réduction stéréo (vide : canaux conservés).
    downmix: Vec<(f32, f32)>,
    mixed: [Vec<f32>; 2],
    finished: bool,
}

impl TrackSource {
    /// `gain_db` : ReplayGain (et préampli) ; `fixed_rate` : fréquence de sortie imposée ;
    /// `force_float` : traitement flottant même neutre (fondu enchaîné).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        id: u64,
        item: QueueItemId,
        prepared: PreparedTrack,
        plan: OutputPlan,
        fixed_rate: Option<u32>,
        gain_db: Option<f32>,
        quality: ResamplerQuality,
        force_float: bool,
    ) -> io::Result<Self> {
        let original = prepared.decoder;
        let stereo = plan.stereo && original.spec().channels > 2;
        let mut decoder = SourceDecoder::Plain(original);
        if let SourceDecoder::Plain(inner) = &decoder
            && inner.spec().format == SampleFormat::Dsd
        {
            // La réduction stéréo se fait en PCM : un DSD multicanal y passe d'abord
            let family = if inner.spec().sample_rate.is_multiple_of(352_800) { 176_400 } else { 192_000 };
            if let Some(rate) = plan.dsd_pcm_rate.or(fixed_rate).or(stereo.then_some(family)) {
                decoder = SourceDecoder::DsdPcm(Box::new(DsdPcmDecoder::new(decoder.into_inner(), rate)?));
            }
        }
        let source = decoder.get().spec();
        let pcm = source.format != SampleFormat::Dsd;
        let target_rate = plan.rate.or(fixed_rate).filter(|_| pcm).unwrap_or(source.sample_rate);
        let channels = usize::from(source.channels);
        let downmix = if stereo && pcm { crate::dsp::stereo_coefficients(channels) } else { Vec::new() };
        let out_channels = if downmix.is_empty() { source.channels } else { 2 };
        let resampler = (target_rate != source.sample_rate).then(|| AudioResampler::with_quality(source.sample_rate, target_rate, usize::from(out_channels), quality));
        let gain = gain_db.filter(|db| pcm && db.abs() > 1e-4).map(|db| 10f32.powf(db / 20.0));
        let gain = if force_float && pcm { Some(gain.unwrap_or(1.0)) } else { gain };
        let processed = gain.is_some() || resampler.is_some() || !downmix.is_empty();
        let spec = if processed { AudioSpec { sample_rate: target_rate, channels: out_channels, format: SampleFormat::Float } } else { source };
        let total_frames = decoder.get().total_frames().map(|frames| frames * u64::from(target_rate) / u64::from(source.sample_rate.max(1)));
        Ok(Self {
            info: Arc::new(TrackInfo { id, item, path: prepared.path, spec, total_frames, live: prepared.live }),
            decoder,
            tags: prepared.tags,
            preloaded: prepared.preloaded,
            gain,
            resampler,
            quality,
            source,
            scratch: vec![Vec::new(); channels],
            resampled: vec![Vec::new(); usize::from(out_channels)],
            downmix,
            mixed: [Vec::new(), Vec::new()],
            finished: false,
        })
    }

    /// Octets de la piste gardés en mémoire.
    pub(super) fn preloaded(&self) -> u64 {
        self.preloaded
    }

    /// La piste ouverte, rendue pour une nouvelle source (déplacement, reprise) : ni
    /// réouverture ni relecture du fichier. Le décodeur reste là où il en était.
    pub(super) fn into_prepared(self) -> PreparedTrack {
        PreparedTrack { path: self.info.path.clone(), decoder: self.decoder.into_inner(), tags: self.tags, preloaded: self.preloaded, live: self.info.live }
    }

    /// Se place à la trame `frame` (trames jouées) ; renvoie la position atteinte.
    pub(super) fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let (played, source) = (u64::from(self.info.spec.sample_rate), u64::from(self.source.sample_rate.max(1)));
        let reached = self.decoder.get().seek_near(frame * source / played.max(1))?;
        if let Some(resampler) = &self.resampler {
            self.resampler = Some(AudioResampler::with_quality(resampler.input_rate(), resampler.output_rate(), self.resampled.len(), self.quality));
        }
        self.finished = false;
        Ok(reached * played / source)
    }

    /// Décode un bloc et l'ajoute à `chunk` (préparé pour cette piste). Faux en fin de piste.
    pub(super) fn fill(&mut self, chunk: &mut SampleChunk) -> io::Result<bool> {
        if self.finished {
            return Ok(false);
        }
        let processed = self.gain.is_some() || self.resampler.is_some() || !self.downmix.is_empty();
        let Some(block) = self.decoder.get().next_block()? else {
            self.finished = true;
            if let Some(resampler) = &mut self.resampler {
                self.resampled.iter_mut().for_each(Vec::clear);
                resampler.flush(&mut self.resampled);
                chunk.append_float(&self.resampled);
            }
            return Ok(false);
        };
        if !processed {
            chunk.append(&block);
            return Ok(true);
        }
        // Flottants normalisés, gain, puis rééchantillonnage.
        let gain = self.gain.unwrap_or(1.0);
        for (channel, plane) in self.scratch.iter_mut().enumerate() {
            plane.clear();
            match block.planes {
                AudioPlanes::Int(planes) => {
                    let bits = match block.spec.format {
                        SampleFormat::Int { bits } => bits,
                        _ => 32,
                    };
                    let scale = gain / (1u64 << (bits - 1)) as f32;
                    plane.extend(planes[channel][..block.frames].iter().map(|&sample| sample as f32 * scale));
                }
                AudioPlanes::Float(planes) => plane.extend(planes[channel][..block.frames].iter().map(|&sample| sample * gain)),
                AudioPlanes::Dsd(_) => {}
            }
        }
        // Multicanal sur une sortie stéréo : réduction BS.775 avant le rééchantillonnage
        if !self.downmix.is_empty() {
            crate::dsp::downmix_stereo(&self.scratch, block.frames, &self.downmix, &mut self.mixed);
        }
        let planes: &[Vec<f32>] = if self.downmix.is_empty() { &self.scratch } else { &self.mixed };
        match &mut self.resampler {
            Some(resampler) => {
                self.resampled.iter_mut().for_each(Vec::clear);
                let input: Vec<&[f32]> = planes.iter().map(Vec::as_slice).collect();
                resampler.process(&input, &mut self.resampled);
                chunk.append_float(&self.resampled);
            }
            None => chunk.append_float(planes),
        }
        Ok(true)
    }
}

/// Gain ReplayGain d'une piste (dB, préampli compris) ; `album` : gain d'album voulu.
pub(super) fn replay_gain_db(tags: &Tags, album: bool, settings: &super::ReplayGainSettings) -> Option<f32> {
    let values = tags.replay_gain();
    let (gain, peak) = if album {
        (values.album_gain.or(values.track_gain), values.album_peak.or(values.track_peak))
    } else {
        (values.track_gain, values.track_peak)
    };
    let mut db = gain.unwrap_or(settings.fallback_db) + settings.preamp_db;
    if settings.prevent_clipping
        && let Some(peak) = peak.filter(|peak| *peak > 0.0)
    {
        // Crête × gain ≤ 1.
        db = db.min(-20.0 * peak.log10());
    }
    Some(db)
}
