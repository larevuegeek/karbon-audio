//! Pourquoi un appareil AirPlay ne joue pas, sous une forme que l'application peut traduire.

use std::{fmt, io};

/// Cause du dernier échec d'un [`AirplayTarget`](super::AirplayTarget).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize), serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum AirplayFailure {
    /// Éteint, hors du réseau, ou sans réponse.
    Unreachable,
    /// Déjà pris par un autre émetteur (RTSP 453).
    Busy,
    /// Protégé par un mot de passe (RTSP 401 ou 403).
    PasswordRequired,
    /// Session refusée pour une autre raison.
    Refused,
    /// Connexion perdue pendant la lecture.
    Lost,
}

/// Requête RTSP refusée par l'appareil.
#[derive(Debug)]
pub(super) struct RtspRefusal {
    pub(super) method: String,
    pub(super) status: u16,
}

impl fmt::Display for RtspRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} refusé ({})", self.method, self.status)
    }
}

impl std::error::Error for RtspRefusal {}

impl AirplayFailure {
    /// Cause d'une session qui ne s'ouvre pas.
    pub(super) fn of_opening(error: &io::Error) -> Self {
        match error.get_ref().and_then(|inner| inner.downcast_ref::<RtspRefusal>()) {
            Some(RtspRefusal { status: 453, .. }) => Self::Busy,
            Some(RtspRefusal { status: 401 | 403, .. }) => Self::PasswordRequired,
            Some(_) => Self::Refused,
            None if error.kind() == io::ErrorKind::InvalidData => Self::Refused,
            None => Self::Unreachable,
        }
    }
}
