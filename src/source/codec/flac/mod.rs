mod flac_identification;
mod flac_stream_info;
pub(crate) use flac_identification::identify_ogg_flac;
pub(crate) use flac_stream_info::{FlacStreamInfo, STREAM_INFO_LEN, parse_flac_stream_info};
