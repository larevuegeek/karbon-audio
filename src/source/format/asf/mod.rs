//! Conteneur ASF (.wma, .asf) : détection, en-tête, paquets et lecture des objets média.
mod asf_format_detector;
mod asf_header;
mod asf_object;
mod asf_packet;
mod asf_reader;
#[cfg(test)]
pub(crate) mod asf_test_file;
pub(crate) use asf_format_detector::detect_asf_format;
pub(crate) use asf_object::{
    CONTENT_DESCRIPTION, EXTENDED_CONTENT_DESCRIPTION, FILE_PROPERTIES, HEADER_EXTENSION, HEADER_EXTENSION_RESERVED, HEADER_OBJECT, METADATA, METADATA_LIBRARY, PADDING,
};
pub(crate) use asf_header::{AsfAudioStream, read_asf_codec};
pub(crate) use asf_reader::AsfReader;

#[cfg(test)]
#[path = "asf_reader_tests.rs"]
mod tests;
