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
    /// AirPlay 2 : l'appareil demande à être associé avec un code
    /// ([`AirplayPairing`](super::AirplayPairing)), ou a oublié l'association.
    PairingRequired,
    /// AirPlay 2 : code d'association faux.
    WrongCode,
    /// AirPlay 2 : horloge refusée (PTP exigée), ou questions d'horloge bloquées par un pare-feu.
    ClockRefused,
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

/// Échec dont la cause est connue sur le moment.
#[derive(Debug)]
struct KnownFailure {
    failure: AirplayFailure,
    message: String,
}

impl fmt::Display for KnownFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for KnownFailure {}

impl AirplayFailure {
    pub(super) fn error(self, message: impl Into<String>) -> io::Error {
        io::Error::other(KnownFailure { failure: self, message: message.into() })
    }

    /// Statut de la requête refusée par l'appareil, s'il s'agit d'un refus.
    pub(super) fn refused_status(error: &io::Error) -> Option<u16> {
        error.get_ref()?.downcast_ref::<RtspRefusal>().map(|refusal| refusal.status)
    }

    /// Cause d'une session qui ne s'ouvre pas, ou d'une association ratée.
    pub fn of_opening(error: &io::Error) -> Self {
        if let Some(known) = error.get_ref().and_then(|inner| inner.downcast_ref::<KnownFailure>()) {
            return known.failure;
        }
        match error.get_ref().and_then(|inner| inner.downcast_ref::<RtspRefusal>()) {
            Some(RtspRefusal { status: 453, .. }) => Self::Busy,
            Some(RtspRefusal { status: 401 | 403, .. }) => Self::PasswordRequired,
            Some(_) => Self::Refused,
            None if error.kind() == io::ErrorKind::InvalidData => Self::Refused,
            None => Self::Unreachable,
        }
    }
}
