//! Chiffrement de l'association AirPlay 2, écrit ici et vérifié par les vecteurs publiés.
pub(crate) mod chacha20_poly1305;
pub(crate) mod constant_time;
mod curve25519_field;
pub(crate) mod ed25519;
pub(crate) mod sha512;
pub(crate) mod srp;
mod srp_group;
pub(crate) mod x25519;
