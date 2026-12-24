//! Flux d'une piste pour une réponse HTTP : le fichier tel quel quand le client sait le
//! lire, transcodé en FLAC (ou WAVE) sinon, ou en AAC à débit choisi (réseau mobile). Le flux est un `Read + Send` avec son type
//! MIME et, pour un fichier servi tel quel, sa taille (requêtes `Range` possibles).
//! L'égaliseur peut être appliqué au flux transcodé (le DSD est alors converti en PCM avant).
//! Un client qui borne les canaux ([`ClientFormats::max_channels`]) ne reçoit jamais plus :
//! le multicanal est transcodé et réduit en stéréo (ITU-R BS.775), ou en mono.

use crate::analyser::read_audio_analysis_from;
use crate::decoder::{AudioBlock, AudioDecoder, AudioSpec, DecoderOptions, RangeDecoder, SampleFormat, TrackId, open_audio_track};
use crate::encoder::aac::supported_sample_rate;
use crate::dsp::{DownmixedDecoder, EqualizedDecoder, EqualizerSettings};
use crate::library::TrackRef;
use crate::source::codec::AudioCodec;
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use crate::source::mime_type;
use super::ClientFormats;
use crate::transcoder::{DsdPcmDecoder, TranscodeContainer, TranscodeOptions, Transcoder};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};

/// Forme du flux.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum StreamFormat {
    /// Le fichier tel quel si un navigateur le lit (FLAC et WAVE jusqu'à 24 bits, MP3,
    /// AAC en MP4, Vorbis et Opus en Ogg) dans les limites demandées, FLAC sinon.
    #[default]
    Auto,
    /// Le fichier tel quel, sans regarder son contenu ; refusé pour une piste d'image SACD
    /// ou une plage (feuille CUE).
    Original,
    Flac,
    Wav,
    /// AAC-LC (ADTS) avec perte, au débit de `StreamOptions::bitrate` : stéréo au plus,
    /// 48 kHz au plus. Pour écouter avec peu de débit.
    Aac,
}

/// Fréquence la plus haute d'un flux AAC servi en streaming.
const AAC_MAX_SAMPLE_RATE: u32 = 48_000;

#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct StreamOptions {
    pub format: StreamFormat,
    /// Fréquence maximale ; au-delà, rééchantillonné vers la plus haute de la même famille
    /// (176,4 kHz → 88,2 kHz sous une limite de 96 kHz).
    pub max_sample_rate: Option<u32>,
    /// Profondeur maximale des entiers transcodés (16 pour économiser le débit).
    pub max_bits: Option<u8>,
    /// Position de départ en secondes (lecture reprise côté client) ; un fichier servi tel
    /// quel commence toujours au début (le client utilise alors `Range`), donc en `Auto`,
    /// un départ non nul impose le transcodage.
    pub start_seconds: f64,
    /// Égaliseur appliqué au flux ; actif (non neutre), il impose le transcodage en `Auto`.
    pub equalizer: Option<EqualizerSettings>,
    /// Débit d'un flux `Aac`, en bits par seconde ; `None` : 160 kbit/s en stéréo.
    pub bitrate: Option<u32>,
}

enum Body {
    File(File),
    Transcoded(Box<Transcoder>),
}

/// Flux prêt à être envoyé ; lu par blocs (`Read`), depuis un thread bloquant d'un
/// serveur asynchrone.
pub struct AudioStream {
    body: Body,
    mime_type: &'static str,
    content_length: Option<u64>,
    spec: AudioSpec,
    duration_seconds: Option<f64>,
}

impl AudioStream {
    /// En-tête `Content-Type`.
    pub fn mime_type(&self) -> &'static str {
        self.mime_type
    }

    /// En-tête `Content-Length` : taille du fichier servi tel quel, `None` pour un flux
    /// transcodé (envoyé par morceaux).
    pub fn content_length(&self) -> Option<u64> {
        self.content_length
    }

    pub fn is_transcoded(&self) -> bool {
        matches!(self.body, Body::Transcoded(_))
    }

    /// Forme du signal envoyé (après transcodage) ; DSD pour un fichier DSD servi tel quel.
    pub fn spec(&self) -> AudioSpec {
        self.spec
    }

    /// Durée restante, si elle est connue.
    pub fn duration_seconds(&self) -> Option<f64> {
        self.duration_seconds
    }

    /// Fichier servi tel quel, pour une requête `Range` : se placer au début de la plage
    /// puis lire sa longueur (`Read::take`).
    pub fn seek_bytes(&mut self, offset: u64) -> io::Result<()> {
        match &mut self.body {
            Body::File(file) => file.seek(SeekFrom::Start(offset)).map(drop),
            Body::Transcoded(_) => Err(io::Error::new(io::ErrorKind::Unsupported, "Flux transcodé : pas d'accès par plage d'octets")),
        }
    }
}

