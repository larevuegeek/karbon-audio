//! Source d'une piste : ouverture (préchargée en mémoire si elle tient dans le budget),
//! puis chaîne de traitement propre à la piste — DSD converti en PCM si la sortie ne
//! l'accepte pas, rééchantillonnage, gain ReplayGain. Une chaîne neutre laisse passer les
//! échantillons intacts (entiers d'un FLAC, bit-perfect) ; sinon tout passe en flottant.

use super::network_file::{NetworkFile, is_network_path};
use super::play_queue::QueueItemId;
use super::sample_chunk::{SampleChunk, TrackInfo};
use super::stream_head::read_head_tags;
use super::PlaybackChain;
use crate::decoder::open_analysed_decoder;
use crate::output::OutputFallback;
use crate::decoder::stream_input::open_stream_decoder_with_codec;
use crate::decoder::{AudioDecoder, AudioPlanes, AudioSpec, DecoderOptions, RangeDecoder, SampleFormat, StreamInput, StreamKind, TrackId, TrackRange, open_audio_track};
use crate::source::codec::AudioCodec;
use crate::resampler::{AudioResampler, ResamplerQuality};
use crate::tags::{Tags, read_tags, read_tags_from, read_track_tags};
use crate::transcoder::{DsdPcmDecoder, DsdStereoRemodulator};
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
    /// Encore en route vers la mémoire : une erreur de lecture reste possible.
    pub loading: bool,
    /// Flux en direct : pas de déplacement, une reprise rouvre le flux.
    pub live: bool,
    pub codec: Option<AudioCodec>,
}

/// Ouvre une piste ; si elle tient dans `preload_budget`, le fichier entier est lu en
/// mémoire d'abord (le décodage ne touche alors plus le disque ni le réseau). Une piste
/// d'image SACD ou une plage (feuille CUE) se lit toujours depuis le disque : le fichier
/// porte tout l'album. Un fichier du réseau qui tient dans `network_budget` est chargé en
/// mémoire pendant qu'on le lit.
pub(super) fn prepare_track(path: &Path, track: TrackId, range: Option<TrackRange>, preload_budget: u64, network_budget: u64, sources: Option<&SourceProvider>) -> io::Result<PreparedTrack> {
    let with_path = |error: io::Error| io::Error::new(error.kind(), format!("{} : {error}", path.display()));
    let bounded = |decoder: Box<dyn AudioDecoder>| -> io::Result<Box<dyn AudioDecoder>> {
        match range {
            Some(range) => Ok(Box::new(RangeDecoder::new(decoder, range).map_err(with_path)?)),
            None => Ok(decoder),
        }
    };
    if track != TrackId::WHOLE {
        let decoder = bounded(open_audio_track(path, track, DecoderOptions::default()).map_err(with_path)?)?;
        let tags = read_track_tags(path, track).unwrap_or_default();
        return Ok(PreparedTrack { path: path.to_path_buf(), decoder, tags, preloaded: 0, loading: false, live: false, codec: None });
    }
    // Flux de l'application : pas de préchargement (la fin n'est pas encore arrivée) ; les
    // tags d'un morceau sont lus sur sa tête, ceux d'une radio n'existent pas.
    if let Some(input) = sources.and_then(|provider| provider(path)) {
        let mut input = input.map_err(with_path)?;
        let live = input.kind == StreamKind::Live;
        let tags = if live {
            Tags::default()
        } else {
            let (tags, reader) = read_head_tags(input.reader).map_err(with_path)?;
            input.reader = reader;
            tags
        };
        let (decoder, codec) = open_stream_decoder_with_codec(input, DecoderOptions::default()).map_err(with_path)?;
        let decoder = if live { decoder } else { bounded(decoder)? };
        return Ok(PreparedTrack { path: path.to_path_buf(), decoder, tags, preloaded: 0, loading: false, live, codec });
    }
    let size = fs::metadata(path).map_err(with_path)?.len();
    if range.is_none() && preload_budget > 0 && size <= preload_budget {
        let bytes = fs::read(path).map_err(with_path)?;
        let tags = read_tags_from(Cursor::new(bytes.as_slice())).unwrap_or_default();
        let (decoder, codec) = open_analysed_decoder(Box::new(Cursor::new(bytes)), DecoderOptions::default()).map_err(with_path)?;
        return Ok(PreparedTrack { path: path.to_path_buf(), decoder, tags, preloaded: size, loading: false, live: false, codec: Some(codec) });
    }
    if range.is_none() && size <= network_budget && is_network_path(path) {
        let file = NetworkFile::open(path, size).map_err(with_path)?;
        let (decoder, codec) = open_analysed_decoder(Box::new(file), DecoderOptions::default()).map_err(with_path)?;
        let tags = read_tags(path).unwrap_or_default();
        return Ok(PreparedTrack { path: path.to_path_buf(), decoder, tags, preloaded: size, loading: true, live: false, codec: Some(codec) });
    }
    let file = fs::File::open(path).map_err(with_path)?;
    let (decoder, codec) = open_analysed_decoder(Box::new(file), DecoderOptions::default()).map_err(with_path)?;
    let decoder = bounded(decoder)?;
    let tags = read_tags(path).unwrap_or_default();
    Ok(PreparedTrack { path: path.to_path_buf(), decoder, tags, preloaded: 0, loading: false, live: false, codec: Some(codec) })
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
    /// DSD multicanal refusé : recodé en DSD stéréo (PCM réduit si le DSD est refusé aussi).
    pub remodulate: bool,
    /// Nombre de canaux refusé : complété jusqu'à celui-ci (mono dupliqué, silence).
    pub channels: Option<u16>,
    /// Raison de la première conversion imposée.
    pub fallback: Option<OutputFallback>,
}

