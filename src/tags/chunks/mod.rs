mod chunk_tag_writer;
mod chunk_tags;

pub(crate) use chunk_tag_writer::{Flavor, write_chunk_tags, write_dsf_tags};
pub(crate) use chunk_tags::{read_aiff_tags, read_caf_tags, read_dff_tags, read_dsf_tags, read_wave_tags};
