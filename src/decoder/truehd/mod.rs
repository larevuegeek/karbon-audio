//! Décodeur sans perte Dolby TrueHD et MLP (DVD-Audio), écrit d'après la description publique
//! de Dolby (« TrueHD high-level bitstream description »). Un flux TrueHD porte jusqu'à trois
//! présentations imbriquées : stéréo, 5.1 et 7.1 ; seuls les sous-flux utiles à celle qui est
//! demandée sont décodés. Les objets Atmos sont ignorés : la présentation à huit canaux est
//! alors un mixage 7.1 complet.
mod truehd_bits;
mod truehd_checks;
mod truehd_decoder;
mod truehd_entropy;
mod truehd_error;
mod truehd_filter;
mod truehd_layout;
mod truehd_major_sync;
mod truehd_matrix;
mod truehd_noise;
mod truehd_packet_decoder;
mod truehd_substream;
#[cfg(test)]
mod truehd_test_streams;
mod truehd_units;
pub(crate) use truehd_packet_decoder::{MAX_SYNC_INTERVAL, TrueHdPacketDecoder};
