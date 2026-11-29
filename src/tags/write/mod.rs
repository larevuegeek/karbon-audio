mod edge_tag_writer;
pub(crate) mod file_rewrite;
mod tag_writer;
pub use tag_writer::{Id3v2Version, WriteOptions, WriteOutcome, write_tags};
pub(crate) use tag_writer::picture_bytes;
