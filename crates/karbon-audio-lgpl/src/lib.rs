//! Parties de [karbon-audio](https://crates.io/crates/karbon-audio) reprises de FFmpeg, sous
//! LGPL 2.1 ou ultérieure, isolées du reste du moteur (MIT OR Apache-2.0).
//!
//! - `wma` : décodeurs WMA v1/v2, Pro, Lossless et Voice. Sans spécification publique, ils
//!   reproduisent le décodeur de FFmpeg : le code entier est traité comme dérivé.
//! - `dts` : tables du décodeur DTS absentes de la norme ETSI TS 102 114 (dictionnaires VQ,
//!   DTS Express, bancs de synthèse entiers, recombinaison XLL).
//! - `aac_ps` : tables de la stéréo paramétrique AAC hors PS de base (IPD/OPD, 34 bandes).
//!
//! Ce crate ne dépend pas de karbon-audio : c'est karbon-audio qui l'utilise, à travers ses
//! features `wma`, `dts` et `aac-ps34`. Il n'est pas prévu pour un usage direct.
#[cfg(feature = "aac-ps34")]
pub mod aac_ps;
#[cfg(feature = "wma")]
pub mod audio;
#[cfg(feature = "wma")]
mod bit_reader;
#[cfg(feature = "dts")]
pub mod dts;
#[cfg(feature = "wma")]
mod fft;
#[cfg(feature = "wma")]
mod imdct;
#[cfg(feature = "wma")]
pub mod wma;
