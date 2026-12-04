mod flac_tag_writer;
mod ogg_tag_writer;
mod vorbis_comment;
mod vorbis_file_tags;

pub(crate) use flac_tag_writer::write_flac_tags;
pub(crate) use ogg_tag_writer::write_ogg_tags;
pub(crate) use vorbis_file_tags::{OggTagCollector, read_flac_tags, read_ogg_tags};
