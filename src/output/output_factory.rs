//! Choix du backend selon le système, à la compilation : WASAPI (Windows), ALSA (Linux),
//! CoreAudio (macOS). Ailleurs, aucune sortie locale : le serveur reste utilisable en réseau.

use super::audio_output::{AudioOutput, HardwareFormat, OutputDevice, OutputOptions, OutputState};
use super::device_capabilities::DeviceCapabilities;
use crate::decoder::{AudioBlock, AudioSpec};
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

/// Ce que la sortie `device_id` (désignée comme pour `OutputOptions::device_id` ; par
/// défaut, celle du système) accepte sans conversion. Sondé sans rien jouer, en une
/// fraction de seconde ; une sortie tenue en exclusif par une lecture refuse tout.
pub fn device_capabilities(device_id: Option<&str>) -> io::Result<DeviceCapabilities> {
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    {
        let Some(query) = device_id else { return backend::capabilities(None) };
        match find_output_device(&list_output_devices()?, query)? {
            Some(device) => backend::capabilities(Some(&device.id)),
            // Sous Linux, un nom ALSA absent de la liste (`hw:1,0`) est sondé tel quel.
            None if cfg!(target_os = "linux") => backend::capabilities(Some(query)),
            None => Err(io::Error::new(io::ErrorKind::NotFound, format!("Sortie « {query} » introuvable"))),
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        let _ = device_id;
        Err(io::Error::new(io::ErrorKind::Unsupported, "Aucune sortie audio locale sur ce système"))
    }
}

/// Ouvre un flux pour `spec` : format natif en accès exclusif si demandé et accepté
/// (bit-perfect), sinon repli partagé avec conversion par le système. Une sortie désignée
/// introuvable (débranchée, renommée) laisse place à la sortie par défaut, signalée dans
/// `HardwareFormat::note`.
pub fn open_audio_output(spec: AudioSpec, options: &OutputOptions) -> io::Result<Box<dyn AudioOutput>> {
    let Some(query) = options.device_id.as_deref() else {
        return open_device(spec, None, options);
    };
    let devices = list_output_devices()?;
    match find_output_device(&devices, query)? {
        Some(device) => open_device(spec, Some(&device.id), options),
        // Sous Linux, un nom ALSA absent de la liste (`hw:1,0`) est essayé tel quel.
        None if cfg!(target_os = "linux") => match open_device(spec, Some(query), options) {
            Err(error) if error.kind() != io::ErrorKind::Unsupported => open_default_instead(spec, query, options),
            opened => opened,
        },
        None => open_default_instead(spec, query, options),
    }
}

fn open_device(spec: AudioSpec, device_id: Option<&str>, options: &OutputOptions) -> io::Result<Box<dyn AudioOutput>> {
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    return backend::open(spec, device_id, options);
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        let _ = (spec, device_id, options);
        Err(io::Error::new(io::ErrorKind::Unsupported, "Aucune sortie audio locale sur ce système"))
    }
}

fn open_default_instead(spec: AudioSpec, query: &str, options: &OutputOptions) -> io::Result<Box<dyn AudioOutput>> {
    let inner = open_device(spec, None, options)?;
    let mut format = inner.format().clone();
    let missing = format!("sortie « {query} » introuvable, sortie par défaut");
    format.note = Some(match format.note.take() {
        Some(note) => format!("{missing} ; {note}"),
        None => missing,
    });
    Ok(Box::new(NotedOutput { inner, format }))
}

/// Sortie dont le format porte une note de plus (repli sur la sortie par défaut).
struct NotedOutput {
    inner: Box<dyn AudioOutput>,
    format: HardwareFormat,
}

impl AudioOutput for NotedOutput {
    fn format(&self) -> &HardwareFormat {
        &self.format
    }
    fn state(&self) -> OutputState {
        self.inner.state()
    }
    fn set_dither(&mut self, enabled: bool) {
        self.inner.set_dither(enabled);
    }
    fn write(&mut self, block: &AudioBlock<'_>, offset: usize) -> io::Result<usize> {
        self.inner.write(block, offset)
    }
    fn drain(&mut self) -> io::Result<()> {
        self.inner.drain()
    }
    fn pause(&mut self) -> io::Result<()> {
        self.inner.pause()
    }
    fn resume(&mut self) -> io::Result<()> {
        self.inner.resume()
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
    fn played_frames(&self) -> io::Result<u64> {
        self.inner.played_frames()
    }
    fn latency_frames(&self) -> io::Result<u64> {
        self.inner.latency_frames()
    }
    fn close(&mut self) -> io::Result<()> {
        self.inner.close()
    }
    fn deep_buffer(&self) -> bool {
        self.inner.deep_buffer()
    }
}

/// Trouve un périphérique par identifiant exact, numéro dans la liste (à partir de 1) ou
/// nom (voir [`find_output_device`]). Sous Linux, un nom ALSA inconnu (`hw:1,0`) est passé
/// tel quel.
pub fn resolve_output_device(query: &str) -> io::Result<OutputDevice> {
    match find_output_device(&list_output_devices()?, query)? {
        Some(device) => Ok(device),
        None if cfg!(target_os = "linux") => Ok(OutputDevice { id: query.to_string(), name: query.to_string(), is_default: false }),
        None => Err(io::Error::new(io::ErrorKind::NotFound, format!("Aucune sortie ne correspond à « {query} »"))),
    }
}

/// Le périphérique de `devices` que désigne `query`, dans cet ordre : identifiant, nom
/// exact (sans casse), numéro dans la liste (à partir de 1), morceau de nom désignant une
/// seule sortie, puis « Nom (Fabricant) » (nom enregistré par d'autres bibliothèques, comme
/// CPAL) ramené à « Nom ». `None` : aucun ; erreur : plusieurs sorties possibles.
pub fn find_output_device(devices: &[OutputDevice], query: &str) -> io::Result<Option<OutputDevice>> {
    if let Some(device) = devices.iter().find(|device| device.id == query) {
        return Ok(Some(device.clone()));
    }
    let needle = query.to_lowercase();
    if let Some(device) = devices.iter().find(|device| device.name.to_lowercase() == needle) {
        return Ok(Some(device.clone()));
    }
    if let Ok(number) = query.parse::<usize>()
        && let Some(device) = number.checked_sub(1).and_then(|index| devices.get(index))
    {
        return Ok(Some(device.clone()));
    }
    let matches: Vec<&OutputDevice> = devices.iter().filter(|device| device.name.to_lowercase().contains(&needle)).collect();
    match matches.as_slice() {
        [device] => return Ok(Some((*device).clone())),
        [] => {}
        several => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("« {query} » désigne plusieurs sorties : {}", several.iter().map(|device| device.name.as_str()).collect::<Vec<_>>().join(", ")),
            ));
        }
    }
    // « Nom (Fabricant) » : le plus long nom suivi d'une parenthèse finale.
    let with_maker = |device: &&OutputDevice| {
        let name = device.name.to_lowercase();
        !name.is_empty() && needle.strip_prefix(&name).is_some_and(|rest| rest.starts_with(" (") && rest.ends_with(')'))
    };
    Ok(devices.iter().filter(with_maker).max_by_key(|device| device.name.len()).cloned())
}

#[cfg(test)]
#[path = "output_factory_tests.rs"]
mod tests;
