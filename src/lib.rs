//! Karbon Audio : moteur audio en Rust pur, sans dépendance de décodage.
//!
//! - [`source`] et [`analyser`] : sonde de format et de codec ;
//! - [`decoder`] : décodeurs (`open_audio_decoder`), API « pull » par blocs planaires ;
//! - [`tags`] et [`metadata`] : lecture et écriture des tags, propriétés audio ;
//! - [`library`] : fiches de bibliothèque et scan parallèle d'un dossier ;
//! - [`dsp`] : égaliseur paramétrique (préréglages, format Equalizer APO / AutoEQ) ;
//! - [`transcoder`], [`encoder`], [`resampler`] : transcodage en flux vers FLAC ou WAVE ;
//! - [`streaming`] : flux HTTP d'une piste, tel quel ou transcodé selon le client ;
//! - [`output`] et [`player`] : sortie carte son bit-perfect (WASAPI, ALSA, CoreAudio, DoP).
//!
//! Fonctionnalités Cargo (toutes actives par défaut) :
//!
//! - toujours présents : [`source`], [`analyser`], [`decoder`], [`tags`], [`metadata`], [`library`], [`dsp`] ;
//! - `transcode` : [`transcoder`], [`encoder`], [`resampler`], [`streaming`] ;
//! - `output` : [`output`] (sortie carte son, seule dépendance externe : `windows-sys` sous Windows) ;
//! - `player` : [`player`] (active `output` et `transcode`).
//!
//! Un serveur sans carte son peut se limiter à
//! `karbon-audio = { version = "…", default-features = false, features = ["transcode"] }`.
//!
//! Pour une intégration, [`prelude`] rassemble l'essentiel : `use karbon_audio::prelude::*;`.
//!
//! Documentation détaillée : `docs/` du dépôt.

pub mod analyser;
pub mod decoder;
pub mod dsp;
pub mod library;
pub mod metadata;
pub mod prelude;
pub mod source;
pub mod tags;

#[cfg(feature = "transcode")]
pub mod encoder;
#[cfg(feature = "transcode")]
pub mod resampler;
#[cfg(feature = "transcode")]
pub mod streaming;
#[cfg(feature = "transcode")]
pub mod transcoder;

#[cfg(feature = "output")]
pub mod output;
#[cfg(feature = "player")]
pub mod player;
pub(crate) mod util;
