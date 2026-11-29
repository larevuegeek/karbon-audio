//! Décodeur Monkey's Audio (APE), versions 3.80 à 3.99, niveaux fast à insane, 8 à 32 bits :
//! en-têtes, décodeur d'intervalle et codage de Rice, filtres NN, prédicteurs, lecture du
//! format natif. Écrit d'après la description du format ; validé sur fichiers réels face à
//! FFmpeg et sur l'encodeur de test (décodé à l'identique par FFmpeg).
mod ape_crc;
mod ape_decoder;
mod ape_frame_decoder;
mod ape_header;
mod ape_legacy_predictor;
mod ape_nn_filter;
mod ape_predictor;
mod ape_range_decoder;
mod ape_rice_decoder;
#[cfg(test)]
mod ape_test_encoder;
pub use ape_decoder::ApeDecoder;

#[cfg(test)]
#[path = "ape_decoder_tests.rs"]
mod tests;
