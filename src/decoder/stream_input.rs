//! Sources lues au fil de l'eau plutôt que depuis un fichier complet : radio en direct, ou
//! fichier encore en téléchargement.
//!
//! Le lecteur de l'application rend les octets à mesure qu'ils arrivent (une lecture attend
//! la suite si besoin). De notre côté : petites lectures, jamais la fin du fichier lue
//! d'avance (tags de fin, durée d'un Ogg, index ADTS), et la longueur seulement si elle est
//! annoncée. Un flux MP3 ou ADTS pris en cours de route se resynchronise sur la trame suivante.

use super::aac::RawAacDecoder;
use super::flac::FlacDecoder;
use super::mpeg_audio::MpegAudioDecoder;
use super::ogg::open_ogg_stream_decoder;
use super::audio_decoder_factory::open_analysed_decoder;
use super::{AudioBlock, AudioDecoder, AudioSpec, DecoderOptions, ReadSeek};
use crate::source::codec::AudioCodec;
use std::io::{self, Read, Seek, SeekFrom};

/// Taille d'une lecture en flux : de quoi démarrer vite sur une radio à bas débit.
pub(crate) const STREAM_READ: usize = 4 << 10;

/// Nature du flux.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    /// Sans fin (radio) : ni durée, ni déplacement.
    Live,
    /// Fichier en cours d'arrivée ; `len` : sa taille finale, si elle est annoncée.
    Progressive { len: Option<u64> },
}

/// Format annoncé par le serveur (Content-Type, extension) : indispensable pour un flux MP3
/// ou ADTS pris en cours de route, qu'aucun en-tête ne permet de reconnaître.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputFormat {
    Mp3,
    /// AAC en trames ADTS.
    Aac,
    /// Ogg Vorbis, Opus, FLAC ou Speex.
    Ogg,
    Flac,
}

impl InputFormat {
    /// D'après un type MIME (`audio/mpeg`, `audio/aacp`, `application/ogg`…).
    pub fn from_mime(mime: &str) -> Option<Self> {
        let mime = mime.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
        Some(match mime.as_str() {
            "audio/mpeg" | "audio/mp3" | "audio/mpeg3" | "audio/x-mpeg" => Self::Mp3,
            "audio/aac" | "audio/aacp" | "audio/x-aac" | "audio/adts" => Self::Aac,
            "audio/ogg" | "application/ogg" | "audio/opus" | "audio/vorbis" => Self::Ogg,
            "audio/flac" | "audio/x-flac" => Self::Flac,
            _ => return None,
        })
    }
}

/// Source fournie par l'application.
pub struct StreamInput {
    /// Lecture bloquante jusqu'à l'arrivée des octets ; `Ok(0)` seulement à la vraie fin.
    /// Le retour en arrière doit rester possible sur ce qui vient d'être lu (en-têtes).
    pub reader: Box<dyn ReadSeek>,
    pub kind: StreamKind,
    /// `None` : reconnu sur ses premiers octets (le flux doit alors commencer au début).
    pub format: Option<InputFormat>,
}

/// Ouvre un décodeur sur un flux. En direct, la durée n'est jamais annoncée et un
/// déplacement est refusé (`Unsupported`).
pub fn open_stream_decoder(input: StreamInput, options: DecoderOptions) -> io::Result<Box<dyn AudioDecoder>> {
    open_stream_decoder_with_codec(input, options).map(|(decoder, _)| decoder)
}

/// Même ouverture, avec le codec quand il est connu (un Ogg peut porter plusieurs codecs).
pub(crate) fn open_stream_decoder_with_codec(input: StreamInput, options: DecoderOptions) -> io::Result<(Box<dyn AudioDecoder>, Option<AudioCodec>)> {
    let len = match input.kind {
        StreamKind::Live => None,
        StreamKind::Progressive { len } => len,
    };
    let mut source: Box<dyn ReadSeek> = Box::new(StreamSource { inner: input.reader, len, position: 0 });
    let format = match input.format {
        Some(format) => Some(format),
        None => sniff(&mut source)?,
    };
    let (decoder, codec): (Box<dyn AudioDecoder>, Option<AudioCodec>) = match format {
        Some(InputFormat::Mp3) => (Box::new(MpegAudioDecoder::from_stream(source, options)?), Some(AudioCodec::Mp3)),
        Some(InputFormat::Aac) => (Box::new(RawAacDecoder::from_stream(source)?), Some(AudioCodec::Aac)),
        Some(InputFormat::Ogg) => (open_ogg_stream_decoder(source, options, input.kind == StreamKind::Live)?, None),
        Some(InputFormat::Flac) => (Box::new(FlacDecoder::from_stream(source)?), Some(AudioCodec::Flac)),
        // Fichier progressif d'un autre format (MP4, WAV, DSF…) : le choix habituel, la
        // longueur annoncée tenant lieu de taille du fichier.
        None => {
            let (decoder, codec) = open_analysed_decoder(source, options)?;
            (decoder, Some(codec))
        }
    };
    let decoder: Box<dyn AudioDecoder> = match input.kind {
        StreamKind::Live => Box::new(LiveDecoder(decoder)),
        StreamKind::Progressive { .. } => decoder,
    };
    Ok((decoder, codec))
}

