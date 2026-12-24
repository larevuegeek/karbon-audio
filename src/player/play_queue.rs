//! File de lecture partagée : la liste des pistes, leur identifiant et le mode de
//! répétition. La poignée la modifie directement (identifiants rendus aussitôt) ; la sortie
//! y lit la navigation (suivante, précédente) ; le décodage y lit la piste à décoder après
//! celle qu'il termine.

use crate::decoder::{TrackId, TrackRange};
use crate::library::TrackRef;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Identifiant d'une entrée de la file, unique dans la vie du lecteur.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct QueueItemId(pub u64);

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct QueueItem {
    pub id: QueueItemId,
    pub path: PathBuf,
    /// Piste du fichier : `TrackId::WHOLE`, ou piste d'une image SACD.
    pub track: TrackId,
    /// Plage lue (piste d'une feuille CUE), `None` : toute la piste.
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub range: Option<TrackRange>,
}

impl From<&QueueItem> for TrackRef {
    fn from(item: &QueueItem) -> Self {
        Self { path: item.path.clone(), track: item.track, range: item.range }
    }
}

/// Répétition en fin de file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum RepeatMode {
    #[default]
    Off,
    /// La piste en cours, sans fin (enchaînée sans blanc avec elle-même).
    One,
    /// Toute la file, en boucle.
    All,
}

/// État de la file vu de l'extérieur.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct QueueSnapshot {
    pub items: Vec<QueueItem>,
    /// Entrée entendue (ou sur le point de l'être).
    pub current: Option<QueueItemId>,
    pub repeat: RepeatMode,
}

#[derive(Default)]
pub(super) struct QueueModel {
    pub items: Vec<QueueItem>,
    pub repeat: RepeatMode,
    /// Entrée entendue, tenue à jour par la sortie.
    pub current: Option<QueueItemId>,
    /// Incrémenté à chaque modification.
    pub revision: u64,
}

impl QueueModel {
    pub(super) fn index_of(&self, id: QueueItemId) -> Option<usize> {
        self.items.iter().position(|item| item.id == id)
    }

    /// Entrée qui suit `id` (ou celle qui a pris la place `hint` si `id` a été retiré),
    /// répétition comprise. `None` : fin de file.
    pub(super) fn after(&self, id: QueueItemId, hint: usize) -> Option<QueueItem> {
        if self.repeat == RepeatMode::One
            && let Some(index) = self.index_of(id)
        {
            return Some(self.items[index].clone());
        }
        let next = match self.index_of(id) {
            Some(index) => index + 1,
            None => hint,
        };
        match self.items.get(next) {
            Some(item) => Some(item.clone()),
            None if self.repeat == RepeatMode::All => self.items.first().cloned(),
            None => None,
        }
    }

    /// Entrée qui précède `id`, répétition de toute la file comprise.
    pub(super) fn before(&self, id: QueueItemId) -> Option<QueueItem> {
        let index = self.index_of(id)?;
        match index.checked_sub(1) {
            Some(previous) => self.items.get(previous).cloned(),
            None if self.repeat == RepeatMode::All => self.items.last().cloned(),
            None => None,
        }
    }

    pub(super) fn snapshot(&self) -> QueueSnapshot {
        QueueSnapshot { items: self.items.clone(), current: self.current, repeat: self.repeat }
    }
}

pub(super) type SharedQueue = Arc<Mutex<QueueModel>>;

pub(super) fn lock(queue: &SharedQueue) -> MutexGuard<'_, QueueModel> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}
