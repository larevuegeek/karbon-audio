//! File circulaire sans verrou à un producteur et un consommateur (SPSC).
//!
//! Capacité fixe, emplacements alloués une fois. Le producteur n'écrit que `tail`, le
//! consommateur que `head` : un `push` ou un `pop` est un accès à un emplacement et une
//! écriture atomique, sans attente ni appel système. La publication suit le protocole
//! classique : l'élément est écrit, puis l'indice est publié avec `Release` ; l'autre côté
//! lit l'indice avec `Acquire` avant de toucher l'élément.

use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Shared<T> {
    slots: Box<[UnsafeCell<MaybeUninit<T>>]>,
    /// Prochain emplacement à lire (écrit par le consommateur seul).
    head: AtomicUsize,
    /// Prochain emplacement à écrire (écrit par le producteur seul).
    tail: AtomicUsize,
}

// Chaque emplacement n'est touché que par un côté à la fois (protocole head/tail).
unsafe impl<T: Send> Sync for Shared<T> {}

impl<T> Drop for Shared<T> {
    fn drop(&mut self) {
        let (head, tail) = (*self.head.get_mut(), *self.tail.get_mut());
        let mut index = head;
        while index != tail {
            // Éléments publiés et jamais lus : à libérer.
            unsafe { self.slots[index % self.slots.len()].get_mut().assume_init_drop() };
            index = index.wrapping_add(1);
        }
    }
}

pub(super) struct Producer<T> {
    shared: Arc<Shared<T>>,
}

pub(super) struct Consumer<T> {
    shared: Arc<Shared<T>>,
}

/// File de `capacity` éléments au plus.
pub(super) fn spsc_queue<T: Send>(capacity: usize) -> (Producer<T>, Consumer<T>) {
    let capacity = capacity.max(1);
    let slots = (0..capacity).map(|_| UnsafeCell::new(MaybeUninit::uninit())).collect();
    let shared = Arc::new(Shared { slots, head: AtomicUsize::new(0), tail: AtomicUsize::new(0) });
    (Producer { shared: Arc::clone(&shared) }, Consumer { shared })
}

impl<T: Send> Producer<T> {
    /// Ajoute un élément ; le rend s'il n'y a plus de place.
    pub(super) fn push(&mut self, value: T) -> Result<(), T> {
        let shared = &*self.shared;
        let tail = shared.tail.load(Ordering::Relaxed);
        let head = shared.head.load(Ordering::Acquire);
        if tail.wrapping_sub(head) >= shared.slots.len() {
            return Err(value);
        }
        // L'emplacement est libre : le consommateur l'a quitté (head lu en Acquire).
        unsafe { (*shared.slots[tail % shared.slots.len()].get()).write(value) };
        shared.tail.store(tail.wrapping_add(1), Ordering::Release);
        Ok(())
    }
}

impl<T: Send> Consumer<T> {
    pub(super) fn pop(&mut self) -> Option<T> {
        let shared = &*self.shared;
        let head = shared.head.load(Ordering::Relaxed);
        let tail = shared.tail.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        // Élément publié par le producteur (tail lu en Acquire).
        let value = unsafe { (*shared.slots[head % shared.slots.len()].get()).assume_init_read() };
        shared.head.store(head.wrapping_add(1), Ordering::Release);
        Some(value)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        let shared = &*self.shared;
        shared.tail.load(Ordering::Acquire).wrapping_sub(shared.head.load(Ordering::Relaxed))
    }
}

#[cfg(test)]
#[path = "spsc_queue_tests.rs"]
mod tests;
