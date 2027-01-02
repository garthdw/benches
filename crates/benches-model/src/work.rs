//! Background work and debounced lookup helpers shared across palette, panel, and plugins.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, TryRecvError};
use std::time::Duration;

use anyhow::anyhow;
use benches_core::LogErr;
use benches_core::process::Cancel;
use rune::{Tx, WakeKey, Waker};

/// Waits for typing to pause, as a lookup starts a login shell.
const LOOKUP_DEBOUNCE: Duration = Duration::from_millis(250);

/// Something found for a query off the UI thread, such as the jump command's folder for the
/// command centre's text.
pub struct Lookup<K, T> {
    /// What is looked up, if anything.
    pub query: Option<K>,
    /// When to start the lookup, once typing pauses.
    pub due: Option<f64>,
    pub pending: Option<mpsc::Receiver<Option<T>>>,
    cancel: Cancel,
    pub found: Option<T>,
}

impl<K, T> Default for Lookup<K, T> {
    fn default() -> Self {
        Self {
            query: None,
            due: None,
            pending: None,
            cancel: Cancel::default(),
            found: None,
        }
    }
}

impl<K: PartialEq + Clone, T> Lookup<K, T> {
    /// Follows `query`, cancelling the lookup a change supersedes, and calls `start` once typing
    /// pauses to begin looking it up off the UI thread. `wake` is this lookup's own, so each
    /// keystroke moves the pause's wake instead of adding one. The lookup may answer more than
    /// once, as it learns more, until it drops its sender, and the latest answer is `found`.
    /// Returns whether `found` changed.
    pub fn poll(
        &mut self,
        query: Option<K>,
        now: f64,
        wake: WakeKey,
        tx: &mut Tx,
        start: impl FnOnce(K, Cancel) -> mpsc::Receiver<Option<T>>,
    ) -> bool {
        let mut changed = false;
        if query != self.query {
            changed = self.found.take().is_some();
            self.pending = None;
            self.cancel.cancel().log_err("cancel lookup");
            self.due = if query.is_some() {
                tx.wake_after_key(wake, LOOKUP_DEBOUNCE);
                Some(now + LOOKUP_DEBOUNCE.as_secs_f64())
            } else {
                tx.cancel_wake(wake);
                None
            };
            self.query = query;
        }
        if self.due.is_some_and(|due| now >= due)
            && let Some(query) = self.query.clone()
        {
            self.due = None;
            self.cancel = Cancel::default();
            self.pending = Some(start(query, self.cancel.clone()));
        }
        while let Some(pending) = &self.pending {
            match pending.try_recv() {
                Ok(found) => {
                    self.found = found;
                    changed = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => self.pending = None,
            }
        }
        changed
    }

    /// Whether it waits for typing to pause or for an answer.
    pub fn is_active(&self) -> bool {
        self.due.is_some() || self.pending.is_some()
    }

    /// Takes `query` as looked up already, by what holds its answer.
    pub fn looked_up(&mut self, query: K) {
        self.query = Some(query);
    }

    pub fn clear(&mut self) {
        self.query = None;
        self.due = None;
        self.pending = None;
        self.cancel.cancel().log_err("cancel lookup");
        self.found = None;
    }
}

/// Ends the work it was handed to once whatever holds it goes, as the answer then has nowhere
/// to go.
#[derive(Default)]
pub struct CancelOnDrop(pub Cancel);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel().log_err("cancel running action");
    }
}

/// Runs `work` off the UI thread, then wakes the window to take its answer, or to find the
/// channel closed should `work` panic.
pub fn spawn_waking<T: Send + 'static>(
    waker: Option<Waker>,
    work: impl FnOnce() -> T + Send + 'static,
) -> mpsc::Receiver<T> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        // Nothing `work` held is used after a panic, which the panic hook has already logged.
        let wanted = match catch_unwind(AssertUnwindSafe(work)) {
            Ok(answer) => sender.send(answer).is_ok(),
            Err(_) => {
                drop(sender);
                true
            }
        };
        if wanted && let Some(waker) = waker {
            waker();
        }
    });
    receiver
}

/// The answer of a `spawn_waking` worker, once it has come, or an error if the worker died
/// without one.
pub fn try_answer<T>(pending: &mpsc::Receiver<anyhow::Result<T>>) -> Option<anyhow::Result<T>> {
    match pending.try_recv() {
        Ok(answer) => Some(answer),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(Err(anyhow!("Benches hit an internal error"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dead_worker<T>() -> mpsc::Receiver<T> {
        let (_, receiver) = mpsc::channel();
        receiver
    }

    #[test]
    fn a_lookup_whose_worker_died_finds_nothing() {
        let mut lookup = Lookup::<String, Vec<std::path::PathBuf>> {
            pending: Some(dead_worker()),
            ..Lookup::default()
        };
        let changed = lookup.poll(None, 0.0, WakeKey::new(1), &mut Tx::default(), |_, _| {
            dead_worker()
        });
        assert!(!changed);
        assert!(lookup.pending.is_none());
        assert_eq!(lookup.found, None);
    }

    #[test]
    fn a_worker_that_panics_wakes_the_window_once_its_channel_is_closed() {
        let (woken, wakes) = mpsc::channel();
        let waker: Waker = std::sync::Arc::new(move || woken.send(()).unwrap());
        let answer = spawn_waking::<()>(Some(waker), || panic!("the worker dies"));
        wakes.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(answer.try_recv(), Err(TryRecvError::Disconnected));
    }
}
