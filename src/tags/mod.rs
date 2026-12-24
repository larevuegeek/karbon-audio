//! Tags : modèle commun à tous les formats (`Tags`, `TagKey`, `Picture`), lecture et
//! écriture. À l'écriture, ce que le modèle ne représente pas est conservé tel quel.
mod ape;
mod asf;
mod cached_source;
mod chapters;
mod chunks;
mod id3;
mod matroska;
mod mp4;
mod sacd;
pub(crate) mod id3_detector;
mod tag_keys;
mod tag_model;
mod tag_reader;
mod vorbis;
mod write;
pub(crate) use cached_source::CachedSource;
pub(crate) use id3::{ID3V1_HEAD, is_id3v1};
pub(crate) use vorbis::OggTagCollector;
pub use chapters::{Chapter, read_chapters, read_chapters_from};
pub use tag_model::{Picture, PictureData, PictureKind, ReplayGain, TagItem, TagKey, Tags};
pub(crate) use tag_reader::{EdgeBlocks, read_edge_blocks};
pub use tag_reader::{load_picture, read_tags, read_tags_from, read_track_tags, read_track_tags_from};
pub use write::{Id3v2Version, WriteOptions, WriteOutcome, write_tags};

#[cfg(test)]
#[path = "tag_reader_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tag_writer_tests.rs"]
mod writer_tests;
