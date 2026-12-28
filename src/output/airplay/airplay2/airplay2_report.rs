//! Déroulé d'une connexion AirPlay 2, à montrer quand elle échoue. Ni clé ni code n'y sont
//! écrits.

use crate::output::airplay::airplay_session::LinkStats;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

const MAX_LINES: usize = 200;

/// Étape atteinte, ou celle qui a échoué.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize), serde(rename_all = "snake_case"))]
pub enum Airplay2Step {
    /// Joindre l'appareil.
    #[default]
    Connection,
    /// Association, avec ou sans code.
    Pairing,
    /// Configuration de la session et du flux.
    Setup,
    /// Horloge : refusée, ou jamais demandée par l'appareil.
    Clock,
    /// Envoi du son.
    Sound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct Airplay2Report {
    pub step: Airplay2Step,
    /// Dernière ouverture ratée.
    pub error: Option<String>,
    /// Déroulé daté, en français, pour un journal.
    pub log: Vec<String>,
    /// Questions d'horloge de l'appareil ; zéro : il ne pourra pas jouer en mesure.
    pub clock_requests: u64,
    pub packets_sent: u64,
    /// Paquets perdus en route, renvoyés à la demande de l'appareil.
    pub packets_resent: u64,
}

#[derive(Default)]
struct State {
    step: Airplay2Step,
    error: Option<String>,
    log: Vec<String>,
    started: Option<Instant>,
    stats: Arc<LinkStats>,
}

#[derive(Clone, Default)]
pub(crate) struct Journal(Arc<Mutex<State>>);

impl Journal {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Nouvelle connexion : compteurs neufs.
    pub(super) fn restart(&self) -> Arc<LinkStats> {
        let stats = Arc::new(LinkStats::default());
        *self.state() = State { started: Some(Instant::now()), stats: Arc::clone(&stats), ..State::default() };
        stats
    }

    pub(super) fn step(&self, step: Airplay2Step) {
        self.state().step = step;
    }

    pub(super) fn log(&self, line: impl AsRef<str>) {
        let mut state = self.state();
        let elapsed = state.started.get_or_insert_with(Instant::now).elapsed().as_secs_f64();
        if state.log.len() < MAX_LINES {
            // Texte venu en partie du réseau : ni saut de ligne ni caractère de commande.
            let line: String = line.as_ref().chars().filter(|letter| !letter.is_control()).take(400).collect();
            state.log.push(format!("[{elapsed:6.2} s] {line}"));
        }
    }

    pub(super) fn failed(&self, error: &str) {
        self.log(format!("échec : {error}"));
        self.state().error = Some(error.to_string());
    }

    pub(crate) fn report(&self) -> Airplay2Report {
        let state = self.state();
        let count = |value: &std::sync::atomic::AtomicU64| value.load(Ordering::Relaxed);
        let (clock_requests, packets_sent) = (count(&state.stats.clock), count(&state.stats.sent));
        let step = if state.step == Airplay2Step::Clock && clock_requests > 0 { Airplay2Step::Sound } else { state.step };
        Airplay2Report { step, error: state.error.clone(), log: state.log.clone(), clock_requests, packets_sent, packets_resent: count(&state.stats.resent) }
    }
}
