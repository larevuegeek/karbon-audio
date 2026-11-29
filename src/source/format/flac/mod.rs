mod flac_format_detector;
mod flac_metadata_reader;
mod raw_flac_detector;
pub(crate) use flac_format_detector::detect_flac_format;
pub(crate) use raw_flac_detector::find_raw_flac_frames;
pub(crate) use flac_metadata_reader::{FlacMetadata, FlacSeekPoint, read_flac_metadata};