impl OutputPlan {
    /// Ce plan, complété par ce qu'un plan précédent imposait déjà (une sortie peut
    /// refuser le multicanal, puis la fréquence obtenue).
    pub(super) fn merged(self, previous: OutputPlan) -> OutputPlan {
        OutputPlan {
            rate: self.rate.or(previous.rate),
            dsd_pcm_rate: self.dsd_pcm_rate.or(previous.dsd_pcm_rate),
            stereo: self.stereo || previous.stereo,
            remodulate: self.remodulate || previous.remodulate,
            channels: self.channels.or(previous.channels),
            fallback: previous.fallback.or(self.fallback),
        }
    }
}

/// Décodeur de la piste, enveloppé d'une conversion DSD → PCM si la sortie l'impose
/// (gardé à part pour être rendu tel quel).
enum SourceDecoder {
    Plain(Box<dyn AudioDecoder>),
    DsdPcm(Box<DsdPcmDecoder>),
    Remodulated(Box<DsdStereoRemodulator>),
}

impl SourceDecoder {
    fn get(&mut self) -> &mut dyn AudioDecoder {
        match self {
            SourceDecoder::Plain(decoder) => decoder.as_mut(),
            SourceDecoder::DsdPcm(decoder) => decoder.as_mut(),
            SourceDecoder::Remodulated(decoder) => decoder.as_mut(),
        }
    }

    fn into_inner(self) -> Box<dyn AudioDecoder> {
        match self {
            SourceDecoder::Plain(decoder) => decoder,
            SourceDecoder::DsdPcm(decoder) => decoder.into_inner(),
            SourceDecoder::Remodulated(decoder) => decoder.into_inner(),
        }
    }
}

