//! Côté temps réel de la sortie CoreAudio exclusive, sans appel système : une file sans
//! verrou entre `write` (producteur) et l'IOProc (consommateur), et le rendu d'un tampon de
//! l'IOProc. Ni allocation ni verrou dans `Renderer::render`. Compilé partout pour les tests.
//!
//! En DoP, le rendu pose lui-même le marqueur de chaque trame, musique ou silence : la
//! jonction entre les deux (manque de données, pause, vidage) ne casse jamais l'alternance
//! 0x05 / 0xFA, et le DAC reste verrouillé.

use super::dop_encoder::{DSD_SILENCE, dop_marker, dop_word_f32, restamp_dop_f32};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// File circulaire d'échantillons f32, un producteur et un consommateur, sans `unsafe` :
/// chaque case est un `AtomicU32` (accès relâchés), les index publient avec Release/Acquire.
pub struct SampleRing {
    slots: Box<[AtomicU32]>,
    mask: usize,
    /// Échantillons écrits depuis la création (écrit par le producteur seul).
    head: AtomicUsize,
    /// Échantillons lus depuis la création (écrit par le consommateur seul).
    tail: AtomicUsize,
}

impl SampleRing {
    /// Capacité arrondie à la puissance de deux supérieure (index qui bouclent sans erreur).
    pub fn new(min_samples: usize) -> Self {
        let capacity = min_samples.max(2).next_power_of_two();
        Self {
            slots: (0..capacity).map(|_| AtomicU32::new(0)).collect(),
            mask: capacity - 1,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    pub fn len(&self) -> usize {
        self.head.load(Ordering::Acquire).wrapping_sub(self.tail.load(Ordering::Acquire))
    }

    /// Producteur : position d'écriture courante.
    pub fn head(&self) -> usize {
        self.head.load(Ordering::Relaxed)
    }

    /// Producteur : copie ce qui tient ; renvoie le nombre d'échantillons écrits.
    pub fn push(&self, samples: &[f32]) -> usize {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        let free = self.capacity() - head.wrapping_sub(tail);
        let count = samples.len().min(free);
        for (index, &sample) in samples[..count].iter().enumerate() {
            self.slots[head.wrapping_add(index) & self.mask].store(sample.to_bits(), Ordering::Relaxed);
        }
        self.head.store(head.wrapping_add(count), Ordering::Release);
        count
    }

    /// Consommateur : lit au plus `max` échantillons, passés à `sink(index, valeur)`.
    pub fn pop_with(&self, max: usize, mut sink: impl FnMut(usize, f32)) -> usize {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        let count = head.wrapping_sub(tail).min(max);
        for index in 0..count {
            sink(index, f32::from_bits(self.slots[tail.wrapping_add(index) & self.mask].load(Ordering::Relaxed)));
        }
        self.tail.store(tail.wrapping_add(count), Ordering::Release);
        count
    }

    /// Consommateur : abandonne tout jusqu'à `position` (une ancienne valeur de `head`).
    pub fn discard_to(&self, position: usize) {
        let tail = self.tail.load(Ordering::Relaxed);
        if position.wrapping_sub(tail) <= self.capacity() {
            self.tail.store(position, Ordering::Release);
        }
    }
}

/// État partagé entre `write` et l'IOProc.
pub struct RenderShared {
    ring: SampleRing,
    channels: usize,
    /// L'IOProc puise dans la file ; sinon il joue du silence (avant amorçage, pause, après drain).
    consuming: AtomicBool,
    /// Vidage demandé : l'IOProc abandonne la file jusqu'à `flush_to` et remet le compteur à 0.
    flush_epoch: AtomicU32,
    flush_to: AtomicUsize,
    acked_epoch: AtomicU32,
    /// Trames de la file réellement rendues depuis l'ouverture ou le dernier vidage.
    rendered: AtomicU64,
    /// Appels de l'IOProc : preuve que le périphérique tourne.
    callbacks: AtomicU64,
}

impl RenderShared {
    pub fn new(channels: u16, capacity_frames: usize) -> Arc<Self> {
        let channels = usize::from(channels.max(1));
        Arc::new(Self {
            ring: SampleRing::new(capacity_frames.max(1) * channels),
            channels,
            consuming: AtomicBool::new(false),
            flush_epoch: AtomicU32::new(0),
            flush_to: AtomicUsize::new(0),
            acked_epoch: AtomicU32::new(0),
            rendered: AtomicU64::new(0),
            callbacks: AtomicU64::new(0),
        })
    }

    /// Trames entières que la file peut contenir.
    pub fn capacity_frames(&self) -> usize {
        self.ring.capacity() / self.channels
    }

    pub fn queued_frames(&self) -> usize {
        self.ring.len() / self.channels
    }

    pub fn free_frames(&self) -> usize {
        self.capacity_frames().saturating_sub(self.queued_frames())
    }

    /// Producteur : pousse des trames entières ; renvoie le nombre de trames écrites.
    pub fn push_frames(&self, samples: &[f32]) -> usize {
        let frames = (samples.len() / self.channels).min(self.free_frames());
        self.ring.push(&samples[..frames * self.channels]) / self.channels
    }

    pub fn set_consuming(&self, consuming: bool) {
        self.consuming.store(consuming, Ordering::Release);
    }

    pub fn is_consuming(&self) -> bool {
        self.consuming.load(Ordering::Acquire)
    }

    /// Producteur : demande l'abandon de tout ce qui est en file. Renvoie l'époque à attendre.
    pub fn request_flush(&self) -> u32 {
        self.consuming.store(false, Ordering::Release);
        self.flush_to.store(self.ring.head(), Ordering::Release);
        self.flush_epoch.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    }

    pub fn flush_done(&self, epoch: u32) -> bool {
        self.acked_epoch.load(Ordering::Acquire) == epoch
    }

    pub fn rendered_frames(&self) -> u64 {
        self.rendered.load(Ordering::Acquire)
    }

    pub fn callbacks(&self) -> u64 {
        self.callbacks.load(Ordering::Acquire)
    }
}

/// Consommateur, possédé par l'IOProc (un seul thread l'appelle).
pub struct Renderer {
    shared: Arc<RenderShared>,
    dop: bool,
    /// Prochain marqueur DoP : `true` = 0x05.
    next_first: bool,
    seen_epoch: u32,
}

impl Renderer {
    pub fn new(shared: Arc<RenderShared>, dop: bool) -> Self {
        Self { shared, dop, next_first: true, seen_epoch: 0 }
    }

    /// Remplit un tampon Float32 entrelacé de `out_channels` canaux : musique tant que la file
    /// en a, puis silence (silence DoP en DoP). Canaux en trop : zéro.
    pub fn render(&mut self, out: &mut [f32], out_channels: usize) {
        let shared = &*self.shared;
        let epoch = shared.flush_epoch.load(Ordering::Acquire);
        if epoch != self.seen_epoch {
            shared.ring.discard_to(shared.flush_to.load(Ordering::Acquire));
            shared.rendered.store(0, Ordering::Release);
            self.seen_epoch = epoch;
            shared.acked_epoch.store(epoch, Ordering::Release);
        }
        let out_channels = out_channels.max(1);
        let channels = shared.channels;
        let used = channels.min(out_channels);
        let frames = out.len() / out_channels;
        let mut music = 0;
        if shared.consuming.load(Ordering::Acquire) {
            music = (shared.ring.len() / channels).min(frames);
            if music > 0 {
                shared.ring.pop_with(music * channels, |index, sample| {
                    let (frame, channel) = (index / channels, index % channels);
                    if channel < used {
                        out[frame * out_channels + channel] = sample;
                    }
                });
            }
        }
        if self.dop {
            let silence = |marker| dop_word_f32(marker, DSD_SILENCE, DSD_SILENCE);
            for (frame, samples) in out.chunks_exact_mut(out_channels).enumerate() {
                let marker = dop_marker(self.next_first);
                self.next_first = !self.next_first;
                for sample in &mut samples[..used] {
                    *sample = if frame < music { restamp_dop_f32(*sample, marker) } else { silence(marker) };
                }
                samples[used..].fill(0.0);
            }
        } else {
            for (frame, samples) in out.chunks_exact_mut(out_channels).enumerate() {
                if frame < music {
                    samples[used..].fill(0.0);
                } else {
                    samples.fill(0.0);
                }
            }
        }
        // Reliquat qui ne forme pas une trame.
        out[frames * out_channels..].fill(0.0);
        if music > 0 {
            shared.rendered.fetch_add(music as u64, Ordering::AcqRel);
        }
        shared.callbacks.fetch_add(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
#[path = "coreaudio_render_tests.rs"]
mod tests;
