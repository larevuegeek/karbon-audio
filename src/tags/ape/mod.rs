mod apev2_reader;
mod apev2_writer;
pub(crate) use apev2_reader::{APE_FOOTER_LEN, ApeFooter, read_apev2};
pub(crate) use apev2_writer::apev2_tag;