pub(super) struct TrackSource {
    pub info: Arc<TrackInfo>,
    decoder: SourceDecoder,
    /// Tags et octets préchargés de la piste ouverte (rendus avec le décodeur).
    tags: Tags,
    preloaded: u64,
    loading: bool,
    /// Gain linéaire (absent : 1).
    gain: Option<f32>,
    resampler: Option<AudioResampler>,
    quality: ResamplerQuality,
    /// Format produit par le décodeur (avant traitement).
    source: AudioSpec,
    /// Trames lues du décodeur depuis le début ou le dernier déplacement (trames source).
    decoded: u64,
    scratch: Vec<Vec<f32>>,
    resampled: Vec<Vec<f32>>,
    /// Coefficients de la réduction stéréo (vide : canaux conservés).
    downmix: Vec<(f32, f32)>,
    /// Canal source de chaque canal joué, `None` : silence (vide : canaux tels quels).
    expand: Vec<Option<usize>>,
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
        let decoded = original.spec();
        let dsd = decoded.format == SampleFormat::Dsd;
        // DSD recodé en stéréo refusé à son tour : PCM réduit depuis la source
        let stereo = (plan.stereo || (plan.remodulate && dsd)) && decoded.channels > 2;
        let remodulate = plan.remodulate && stereo && dsd && plan.dsd_pcm_rate.or(fixed_rate).is_none();
        let mut decoder = SourceDecoder::Plain(original);
        if remodulate {
            decoder = SourceDecoder::Remodulated(Box::new(DsdStereoRemodulator::with_quality(decoder.into_inner(), quality)?));
        } else if dsd {
            // La réduction stéréo se fait en PCM : un DSD multicanal y passe d'abord
            let family = if decoded.sample_rate.is_multiple_of(352_800) { 176_400 } else { 192_000 };
            if let Some(rate) = plan.dsd_pcm_rate.or(fixed_rate).or(stereo.then_some(family)) {
                decoder = SourceDecoder::DsdPcm(Box::new(DsdPcmDecoder::with_quality(decoder.into_inner(), rate, quality)?));
            }
        }
        let source = decoder.get().spec();
        let pcm = source.format != SampleFormat::Dsd;
        let target_rate = plan.rate.or(fixed_rate).filter(|_| pcm).unwrap_or(source.sample_rate);
        let channels = usize::from(source.channels);
        let downmix = if stereo && pcm { crate::dsp::stereo_coefficients(channels) } else { Vec::new() };
        let mixed_channels = if downmix.is_empty() { source.channels } else { 2 };
        let expanded = plan.channels.filter(|&target| pcm && target > mixed_channels);
        let expand = expanded.map(|target| expanded_layout(mixed_channels, target)).unwrap_or_default();
        let out_channels = expanded.unwrap_or(mixed_channels);
        let resampler = (target_rate != source.sample_rate).then(|| AudioResampler::with_quality(source.sample_rate, target_rate, usize::from(mixed_channels), quality));
        let gain = gain_db.filter(|db| pcm && db.abs() > 1e-4).map(|db| 10f32.powf(db / 20.0));
        let gain = if force_float && pcm { Some(gain.unwrap_or(1.0)) } else { gain };
        let processed = gain.is_some() || resampler.is_some() || !downmix.is_empty();
        let spec = if processed {
            AudioSpec { sample_rate: target_rate, channels: out_channels, format: SampleFormat::Float }
        } else {
            AudioSpec { channels: out_channels, ..source }
        };
        let to_played = |frames: u64| frames * u64::from(target_rate) / u64::from(source.sample_rate.max(1));
        let total_frames = decoder.get().total_frames().map(to_played);
        let estimated_frames = decoder.get().estimated_total_frames().map(to_played);
        let chain = PlaybackChain {
            codec: prepared.codec,
            decoded,
            dsd_to_pcm: matches!(decoder, SourceDecoder::DsdPcm(_)).then_some(source.sample_rate),
            dsd_filter_taps: match &decoder {
                SourceDecoder::DsdPcm(converted) => Some(converted.filter_taps()),
                _ => None,
            },
            downmixed: !downmix.is_empty() || remodulate,
            dsd_remodulated: remodulate,
            expanded_to: expanded,
            resampled_from: resampler.is_some().then_some(source.sample_rate),
            replay_gain_db: gain_db.filter(|_| gain.is_some_and(|gain| gain != 1.0)),
            fallback: plan.fallback,
        };
        Ok(Self {
            info: Arc::new(TrackInfo { id, item, path: prepared.path, spec, total_frames, estimated_frames, chain, live: prepared.live }),
            decoder,
            tags: prepared.tags,
            preloaded: prepared.preloaded,
            loading: prepared.loading,
            gain,
            resampler,
            quality,
            source,
            decoded: 0,
            scratch: vec![Vec::new(); channels],
            resampled: vec![Vec::new(); usize::from(mixed_channels)],
            downmix,
            expand,
            mixed: [Vec::new(), Vec::new()],
            finished: false,
        })
    }

    /// Octets de la piste gardés en mémoire.
    pub(super) fn preloaded(&self) -> u64 {
        self.preloaded
    }

    /// Lue depuis le disque ou le réseau : une erreur peut n'être que passagère.
    pub(super) fn reads_storage(&self) -> bool {
        self.preloaded == 0 || self.loading
    }

    /// La piste ouverte, rendue pour une nouvelle source (déplacement, reprise) : ni
    /// réouverture ni relecture du fichier. Le décodeur reste là où il en était.
    pub(super) fn into_prepared(self) -> PreparedTrack {
        PreparedTrack { path: self.info.path.clone(), decoder: self.decoder.into_inner(), tags: self.tags, preloaded: self.preloaded, loading: self.loading, live: self.info.live, codec: self.info.chain.codec }
    }

    /// Reprend sur la piste rouverte après une erreur de lecture, juste après la dernière
    /// trame lue : la chaîne de traitement (rééchantillonneur compris) continue sans heurt.
    pub(super) fn reopen(&mut self, prepared: PreparedTrack) -> io::Result<()> {
        let mut decoder = SourceDecoder::Plain(prepared.decoder);
        match &self.decoder {
            SourceDecoder::DsdPcm(current) => {
                let rate = current.spec().sample_rate;
                decoder = SourceDecoder::DsdPcm(Box::new(DsdPcmDecoder::with_quality(decoder.into_inner(), rate, self.quality)?));
            }
            SourceDecoder::Remodulated(_) => decoder = SourceDecoder::Remodulated(Box::new(DsdStereoRemodulator::with_quality(decoder.into_inner(), self.quality)?)),
            SourceDecoder::Plain(_) => {}
        }
        if decoder.get().spec() != self.source {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "La piste rouverte n'a plus le même format"));
        }
        decoder.get().seek(self.decoded)?;
        self.decoder = decoder;
        self.tags = prepared.tags;
        self.preloaded = prepared.preloaded;
        self.loading = prepared.loading;
        self.finished = false;
        Ok(())
    }

    /// Se place à la trame `frame` (trames jouées) ; renvoie la position atteinte.
    pub(super) fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let (played, source) = (u64::from(self.info.spec.sample_rate), u64::from(self.source.sample_rate.max(1)));
        let reached = self.decoder.get().seek_near(frame * source / played.max(1))?;
        self.decoded = reached;
        if let Some(resampler) = &self.resampler {
            self.resampler = Some(AudioResampler::with_quality(resampler.input_rate(), resampler.output_rate(), self.resampled.len(), self.quality));
        }
        self.finished = false;
        Ok(reached * played / source)
    }

    /// Décode un bloc et l'ajoute à `chunk` (préparé pour cette piste). Faux en fin de piste.
    /// Des tags du flux qui changent sont attachés au bloc.
    pub(super) fn fill(&mut self, chunk: &mut SampleChunk) -> io::Result<bool> {
        let more = self.fill_block(chunk)?;
        if let Some(tags) = self.decoder.get().take_stream_tags() {
            chunk.tags = Some(Arc::new(tags));
        }
        Ok(more)
    }

    fn fill_block(&mut self, chunk: &mut SampleChunk) -> io::Result<bool> {
        if self.finished {
            return Ok(false);
        }
        let processed = self.gain.is_some() || self.resampler.is_some() || !self.downmix.is_empty();
        let Some(block) = self.decoder.get().next_block()? else {
            self.finished = true;
            if let Some(resampler) = &mut self.resampler {
                self.resampled.iter_mut().for_each(Vec::clear);
                resampler.flush(&mut self.resampled);
                chunk.append_float(&self.resampled, &self.expand);
            }
            return Ok(false);
        };
        self.decoded += block.frames as u64;
        if !processed {
            chunk.append(&block, &self.expand);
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
                chunk.append_float(&self.resampled, &self.expand);
            }
            None => chunk.append_float(planes, &self.expand),
        }
        Ok(true)
    }
}

