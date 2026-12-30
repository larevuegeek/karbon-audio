//! Choix du décodeur d'après la sonde : le contenu décide, jamais l'extension.

use super::aac::RawAacDecoder;
use super::ac3::Ac3Decoder;
use super::amr::AmrDecoder;
use super::ape::ApeDecoder;
use super::dsd::DsdDecoder;
use super::dst::DstDecoder;
#[cfg(feature = "dts")]
use super::dts::DtsDecoder;
use super::flac::FlacDecoder;
use super::matroska::MatroskaDecoder;
use super::mpeg4::Mpeg4Decoder;
use super::mpeg_audio::MpegAudioDecoder;
use super::musepack::MusepackDecoder;
use super::ogg::open_ogg_decoder;
use super::adpcm::AdpcmDecoder;
use super::pcm::PcmDecoder;
use super::sacd::SacdDecoder;
use super::tta::TtaDecoder;
use super::wavpack::WavPackDecoder;
#[cfg(feature = "wma")]
use super::wma::WmaDecoder;
use super::{AudioDecoder, DecoderOptions, ReadSeek, unsupported};
use crate::analyser::read_audio_analysis_from;
use crate::source::codec::AudioCodec;
use crate::source::format::aiff::read_aiff_layout;
use crate::source::format::dff::{read_dff_dst_layout, read_dff_layout};
use crate::source::format::dsf::read_dsf_layout;
use crate::source::format::au::read_au_layout;
use crate::source::format::caf::{read_caf_layout, read_caf_track};
use crate::source::format::mpeg4::Mpeg4Reader;
use crate::source::format::w64::read_w64_layout;
use crate::source::format::wave::read_wave_layout;
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use std::fs::File;
use std::io::{self, Seek, SeekFrom};
use std::path::Path;

/// Décodeurs fournis par le crate karbon-audio-lgpl (LGPL), désactivés à la compilation.
#[cfg(not(feature = "dts"))]
pub(crate) const DTS_DISABLED: &str = "Décodage DTS désactivé : feature `dts` de karbon-audio (crate karbon-audio-lgpl, LGPL)";
#[cfg(not(feature = "wma"))]
const WMA_DISABLED: &str = "Décodage WMA désactivé : feature `wma` de karbon-audio (crate karbon-audio-lgpl, LGPL)";

pub fn open_audio_decoder(
    path: impl AsRef<Path>,
    options: DecoderOptions,
) -> io::Result<Box<dyn AudioDecoder>> {
    open_audio_decoder_from(Box::new(File::open(path)?), options)
}

/// Même choix depuis une source quelconque (fichier, partage réseau, tampon en mémoire).
pub fn open_audio_decoder_from(
    source: Box<dyn ReadSeek>,
    options: DecoderOptions,
) -> io::Result<Box<dyn AudioDecoder>> {
    open_analysed_decoder(source, options).map(|(decoder, _)| decoder)
}

