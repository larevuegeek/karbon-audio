//! Décodeurs AMR-NB et AMR-WB (3GPP), en virgule fixe. Portage d'opencore-amr (Copyright
//! (C) 1998-2009 PacketVideo, licence Apache 2.0, texte dans `licenses/Apache-2.0.txt`),
//! dont des parties viennent du code de référence 3GPP (TS 26.073, TS 26.173) et sont
//! redistribuées avec l'autorisation de son détenteur ; voir le fichier NOTICE du dépôt.
//! Le portage modifie le code d'origine : même arithmétique, structure réécrite.
mod amr_decoder;
mod amr_nb_codebook;
mod amr_nb_decoder;
mod amr_nb_dtx;
mod amr_nb_enhance;
mod amr_nb_filters;
mod amr_nb_gain;
mod amr_nb_lsf;
mod amr_nb_tables;
mod amr_ops;
mod amr_wb_decoder;
mod amr_wb_dtx;
mod amr_wb_excitation;
mod amr_wb_lpc;
mod amr_wb_ops;
mod amr_wb_synthesis;
mod amr_wb_tables;
pub use amr_decoder::AmrDecoder;
pub(crate) use amr_decoder::AmrPacketDecoder;
use amr_nb_decoder::{Mode, RxFrame};

#[cfg(test)]
#[path = "amr_decoder_tests.rs"]
mod tests;