/// Canal source de chacun des `target` canaux joués : le mono va sur les deux premiers,
/// les autres canaux restent à leur place ; le reste est du silence.
pub(super) fn expanded_layout(channels: u16, target: u16) -> Vec<Option<usize>> {
    (0..usize::from(target))
        .map(|channel| match channels {
            1 => (channel < 2).then_some(0),
            _ => (channel < usize::from(channels)).then_some(channel),
        })
        .collect()
}

/// Gain le plus faible et le plus fort appliqués (×0,01 et ×4) : un tag aberrant ne fait
/// ni taire ni exploser le son.
const GAIN_RANGE_DB: (f32, f32) = (-40.0, 12.0);

/// Gain ReplayGain d'une piste en dB ; `album` : gain d'album voulu. Le gain manquant est
/// remplacé par l'autre (album ↔ piste) ; sans aucun des deux, `fallback_db` seul, sans
/// préampli.
pub(super) fn replay_gain_db(tags: &Tags, album: bool, settings: &super::ReplayGainSettings) -> Option<f32> {
    let values = tags.replay_gain();
    let (track, album_values) = ((values.track_gain, values.track_peak), (values.album_gain, values.album_peak));
    let (wanted, other) = if album { (album_values, track) } else { (track, album_values) };
    let (gain, peak) = match (wanted.0, other.0) {
        (Some(gain), _) => (gain, wanted.1.or(other.1)),
        (None, Some(gain)) => (gain, other.1),
        (None, None) => return Some(settings.fallback_db.clamp(GAIN_RANGE_DB.0, GAIN_RANGE_DB.1)),
    };
    let mut db = gain + settings.preamp_db;
    if settings.prevent_clipping
        && let Some(peak) = peak
    {
        // Crête × gain ≤ 1.
        db = db.min(-20.0 * peak.log10());
    }
    Some(db.clamp(GAIN_RANGE_DB.0, GAIN_RANGE_DB.1))
}