/// Décodeur et codec reconnu à l'analyse de l'en-tête.
pub(crate) fn open_analysed_decoder(
    mut source: Box<dyn ReadSeek>,
    options: DecoderOptions,
) -> io::Result<(Box<dyn AudioDecoder>, AudioCodec)> {
    let analysis = read_audio_analysis_from(&mut source)?;
    source.seek(SeekFrom::Start(0))?;
    let format = match analysis.format {
        AudioFormatResult::Detected(format) | AudioFormatResult::Candidate(format) => format,
        _ => return Err(unsupported("Format audio non reconnu")),
    };
    let codec = analysis.codec;
    let decoder: io::Result<Box<dyn AudioDecoder>> = match (format, codec) {
        (AudioFileFormat::RawFlac, AudioCodec::Flac) => Ok(Box::new(FlacDecoder::from_raw_frames(source)?)),
        (AudioFileFormat::Ape, AudioCodec::Ape) => Ok(Box::new(ApeDecoder::from_source(source)?)),
        (AudioFileFormat::WavPack, AudioCodec::WavPack) => Ok(Box::new(WavPackDecoder::from_source(source)?)),
        (AudioFileFormat::Amr, AudioCodec::AmrNb | AudioCodec::AmrWb) => Ok(Box::new(AmrDecoder::from_source(source)?)),
        (AudioFileFormat::Tta, AudioCodec::Tta) => Ok(Box::new(TtaDecoder::from_source(source)?)),
        (AudioFileFormat::SacdIso, AudioCodec::Dst | AudioCodec::Dsd) => Ok(Box::new(SacdDecoder::from_source(source)?)),
        (AudioFileFormat::Musepack, AudioCodec::Musepack) => Ok(Box::new(MusepackDecoder::from_source(source, options)?)),
        #[cfg(feature = "dts")]
        (AudioFileFormat::Dts, AudioCodec::Dts) => Ok(Box::new(DtsDecoder::from_source(source, options)?)),
        // DTS-CD : flux DTS dans le chunk data d'un WAVE annoncé PCM 16 bits stéréo.
        #[cfg(feature = "dts")]
        (AudioFileFormat::Wave, AudioCodec::Dts) => {
            let layout = read_wave_layout(&mut source)?;
            Ok(Box::new(DtsDecoder::from_range(source, layout.data_offset, layout.data_len)?))
        }
        #[cfg(not(feature = "dts"))]
        (AudioFileFormat::Dts | AudioFileFormat::Wave, AudioCodec::Dts) => Err(unsupported(DTS_DISABLED)),
        #[cfg(feature = "wma")]
        (AudioFileFormat::Asf, AudioCodec::Wma) => Ok(Box::new(WmaDecoder::from_source(source, options)?)),
        #[cfg(not(feature = "wma"))]
        (_, AudioCodec::Wma) => Err(unsupported(WMA_DISABLED)),
        (AudioFileFormat::Flac, AudioCodec::Flac) => Ok(Box::new(FlacDecoder::from_source(source)?)),
        (AudioFileFormat::Wave, AudioCodec::Adpcm) => Ok(Box::new(AdpcmDecoder::from_wave(source)?)),
        (AudioFileFormat::Wave, AudioCodec::Pcm | AudioCodec::G711Alaw | AudioCodec::G711Mulaw) => {
            let layout = read_wave_layout(&mut source)?;
            Ok(Box::new(PcmDecoder::new(source, layout)?))
        }
        (AudioFileFormat::W64, AudioCodec::Pcm | AudioCodec::G711Alaw | AudioCodec::G711Mulaw) => {
            let layout = read_w64_layout(&mut source)?;
            Ok(Box::new(PcmDecoder::new(source, layout)?))
        }
        (AudioFileFormat::Au, AudioCodec::Pcm | AudioCodec::G711Alaw | AudioCodec::G711Mulaw) => {
            let layout = read_au_layout(&mut source)?;
            Ok(Box::new(PcmDecoder::new(source, layout)?))
        }
        (AudioFileFormat::Caf, AudioCodec::Pcm | AudioCodec::G711Alaw | AudioCodec::G711Mulaw) => {
            let layout = read_caf_layout(&mut source)?;
            Ok(Box::new(PcmDecoder::new(source, layout)?))
        }
        // Codecs compressés : piste de paquets lue comme celle d'un MPEG-4.
        (
            AudioFileFormat::Caf,
            AudioCodec::Alac | AudioCodec::Aac | AudioCodec::Flac | AudioCodec::Ac3 | AudioCodec::Eac3
            | AudioCodec::Mp1 | AudioCodec::Mp2 | AudioCodec::Mp3,
        ) => {
            let track = read_caf_track(&mut source)?;
            Ok(Box::new(Mpeg4Decoder::from_reader(Mpeg4Reader::from_track(source, track)?, options)?))
        }
        (
            AudioFileFormat::Matroska,
            AudioCodec::Opus | AudioCodec::Vorbis | AudioCodec::Flac | AudioCodec::Aac | AudioCodec::Alac
            | AudioCodec::Ac3 | AudioCodec::Eac3 | AudioCodec::Dts | AudioCodec::Mp1 | AudioCodec::Mp2 | AudioCodec::Mp3
            | AudioCodec::Pcm | AudioCodec::WavPack | AudioCodec::Tta | AudioCodec::TrueHd | AudioCodec::Mlp,
        ) => Ok(Box::new(MatroskaDecoder::from_source(source, options)?)),
        (AudioFileFormat::Wave, AudioCodec::Ac3 | AudioCodec::Eac3) => Ok(Box::new(Ac3Decoder::from_wave(source)?)),
        (AudioFileFormat::Ac3, AudioCodec::Ac3) | (AudioFileFormat::Eac3, AudioCodec::Eac3) => {
            Ok(Box::new(Ac3Decoder::from_source(source)?))
        }
        (AudioFileFormat::Aiff, AudioCodec::Pcm | AudioCodec::G711Alaw | AudioCodec::G711Mulaw) => {
            let layout = read_aiff_layout(&mut source)?;
            Ok(Box::new(PcmDecoder::new(source, layout)?))
        }
        (AudioFileFormat::MpegAudio, AudioCodec::Mp1 | AudioCodec::Mp2 | AudioCodec::Mp3) => {
            Ok(Box::new(MpegAudioDecoder::from_source(source, options)?))
        }
        (AudioFileFormat::Mpeg4, AudioCodec::Alac | AudioCodec::Aac | AudioCodec::Flac | AudioCodec::Ac3 | AudioCodec::Eac3 | AudioCodec::Opus | AudioCodec::AmrNb | AudioCodec::AmrWb) => {
            Ok(Box::new(Mpeg4Decoder::from_source(source, options)?))
        }
        (AudioFileFormat::Ogg, AudioCodec::Vorbis | AudioCodec::Flac | AudioCodec::Opus | AudioCodec::Speex) => {
            open_ogg_decoder(source, options)
        }
        (AudioFileFormat::RawAac, AudioCodec::Aac) => Ok(Box::new(RawAacDecoder::from_source(source)?)),
        (AudioFileFormat::Dsf, AudioCodec::Dsd) => {
            let layout = read_dsf_layout(&mut source)?;
            Ok(Box::new(DsdDecoder::new(source, layout)?))
        }
        (AudioFileFormat::Dff, AudioCodec::Dst) => {
            let layout = read_dff_dst_layout(&mut source)?;
            Ok(Box::new(DstDecoder::new(source, layout)?))
        }
        (AudioFileFormat::Dff, AudioCodec::Dsd) => {
            let layout = read_dff_layout(&mut source)?;
            Ok(Box::new(DsdDecoder::new(source, layout)?))
        }
        _ => Err(unsupported("Décodage de ce format ou codec non pris en charge")),
    };
    Ok((decoder?, codec))
}
