//! Ce qu'un client sait décoder : un navigateur, une application, un lecteur réseau.
//!
//! [`open_stream_for`](super::open_stream_for) sert le fichier tel quel quand le client
//! le lit, et sinon le transcode dans le meilleur format qu'il accepte : FLAC (sans
//! perte), sinon WAVE (PCM), sinon AAC (avec perte).
//!
//! Une liste se lit depuis des noms courts (`"flac, alac, dsd"`, ce qu'une application
//! annonce) ou des types MIME (`"audio/x-flac"`, ce qu'un lecteur UPnP déclare) ; les
//! mots inconnus sont ignorés.

use crate::decoder::{AudioSpec, SampleFormat};
use crate::source::codec::AudioCodec;
use crate::source::format::AudioFileFormat;

use super::StreamFormat;

/// Un format qu'un client peut décoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ClientCodec {
    /// FLAC jusqu'à 24 bits.
    Flac,
    /// PCM en WAVE jusqu'à 24 bits.
    Wav,
    /// PCM en AIFF jusqu'à 24 bits.
    Aiff,
    Mp3,
    /// AAC en MP4 (`.m4a`).
    Aac,
    /// ALAC en MP4 (`.m4a`).
    Alac,
    /// Vorbis en Ogg.
    Vorbis,
    /// Opus en Ogg.
    Opus,
    /// DSD en DSF ou DFF.
    Dsd,
    WavPack,
    Ape,
    Wma,
}

impl ClientCodec {
    const ALL: [Self; 12] = [
        Self::Flac, Self::Wav, Self::Aiff, Self::Mp3, Self::Aac, Self::Alac,
        Self::Vorbis, Self::Opus, Self::Dsd, Self::WavPack, Self::Ape, Self::Wma,
    ];

    /// Depuis un nom court (`flac`, `m4a`…) ou un type MIME (`audio/x-flac`…).
    pub fn parse(word: &str) -> Option<Self> {
        let word = word.trim().to_ascii_lowercase();
        // Type MIME : la partie après `audio/`, sans `x-` ni paramètres.
        let word = word.strip_prefix("audio/").unwrap_or(&word);
        let word = word.split(';').next().unwrap_or("").trim();
        let word = word.strip_prefix("x-").unwrap_or(word);
        Some(match word {
            "flac" => Self::Flac,
            // `audio/L16` est du PCM brut (sans en-tête) : ce n'est pas du WAVE.
            "wav" | "wave" | "vnd.wave" => Self::Wav,
            "aiff" | "aif" => Self::Aiff,
            "mp3" | "mpeg" | "mpeg3" | "mp3-file" => Self::Mp3,
            "aac" | "m4a" | "mp4" | "aac-adts" => Self::Aac,
            "alac" => Self::Alac,
            "vorbis" | "ogg" => Self::Vorbis,
            "opus" => Self::Opus,
            "dsd" | "dsf" | "dff" | "dsdiff" => Self::Dsd,
            "wavpack" | "wv" => Self::WavPack,
            "ape" | "monkeys-audio" => Self::Ape,
            "wma" | "ms-wma" => Self::Wma,
            _ => return None,
        })
    }
}

/// Les formats qu'un client décode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientFormats {
    codecs: Vec<ClientCodec>,
}

impl ClientFormats {
    /// Ce qu'un navigateur courant lit sans aide : FLAC et WAVE jusqu'à 24 bits, MP3,
    /// AAC en MP4, Vorbis et Opus en Ogg.
    pub fn browser() -> Self {
        Self::of(&[ClientCodec::Flac, ClientCodec::Wav, ClientCodec::Mp3, ClientCodec::Aac, ClientCodec::Vorbis, ClientCodec::Opus])
    }

    /// Tous les formats : un client qui ne dit rien de ses limites (on essaie l'original).
    pub fn any() -> Self {
        Self::of(&ClientCodec::ALL)
    }

    pub fn of(codecs: &[ClientCodec]) -> Self {
        let mut codecs = codecs.to_vec();
        codecs.sort();
        codecs.dedup();
        Self { codecs }
    }

    /// Une liste de noms courts ou de types MIME, séparés par des virgules ou des espaces.
    /// `*` ou `audio/*` : tous les formats.
    pub fn parse(list: &str) -> Self {
        Self::from_words(list.split([',', ' ', '\t']).filter(|w| !w.is_empty()))
    }

