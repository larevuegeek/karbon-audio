//! Octets aléatoires du système (clés de session AirPlay).

use std::io;

/// Remplit `buffer` avec l'aléa cryptographique du système.
#[cfg(windows)]
pub(crate) fn fill_random(buffer: &mut [u8]) -> io::Result<()> {
    use windows_sys::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    for chunk in buffer.chunks_mut(u32::MAX as usize) {
        // SAFETY : tampon valide de la longueur annoncée, algorithme par défaut du système.
        let status = unsafe { BCryptGenRandom(std::ptr::null_mut(), chunk.as_mut_ptr(), chunk.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
        if status != 0 {
            return Err(io::Error::other(format!("aléa du système indisponible ({status:#x})")));
        }
    }
    Ok(())
}

/// Remplit `buffer` avec l'aléa cryptographique du système.
#[cfg(not(windows))]
pub(crate) fn fill_random(buffer: &mut [u8]) -> io::Result<()> {
    use std::io::Read;
    std::fs::File::open("/dev/urandom")?.read_exact(buffer)
}

/// Entier aléatoire (identifiants de session, numéros de séquence).
pub(crate) fn random_u64() -> u64 {
    let mut bytes = [0u8; 8];
    if fill_random(&mut bytes).is_err() {
        // Sans aléa du système : l'horloge suffit pour des identifiants.
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_nanos());
        return (nanos as u64) ^ ((nanos >> 64) as u64).rotate_left(17) ^ u64::from(std::process::id()).rotate_left(40);
    }
    u64::from_le_bytes(bytes)
}
