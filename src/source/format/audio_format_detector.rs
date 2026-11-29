use super::AudioFormatResult;
use crate::source::codec::{ac3, dts};

pub fn detect_audio_format(header: &[u8]) -> AudioFormatResult {
    if header.len() < 4 {
        return AudioFormatResult::NeedMoreData { minimum_len: 4 };
    }

    if header.starts_with(b"MAC ") {
        return super::ape::detect_ape_format(header);
    }
    if dts::has_dts_sync(header) {
        return dts::detect_dts_format(header);
    }
    if ac3::has_ac3_sync(header) {
        return ac3::detect_ac3_format(header);
    }

    if header.starts_with(b"ADIF") || super::raw_aac::has_adts_sync(header) {
        let result = super::raw_aac::detect_raw_aac_format(header);
        if result != AudioFormatResult::Unknown {
            return result;
        }
    }

    if header.starts_with(b"fLaC") {
        return super::flac::detect_flac_format(header);
    } else if header.starts_with(b"OggS") {
        return super::ogg::detect_ogg_format(header);
    } else if header.starts_with(b"DSD ") {
        return super::dsf::detect_dsf_format(header);
    } else if header.starts_with(b"RIFF") || header.starts_with(b"RF64") || header.starts_with(b"BW64") {
        return super::wave::detect_wave_format(header);
    } else if header.starts_with(b"riff") {
        return super::w64::detect_w64_format(header);
    } else if header.starts_with(super::au::AU_MAGIC) {
        return super::au::detect_au_format(header);
    } else if header.starts_with(&super::matroska::EBML_MAGIC) {
        return super::matroska::detect_matroska_format(header);
    } else if header.starts_with(b"MP+") || header.starts_with(b"MPCK") {
        return super::musepack::detect_musepack_format(header);
    } else if header.starts_with(b"#!AM") {
        return super::amr::detect_amr_format(header);
    } else if header.starts_with(b"TTA1") {
        return super::tta::detect_tta_format(header);
    } else if header.starts_with(b"wvpk") {
        return super::wavpack::detect_wavpack_format(header);
    } else if header.starts_with(b"caff") {
        return super::caf::detect_caf_format(header);
    } else if header.starts_with(b"FORM") {
        return super::aiff::detect_aiff_format(header);
    } else if header.starts_with(b"FRM8") {
        return super::dff::detect_dff_format(header);
    } else if header.starts_with(&[0x30, 0x26, 0xB2, 0x75]) {
        return super::asf::detect_asf_format(header);
    } else if header.len() >= 8 && &header[4..8] == b"ftyp" {
        return super::mpeg4::detect_mpeg4_format(header);
    }

    let mpeg = super::mpeg_audio::detect_mpeg_audio_format(header);
    if mpeg != AudioFormatResult::Unknown {
        return mpeg;
    }

    if header.len() < 8 {
        return AudioFormatResult::NeedMoreData { minimum_len: 8 };
    }

    AudioFormatResult::Unknown
}