impl Read for AudioStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match &mut self.body {
            Body::File(file) => file.read(buffer),
            Body::Transcoded(transcoder) => transcoder.read(buffer),
        }
    }
}

/// Ouvre le flux d'une piste (un chemin, une fiche de bibliothèque, une piste de SACD).
pub fn open_stream(track: impl Into<TrackRef>, options: &StreamOptions) -> io::Result<AudioStream> {
    open_stream_for(track, options, &ClientFormats::browser())
}

/// Comme [`open_stream`], pour un client qui a dit ce qu'il décode : en `Auto`, le
/// fichier part tel quel s'il le lit, sinon transcodé dans le meilleur format qu'il
/// accepte ([`ClientFormats::transcode_target`] : FLAC, WAVE, puis AAC). Aucun format
/// commun : `ErrorKind::Unsupported`. Plus de canaux que le client n'en accepte : réduit
/// en stéréo (en mono pour une limite d'un canal), quel que soit le format transcodé.
pub fn open_stream_for(track: impl Into<TrackRef>, options: &StreamOptions, client: &ClientFormats) -> io::Result<AudioStream> {
    let TrackRef { path, track, range } = track.into();
    let mut file = File::open(&path)?;
    let file_size = file.metadata()?.len();
    // Une partie du fichier : jamais le fichier entier.
    let whole = track == TrackId::WHOLE && range.is_none();
    if options.format == StreamFormat::Original && !whole {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Piste d'image SACD ou plage d'un fichier : seul un flux transcodé peut la servir"));
    }
    let equalizer = options.equalizer.as_ref().filter(|settings| !settings.is_neutral());
    if let Some(settings) = equalizer {
        settings.validate()?;
    }
    let analysis = read_audio_analysis_from(&mut file)?;
    let format = match analysis.format {
        AudioFormatResult::Detected(format) | AudioFormatResult::Candidate(format) => format,
        _ => AudioFileFormat::Unknown,
    };
    file.seek(SeekFrom::Start(0))?;
    let mut decoder = open_audio_track(&path, track, DecoderOptions::default())?;
    if let Some(range) = range {
        decoder = Box::new(RangeDecoder::new(decoder, range)?);
    }
    let spec = decoder.spec();
    let duration = |frames: Option<u64>, rate: u32| frames.filter(|_| rate > 0).map(|frames| frames as f64 / f64::from(rate));

    // Canaux de sortie quand la source en a plus que le client n'en accepte.
    let fold_to = client.max_channels().filter(|&max| spec.channels > max).map(|max| max.min(2));
    let original = match options.format {
        StreamFormat::Original => true,
        StreamFormat::Auto => {
            whole
                && equalizer.is_none()
                && options.start_seconds <= 0.0
                && client.plays(format, analysis.codec, spec)
                && options.max_sample_rate.is_none_or(|max| spec.sample_rate <= max)
                && options.max_bits.is_none_or(|max| matches!(spec.format, SampleFormat::Int { bits } if bits <= max) || spec.format == SampleFormat::Float)
        }
        StreamFormat::Flac | StreamFormat::Wav | StreamFormat::Aac => false,
    };
    if original {
        return Ok(AudioStream {
            body: Body::File(file),
            mime_type: mime_type(format, analysis.codec),
            content_length: Some(file_size),
            spec,
            duration_seconds: duration(decoder.total_frames(), spec.sample_rate),
        });
    }
    drop(file);

    if options.start_seconds > 0.0 {
        let frame = (options.start_seconds * f64::from(spec.sample_rate)) as u64;
        let start = decoder.seek_near(frame)?;
        decoder = Box::new(StartedAt { inner: decoder, start });
    }
    let target = match options.format {
        StreamFormat::Auto => client.transcode_target().ok_or_else(|| {
            io::Error::new(io::ErrorKind::Unsupported, "Aucun format que le client sache lire")
        })?,
        other => other,
    };
    let mut rate = if target == StreamFormat::Aac {
        aac_rate(spec, options.max_sample_rate)
    } else {
        target_rate(spec, options.max_sample_rate)
    };
    if (equalizer.is_some() || fold_to.is_some()) && spec.format == SampleFormat::Dsd {
        // Le DSD est converti ici plutôt que dans le transcodeur : égaliseur et réduction
        // de canaux agissent sur du PCM.
        decoder = Box::new(DsdPcmDecoder::new(decoder, rate.unwrap_or(dsd_pcm_rate(spec)))?);
        rate = None;
    }
    if let Some(channels) = fold_to {
        // Avant l'égaliseur : deux canaux à filtrer au lieu de six.
        decoder = Box::new(DownmixedDecoder::new(decoder, channels)?);
    }
    if let Some(settings) = equalizer {
        decoder = Box::new(EqualizedDecoder::new(decoder, settings)?);
    }
    let container = match target {
        StreamFormat::Wav => TranscodeContainer::Wav,
        StreamFormat::Aac => TranscodeContainer::Aac,
        _ => TranscodeContainer::Flac,
    };
    let mut transcode = TranscodeOptions::new(container);
    transcode.sample_rate = rate;
    transcode.bitrate = options.bitrate;
    let source_bits = match spec.format {
        SampleFormat::Int { bits } => bits,
        _ => 24,
    };
    // Les navigateurs ne lisent pas le FLAC 32 bits : 24 au plus.
    transcode.bits = Some(source_bits.min(24).min(options.max_bits.unwrap_or(24)).max(8));
    let remaining = decoder.total_frames();
    let remaining_rate = decoder.spec().sample_rate;
    let transcoder = Transcoder::new(decoder, transcode)?;
    let format = if container.is_lossy() { SampleFormat::Float } else { SampleFormat::Int { bits: transcoder.bits() } };
    let output = AudioSpec { sample_rate: transcoder.sample_rate(), channels: transcoder.output_channels(), format };
    Ok(AudioStream {
        body: Body::Transcoded(Box::new(transcoder)),
        mime_type: container.mime_type(),
        content_length: None,
        spec: output,
        duration_seconds: duration(remaining, remaining_rate),
    })
}

