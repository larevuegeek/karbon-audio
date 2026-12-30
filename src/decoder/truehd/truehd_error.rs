//! Erreurs de décodage. Après l'une d'elles, le décodeur attend la prochaine
//! synchronisation majeure.

use std::{fmt, io};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// L'unité d'accès annonce plus d'octets que le tampon n'en contient.
    Truncated,
    /// Une parité ou un CRC ne correspond pas : octets abîmés.
    Checksum(&'static str),
    /// Le flux contredit le format.
    Invalid(&'static str),
    /// Flux peut-être valide, mais hors de ce que ce décodeur sait lire.
    Unsupported(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("unité d'accès TrueHD tronquée"),
            Self::Checksum(what) => write!(f, "somme de contrôle TrueHD fausse : {what}"),
            Self::Invalid(what) => write!(f, "flux TrueHD invalide : {what}"),
            Self::Unsupported(what) => write!(f, "flux TrueHD non pris en charge : {what}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<Error> for io::Error {
    fn from(error: Error) -> Self {
        let kind = match error {
            Error::Unsupported(_) => io::ErrorKind::Unsupported,
            _ => io::ErrorKind::InvalidData,
        };
        Self::new(kind, error)
    }
}