/// Format de flux reconnu sur les premiers octets (tags ID3v2 sautés), puis retour au début.
fn sniff(source: &mut Box<dyn ReadSeek>) -> io::Result<Option<InputFormat>> {
    let mut head = Vec::with_capacity(16);
    (&mut *source).take(16).read_to_end(&mut head)?;
    let skip = crate::tags::id3_detector::initial_id3_len(&head).unwrap_or(0) as u64;
    source.seek(SeekFrom::Start(skip))?;
    let mut bytes = Vec::with_capacity(4);
    (&mut *source).take(4).read_to_end(&mut bytes)?;
    source.seek(SeekFrom::Start(0))?;
    Ok(match bytes.as_slice() {
        [b'O', b'g', b'g', b'S'] => Some(InputFormat::Ogg),
        [b'f', b'L', b'a', b'C'] => Some(InputFormat::Flac),
        // ADTS : synchronisation sur 12 bits, couche 0.
        [0xFF, second, ..] if second & 0xF6 == 0xF0 => Some(InputFormat::Aac),
        // MPEG Audio : synchronisation sur 11 bits, couche non nulle.
        [0xFF, second, ..] if second & 0xE0 == 0xE0 && second & 0x06 != 0 => Some(InputFormat::Mp3),
        _ => None,
    })
}

/// Enveloppe de la source :
/// - `seek(End)` répond par la longueur annoncée sans rien lire, ou par une longueur
///   illimitée en direct (les lecteurs ne lisent jamais la fin d'un flux) ;
/// - un saut en avant que la source refuse (octets pas encore reçus) se fait en lisant.
struct StreamSource {
    inner: Box<dyn ReadSeek>,
    len: Option<u64>,
    /// Position dans le flux.
    position: u64,
}

impl StreamSource {
    fn seek_to(&mut self, target: u64) -> io::Result<u64> {
        match self.inner.seek(SeekFrom::Start(target)) {
            Ok(reached) => {
                self.position = reached;
                Ok(reached)
            }
            Err(_) if target > self.position => {
                let skipped = io::copy(&mut (&mut self.inner).take(target - self.position), &mut io::sink())?;
                self.position += skipped;
                Ok(self.position)
            }
            Err(error) => Err(error),
        }
    }
}

impl Read for StreamSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buf)?;
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for StreamSource {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::End(0) => return Ok(self.len.unwrap_or(u64::MAX)),
            SeekFrom::End(delta) => self.len.and_then(|len| len.checked_add_signed(delta)),
            SeekFrom::Start(target) => Some(target),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
        };
        match target {
            Some(target) => self.seek_to(target),
            None => Err(io::Error::new(io::ErrorKind::Unsupported, "Flux de longueur inconnue")),
        }
    }
}

/// Décodeur d'un flux en direct : pas de durée, pas de déplacement.
struct LiveDecoder(Box<dyn AudioDecoder>);

impl AudioDecoder for LiveDecoder {
    fn spec(&self) -> AudioSpec {
        self.0.spec()
    }

    fn total_frames(&self) -> Option<u64> {
        None
    }

    fn estimated_total_frames(&self) -> Option<u64> {
        None
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        self.0.next_block()
    }

    fn seek(&mut self, _frame: u64) -> io::Result<u64> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "Flux en direct : déplacement impossible"))
    }

    fn take_stream_tags(&mut self) -> Option<crate::tags::Tags> {
        self.0.take_stream_tags()
    }
}

#[cfg(test)]
#[path = "stream_input_tests.rs"]
mod tests;