    /// Depuis une suite de noms ou de types MIME (les `protocolInfo` d'un lecteur UPnP,
    /// réduits à leur type).
    pub fn from_words<'a>(words: impl IntoIterator<Item = &'a str>) -> Self {
        let mut codecs = Vec::new();
        for word in words {
            let word = word.trim();
            if word == "*" || word.eq_ignore_ascii_case("audio/*") {
                return Self::any();
            }
            codecs.extend(ClientCodec::parse(word));
        }
        Self::of(&codecs)
    }

    pub fn contains(&self, codec: ClientCodec) -> bool {
        self.codecs.binary_search(&codec).is_ok()
    }

    pub fn is_empty(&self) -> bool {
        self.codecs.is_empty()
    }

    pub fn codecs(&self) -> &[ClientCodec] {
        &self.codecs
    }

    /// Le client lit-il ce fichier tel quel ?
    pub fn plays(&self, format: AudioFileFormat, codec: AudioCodec, spec: AudioSpec) -> bool {
        let pcm_up_to_24 = matches!(spec.format, SampleFormat::Int { bits } if bits <= 24);
        let has = |c| self.contains(c);
        match format {
            AudioFileFormat::Flac => pcm_up_to_24 && has(ClientCodec::Flac),
            AudioFileFormat::Wave => pcm_up_to_24 && has(ClientCodec::Wav),
            AudioFileFormat::Aiff => pcm_up_to_24 && has(ClientCodec::Aiff),
            AudioFileFormat::MpegAudio => codec == AudioCodec::Mp3 && has(ClientCodec::Mp3),
            AudioFileFormat::Mpeg4 => match codec {
                AudioCodec::Aac => has(ClientCodec::Aac),
                AudioCodec::Alac => has(ClientCodec::Alac),
                _ => false,
            },
            AudioFileFormat::Ogg => match codec {
                AudioCodec::Vorbis => has(ClientCodec::Vorbis),
                AudioCodec::Opus => has(ClientCodec::Opus),
                _ => false,
            },
            AudioFileFormat::Dsf | AudioFileFormat::Dff => codec == AudioCodec::Dsd && has(ClientCodec::Dsd),
            AudioFileFormat::WavPack => has(ClientCodec::WavPack),
            AudioFileFormat::Ape => has(ClientCodec::Ape),
            AudioFileFormat::Asf => codec == AudioCodec::Wma && has(ClientCodec::Wma),
            _ => false,
        }
    }

    /// Le format de transcodage quand le client ne lit pas le fichier : FLAC, sinon
    /// WAVE, sinon AAC ; `None` s'il n'en lit aucun.
    pub fn transcode_target(&self) -> Option<StreamFormat> {
        if self.contains(ClientCodec::Flac) {
            Some(StreamFormat::Flac)
        } else if self.contains(ClientCodec::Wav) {
            Some(StreamFormat::Wav)
        } else if self.contains(ClientCodec::Aac) {
            Some(StreamFormat::Aac)
        } else {
            None
        }
    }
}

impl Default for ClientFormats {
    fn default() -> Self {
        Self::browser()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(format: SampleFormat) -> AudioSpec {
        AudioSpec { sample_rate: 44_100, channels: 2, format }
    }

    #[test]
    fn short_names_and_mime_types_are_understood() {
        let app = ClientFormats::parse("FLAC, alac dsd, inconnu");
        assert_eq!(app.codecs(), &[ClientCodec::Flac, ClientCodec::Alac, ClientCodec::Dsd]);

        let renderer = ClientFormats::from_words(["audio/x-flac", "audio/mpeg", "audio/L16;rate=44100", "audio/wav"]);
        assert_eq!(renderer.codecs(), &[ClientCodec::Flac, ClientCodec::Wav, ClientCodec::Mp3]);
        assert!(ClientFormats::from_words(["audio/L16;rate=44100"]).is_empty());

        assert_eq!(ClientFormats::parse("audio/*"), ClientFormats::any());
    }

    #[test]
    fn the_file_goes_as_is_only_when_the_client_decodes_it() {
        let int16 = spec(SampleFormat::Int { bits: 16 });
        let dsd = AudioSpec { sample_rate: 2_822_400, channels: 2, format: SampleFormat::Dsd };
        let app = ClientFormats::parse("flac,dsd");

        assert!(app.plays(AudioFileFormat::Flac, AudioCodec::Flac, int16));
        assert!(app.plays(AudioFileFormat::Dsf, AudioCodec::Dsd, dsd));
        assert!(!ClientFormats::browser().plays(AudioFileFormat::Dsf, AudioCodec::Dsd, dsd));
        assert!(!app.plays(AudioFileFormat::Mpeg4, AudioCodec::Alac, int16));
        // 32 bits : jamais tel quel.
        assert!(!app.plays(AudioFileFormat::Flac, AudioCodec::Flac, spec(SampleFormat::Int { bits: 32 })));
    }

    #[test]
    fn transcoding_prefers_lossless() {
        assert_eq!(ClientFormats::parse("mp3,flac").transcode_target(), Some(StreamFormat::Flac));
        assert_eq!(ClientFormats::parse("mp3,wav").transcode_target(), Some(StreamFormat::Wav));
        assert_eq!(ClientFormats::parse("mp3,aac").transcode_target(), Some(StreamFormat::Aac));
        assert_eq!(ClientFormats::parse("mp3").transcode_target(), None);
    }
}
