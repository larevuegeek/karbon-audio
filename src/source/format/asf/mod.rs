//! Conteneur ASF (.wma, .asf) : détection, en-tête, paquets et lecture des objets média.
mod asf_format_detector;
mod asf_header;
mod asf_object;
#[cfg(feature = "wma")]
mod asf_packet;
#[cfg(feature = "wma")]
mod asf_reader;
#[cfg(all(test, feature = "wma"))]
pub(crate) mod asf_test_file;
pub(crate) use asf_format_detector::detect_asf_format;
pub(crate) use asf_object::{
    CONTENT_DESCRIPTION, EXTENDED_CONTENT_DESCRIPTION, FILE_PROPERTIES, HEADER_EXTENSION, HEADER_EXTENSION_RESERVED, HEADER_OBJECT, METADATA, METADATA_LIBRARY, PADDING,
};
#[cfg(feature = "wma")]
pub(crate) use asf_header::AsfAudioStream;
pub(crate) use asf_header::read_asf_codec;
#[cfg(feature = "wma")]
pub(crate) use asf_reader::AsfReader;

#[cfg(all(test, feature = "wma"))]
#[path = "asf_reader_tests.rs"]
mod tests;
