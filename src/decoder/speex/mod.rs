//! Décodeur Speex (bande étroite, large et ultra-large, stéréo d'intensité), en virgule
//! flottante. Portage de libspeex 1.2.1 (Copyright 2002-2008 Xiph.org Foundation, Jean-Marc
//! Valin et autres, licence BSD reproduite dans `speex_tables.rs` et dans le fichier NOTICE
//! du dépôt).
mod speex_bits;
mod speex_decoder;
mod speex_dsp;
mod speex_lsp;
mod speex_modes;
mod speex_narrowband;
mod speex_stereo;
mod speex_tables;
mod speex_wideband;
pub(crate) use speex_decoder::SpeexDecoder;

#[cfg(test)]
#[path = "speex_decoder_tests.rs"]
mod tests;
