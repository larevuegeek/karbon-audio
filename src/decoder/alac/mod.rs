//! Décodeur ALAC (Apple Lossless) : configuration, codage de Rice adaptatif et prédiction.
mod alac_config;
mod alac_decoder;
mod alac_predictor;
mod alac_rice;
#[cfg(test)]
pub(crate) mod alac_test_encoder;
pub(crate) use alac_decoder::AlacDecoder;

#[cfg(test)]
#[path = "alac_decoder_tests.rs"]
mod tests;