/// Fichier qu'un navigateur courant lit sans aide.
pub fn browser_playable(format: AudioFileFormat, codec: AudioCodec, spec: AudioSpec) -> bool {
    ClientFormats::browser().plays(format, codec, spec)
}

/// Fréquence PCM d'un flux DSD transcodé : 88,2 kHz pour le DSD64, 176,4 kHz au-delà
/// (DSD128, DSD256…), qui garde l'ultrason que porte un DSD plus fin.
fn dsd_pcm_rate(spec: AudioSpec) -> u32 {
    if spec.sample_rate > 3_072_000 { 176_400 } else { 88_200 }
}

/// Fréquence de sortie : celle de la source ([`dsd_pcm_rate`] pour le DSD), ou la plus haute de sa
/// famille (44,1 ou 48 kHz × 2ⁿ) sous la limite.
pub(super) fn target_rate(spec: AudioSpec, max: Option<u32>) -> Option<u32> {
    let source = if spec.format == SampleFormat::Dsd { dsd_pcm_rate(spec) } else { spec.sample_rate };
    let Some(max) = max else {
        return (spec.format == SampleFormat::Dsd).then_some(source);
    };
    if source <= max {
        return (spec.format == SampleFormat::Dsd).then_some(source);
    }
    let base = if source % 44_100 == 0 { 44_100 } else { 48_000 };
    let mut rate = base;
    while rate * 2 <= max {
        rate *= 2;
    }
    Some(if rate <= max { rate } else { max })
}

/// Fréquence d'un flux AAC : celle de la source si l'AAC la porte et qu'elle respecte les
/// limites (48 kHz, et `max`), sinon 44,1 ou 48 kHz selon sa famille (ou la limite).
pub(super) fn aac_rate(spec: AudioSpec, max: Option<u32>) -> Option<u32> {
    let limit = max.map_or(AAC_MAX_SAMPLE_RATE, |max| max.min(AAC_MAX_SAMPLE_RATE));
    let source = if spec.format == SampleFormat::Dsd { dsd_pcm_rate(spec) } else { spec.sample_rate };
    if spec.format != SampleFormat::Dsd && source <= limit && supported_sample_rate(source) {
        return None;
    }
    let family = if source % 44_100 == 0 || source % 11_025 == 0 { 44_100 } else { 48_000 };
    let mut rate = family.min(limit);
    // Une limite basse (22,05 kHz…) : la fréquence AAC la plus haute qui la respecte.
    while !supported_sample_rate(rate) {
        rate -= 1;
    }
    Some(rate)
}

/// Décodeur dont le début est déplacé à `start` : durée et positions comptées depuis là
/// (en-tête FLAC juste pour un flux repris en cours).
struct StartedAt {
    inner: Box<dyn AudioDecoder>,
    start: u64,
}

impl AudioDecoder for StartedAt {
    fn spec(&self) -> AudioSpec {
        self.inner.spec()
    }

    fn total_frames(&self) -> Option<u64> {
        self.inner.total_frames().map(|total| total.saturating_sub(self.start))
    }

    fn estimated_total_frames(&self) -> Option<u64> {
        self.inner.estimated_total_frames().map(|total| total.saturating_sub(self.start))
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        self.inner.next_block()
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        Ok(self.inner.seek(frame + self.start)?.saturating_sub(self.start))
    }

    fn seek_near(&mut self, frame: u64) -> io::Result<u64> {
        Ok(self.inner.seek_near(frame + self.start)?.saturating_sub(self.start))
    }
}
