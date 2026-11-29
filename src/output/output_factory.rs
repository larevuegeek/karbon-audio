//! Choix du backend selon le système, à la compilation : WASAPI (Windows), ALSA (Linux),
//! CoreAudio (macOS). Ailleurs, aucune sortie locale : le serveur reste utilisable en réseau.

use super::audio_output::{AudioOutput, OutputDevice, OutputOptions};
use crate::decoder::AudioSpec;
use std::io;

#[cfg(target_os = "linux")]
use super::alsa_output as backend;
#[cfg(target_os = "macos")]
use super::coreaudio_output as backend;
#[cfg(target_os = "windows")]
use super::wasapi_output as backend;

/// Nom du backend compilé pour ce système.
pub fn output_backend_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "WASAPI"
    } else if cfg!(target_os = "linux") {
        "ALSA"
    } else if cfg!(target_os = "macos") {
        "CoreAudio"
    } else {
        "aucun"
    }
}

/// Sorties disponibles. Liste vide (et non erreur) quand la machine n'a pas de son.
pub fn list_output_devices() -> io::Result<Vec<OutputDevice>> {
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    return backend::list_devices();
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    Ok(Vec::new())
}

/// Ouvre un flux pour `spec` : format natif en accès exclusif si demandé et accepté
/// (bit-perfect), sinon repli partagé avec conversion par le système.
pub fn open_audio_output(spec: AudioSpec, options: &OutputOptions) -> io::Result<Box<dyn AudioOutput>> {
    let device_id = match options.device_id.as_deref() {
        Some(query) => Some(resolve_output_device(query)?.id),
        None => None,
    };
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    return backend::open(spec, device_id.as_deref(), options);
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        let _ = (spec, device_id);
        Err(io::Error::new(io::ErrorKind::Unsupported, "Aucune sortie audio locale sur ce système"))
    }
}

/// Trouve un périphérique par identifiant exact, numéro dans la liste (à partir de 1) ou
/// morceau de nom (sans casse). Sous Linux, un nom ALSA inconnu (`hw:1,0`) est passé tel quel.
pub fn resolve_output_device(query: &str) -> io::Result<OutputDevice> {
    let devices = list_output_devices()?;
    if let Some(device) = devices.iter().find(|device| device.id == query) {
        return Ok(device.clone());
    }
    if let Ok(number) = query.parse::<usize>()
        && let Some(device) = number.checked_sub(1).and_then(|index| devices.get(index))
    {
        return Ok(device.clone());
    }
    let needle = query.to_lowercase();
    let matches: Vec<&OutputDevice> =
        devices.iter().filter(|device| device.name.to_lowercase().contains(&needle)).collect();
    match matches.as_slice() {
        [device] => Ok((*device).clone()),
        [] if cfg!(target_os = "linux") => Ok(OutputDevice { id: query.to_string(), name: query.to_string(), is_default: false }),
        [] => Err(io::Error::new(io::ErrorKind::NotFound, format!("Aucune sortie ne correspond à « {query} »"))),
        several => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "« {query} » désigne plusieurs sorties : {}",
                several.iter().map(|device| device.name.as_str()).collect::<Vec<_>>().join(", ")
            ),
        )),
    }
}

#[cfg(test)]
#[path = "output_factory_tests.rs"]
mod tests;
