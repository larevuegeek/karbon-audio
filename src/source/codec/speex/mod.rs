mod speex_header;
pub(crate) use speex_header::{SpeexHeader, identify_ogg_speex};

#[cfg(test)]
#[path = "speex_header_tests.rs"]
mod tests;
