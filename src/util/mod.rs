// Écriture bit à bit : encodeur FLAC et encodeurs de test.
#[cfg(any(test, feature = "transcode"))]
#[cfg_attr(not(feature = "transcode"), allow(dead_code))] // les tests n'en utilisent qu'une partie
pub(crate) mod bit_writer;
pub(crate) mod base64;
pub(crate) mod collect_audio;
pub(crate) mod crc32;
#[cfg(feature = "airplay")]
pub(crate) mod crypto;
#[cfg(feature = "airplay")]
pub(crate) mod system_random;
