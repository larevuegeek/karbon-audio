//! PCM non compressé : description commune aux conteneurs WAVE et AIFF.
mod pcm_layout;
pub(crate) use pcm_layout::{PcmEncoding, PcmLayout};
