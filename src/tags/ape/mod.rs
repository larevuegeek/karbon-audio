mod apev2_reader;
mod apev2_writer;
pub(crate) use apev2_reader::{APE_FOOTER_LEN, ApeFooter, parse_ape_items, read_apev2};
pub(crate) use apev2_writer::{apev2_tag, field_values, secondary_apev2_tag};
