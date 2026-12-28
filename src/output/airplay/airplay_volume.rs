//! Volume de l'appareil AirPlay : de −30 dB à 0 dB sur le réseau, de 0 à 1 ici.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// « Muet » du protocole.
const MUTE_DB: f32 = -144.0;
const RANGE_DB: f32 = 30.0;

/// Volume partagé entre l'appareil choisi (`AirplayTarget`) et sa session.
#[derive(Clone, Default)]
pub(crate) struct DeviceVolume(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    /// `None` : l'appareil ne donne pas le sien.
    level: Option<f32>,
    /// Réglage à envoyer.
    wanted: Option<f32>,
}

impl DeviceVolume {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn level(&self) -> Option<f32> {
        self.state().level
    }

    /// Faux si l'appareil ne se règle pas.
    pub(crate) fn set(&self, level: f32) -> bool {
        let mut state = self.state();
        if state.level.is_none() || level.is_nan() {
            return false;
        }
        let level = level.clamp(0.0, 1.0);
        state.level = Some(level);
        state.wanted = Some(level);
        true
    }

    /// Volume lu à l'ouverture d'une session ; un réglage demandé entre-temps l'emporte.
    pub(crate) fn opened(&self, level: Option<f32>) {
        let mut state = self.state();
        if level.is_none() {
            state.wanted = None;
        }
        state.level = state.wanted.or(level);
    }

    pub(crate) fn take_wanted(&self) -> Option<f32> {
        self.state().wanted.take()
    }
}

/// Corps de la requête qui règle le volume.
pub(crate) fn volume_body(level: f32) -> String {
    let decibels = if level <= 0.0 { MUTE_DB } else { (level.min(1.0) - 1.0) * RANGE_DB };
    format!("volume: {decibels:.6}\r\n")
}

/// Volume donné par l'appareil (« volume: -12.5 »).
pub(crate) fn parse_volume(body: &[u8]) -> Option<f32> {
    let text = std::str::from_utf8(body).ok()?;
    level_of(text.lines().find_map(|line| line.trim().strip_prefix("volume:"))?.trim().parse().ok()?)
}

pub(crate) fn level_of(decibels: f32) -> Option<f32> {
    decibels.is_finite().then(|| (decibels / RANGE_DB + 1.0).clamp(0.0, 1.0))
}

#[cfg(test)]
#[path = "airplay_volume_tests.rs"]
mod tests;
