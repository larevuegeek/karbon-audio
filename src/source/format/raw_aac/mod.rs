//! AAC sans conteneur : ADTS et ADIF.
mod raw_aac_format_detector;
pub(crate) use raw_aac_format_detector::{
    AAC_SAMPLE_RATES, detect_raw_aac_format, has_adts_sequence, has_adts_sync, parse_adts_header,
};
