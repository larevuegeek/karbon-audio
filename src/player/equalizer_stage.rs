//! Égaliseur du thread de sortie : construit pour le format joué, appliqué avant le volume.
//! Un changement de réglage fait jouer l'ancienne et la nouvelle chaîne ensemble pendant
//! 20 ms, en fondu de l'une vers l'autre (un curseur déplacé ne claque pas). Le DSD n'est
//! jamais égalisé : il reste bit-perfect.

use crate::decoder::{AudioSpec, SampleFormat};
use crate::dsp::{Equalizer, EqualizerSettings};

const TRANSITION_MILLIS: u32 = 20;

struct Transition {
    /// Chaîne précédente (`None` : signal intact).
    from: Option<Equalizer>,
    elapsed: usize,
    total: usize,
}

#[derive(Default)]
pub(super) struct EqualizerStage {
    settings: Option<EqualizerSettings>,
    /// Format pour lequel la chaîne est construite (fréquence, canaux).
    format: Option<(u32, usize)>,
    /// Chaîne en service (`None` : neutre, DSD ou rien de réglé).
    current: Option<Equalizer>,
    transition: Option<Transition>,
    /// Copie du signal pendant une transition.
    dry: Vec<Vec<f32>>,
}

impl EqualizerStage {
    pub(super) fn new(settings: Option<EqualizerSettings>) -> Self {
        Self { settings, ..Self::default() }
    }

    fn build(&self, format: (u32, usize)) -> Option<Equalizer> {
        let settings = self.settings.as_ref()?;
        let equalizer = Equalizer::new(settings, format.0, format.1);
        (!equalizer.is_neutral()).then_some(equalizer)
    }

    /// Nouveaux réglages : fondu de l'ancienne chaîne vers la nouvelle.
    pub(super) fn set(&mut self, settings: Option<EqualizerSettings>) {
        self.settings = settings;
        let Some(format) = self.format else { return };
        let next = self.build(format);
        if next.is_none() && self.current.is_none() {
            return;
        }
        let from = self.current.take();
        self.current = next;
        let total = ((u64::from(format.0) * u64::from(TRANSITION_MILLIS) / 1000) as usize).max(1);
        self.transition = Some(Transition { from, elapsed: 0, total });
    }

    /// Prépare la chaîne pour le format joué ; vrai si le signal doit passer par elle.
    pub(super) fn prepare(&mut self, spec: AudioSpec) -> bool {
        if spec.format == SampleFormat::Dsd {
            return false;
        }
        let format = (spec.sample_rate, usize::from(spec.channels));
        if self.format != Some(format) {
            // Nouveau format : la sortie a été rouverte, pas de continuité à préserver.
            self.format = Some(format);
            self.current = self.build(format);
            self.transition = None;
        }
        self.current.is_some() || self.transition.is_some()
    }

    /// Égaliseur appliqué au format en cours (faux en DSD ou avec des réglages neutres).
    pub(super) fn is_active(&self, spec: Option<AudioSpec>) -> bool {
        spec.is_some_and(|spec| spec.format != SampleFormat::Dsd) && self.current.is_some()
    }

    /// Discontinuité (déplacement, arrêt) : mémoire des filtres effacée, transition finie.
    pub(super) fn reset(&mut self) {
        if let Some(equalizer) = self.current.as_mut() {
            equalizer.reset();
        }
        self.transition = None;
    }

    /// Filtre les `frames` premières trames.
    pub(super) fn process(&mut self, planes: &mut [Vec<f32>], frames: usize) {
        let Some(transition) = self.transition.as_mut() else {
            if let Some(equalizer) = self.current.as_mut() {
                equalizer.process_planes(planes, frames);
            }
            return;
        };
        self.dry.resize_with(planes.len(), Vec::new);
        for (dry, plane) in self.dry.iter_mut().zip(planes.iter()) {
            dry.clear();
            dry.extend_from_slice(&plane[..frames]);
        }
        if let Some(from) = transition.from.as_mut() {
            from.process_planes(planes, frames);
        }
        if let Some(to) = self.current.as_mut() {
            to.process_planes(&mut self.dry, frames);
        }
        let (start, total) = (transition.elapsed, transition.total);
        for (plane, wet) in planes.iter_mut().zip(&self.dry) {
            for (index, (sample, &target)) in plane[..frames].iter_mut().zip(wet).enumerate() {
                let weight = ((start + index) as f32 / total as f32).min(1.0);
                *sample += (target - *sample) * weight;
            }
        }
        transition.elapsed += frames;
        if transition.elapsed >= total {
            self.transition = None;
        }
    }
}
