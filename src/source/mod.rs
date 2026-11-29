//! Description de l'audio en entrée : structures des formats et en-têtes des codecs.
//! Les accès aux fichiers sont coordonnés par l'analyseur ; le décodage est séparé.

pub mod codec;
pub mod format;
mod media_type;
pub use media_type::{format_label, mime_type};
