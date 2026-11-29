//! Diffusion des événements du lecteur à plusieurs abonnés (un par client WebSocket, par
//! exemple). Chaque abonnement a sa propre file ; on l'attend de façon bloquante, avec un
//! délai, ou dans du code `async` (`next().await`), sans dépendre d'un runtime : l'abonné
//! enregistre son `Waker`, la diffusion le réveille.

use super::PlayerEvent;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

/// Événements gardés au plus par un abonné qui ne lit pas (les plus anciens sont perdus).
const MAX_PENDING: usize = 1024;

#[derive(Default)]
struct Inbox {
    events: VecDeque<PlayerEvent>,
    waker: Option<Waker>,
    closed: bool,
}

#[derive(Default)]
struct Mailbox {
    inbox: Mutex<Inbox>,
    ready: Condvar,
}

/// Point de diffusion, partagé par les threads du lecteur.
#[derive(Default)]
pub(super) struct EventHub {
    subscribers: Mutex<Vec<Weak<Mailbox>>>,
}

impl EventHub {
    pub(super) fn subscribe(&self) -> EventSubscription {
        let mailbox = Arc::new(Mailbox::default());
        self.subscribers.lock().unwrap_or_else(PoisonError::into_inner).push(Arc::downgrade(&mailbox));
        EventSubscription { mailbox }
    }

    pub(super) fn publish(&self, event: PlayerEvent) {
        let mut subscribers = self.subscribers.lock().unwrap_or_else(PoisonError::into_inner);
        subscribers.retain(|subscriber| {
            let Some(mailbox) = subscriber.upgrade() else { return false };
            let mut inbox = mailbox.inbox.lock().unwrap_or_else(PoisonError::into_inner);
            if inbox.events.len() >= MAX_PENDING {
                inbox.events.pop_front();
            }
            inbox.events.push_back(event.clone());
            if let Some(waker) = inbox.waker.take() {
                waker.wake();
            }
            mailbox.ready.notify_all();
            true
        });
    }

    /// Le lecteur s'arrête : les attentes se terminent.
    pub(super) fn close(&self) {
        for subscriber in self.subscribers.lock().unwrap_or_else(PoisonError::into_inner).drain(..) {
            if let Some(mailbox) = subscriber.upgrade() {
                let mut inbox = mailbox.inbox.lock().unwrap_or_else(PoisonError::into_inner);
                inbox.closed = true;
                if let Some(waker) = inbox.waker.take() {
                    waker.wake();
                }
                mailbox.ready.notify_all();
            }
        }
    }
}

/// Abonnement aux événements du lecteur (`Send` : à déplacer dans une tâche ou un thread).
pub struct EventSubscription {
    mailbox: Arc<Mailbox>,
}

impl EventSubscription {
    /// Événement en attente, sans bloquer.
    pub fn try_next(&self) -> Option<PlayerEvent> {
        self.mailbox.inbox.lock().unwrap_or_else(PoisonError::into_inner).events.pop_front()
    }

    /// Attend un événement au plus `timeout` ; `None` à l'expiration ou à l'arrêt du lecteur.
    pub fn next_timeout(&self, timeout: Duration) -> Option<PlayerEvent> {
        let deadline = Instant::now() + timeout;
        let mut inbox = self.mailbox.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(event) = inbox.events.pop_front() {
                return Some(event);
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            if inbox.closed {
                return None;
            }
            inbox = self.mailbox.ready.wait_timeout(inbox, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Attend le prochain événement dans du code `async` (tokio ou autre) ; `None` quand le
    /// lecteur est arrêté.
    // Un futur, comme `StreamExt::next` : `while let Some(event) = events.next().await`.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> NextEvent<'_> {
        NextEvent { subscription: self }
    }
}

/// Futur de [`EventSubscription::next`].
pub struct NextEvent<'a> {
    subscription: &'a mut EventSubscription,
}

impl Future for NextEvent<'_> {
    type Output = Option<PlayerEvent>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let mut inbox = self.subscription.mailbox.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(event) = inbox.events.pop_front() {
            return Poll::Ready(Some(event));
        }
        if inbox.closed {
            return Poll::Ready(None);
        }
        inbox.waker = Some(context.waker().clone());
        Poll::Pending
    }
}
