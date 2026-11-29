mod wavpack_block;
mod wavpack_format_detector;
mod wavpack_reader;
pub(crate) use wavpack_block::*;
pub(crate) use wavpack_format_detector::detect_wavpack_format;
pub(crate) use wavpack_reader::WavPackReader;

#[cfg(test)]
#[path = "wavpack_reader_tests.rs"]
mod tests;
