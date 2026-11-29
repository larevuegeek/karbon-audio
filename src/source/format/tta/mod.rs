mod tta_format_detector;
mod tta_header;
pub(crate) use tta_format_detector::detect_tta_format;
pub(crate) use tta_header::{TtaHeader, TtaStream, read_tta_header};

#[cfg(test)]
#[path = "tta_header_tests.rs"]
mod tests;
