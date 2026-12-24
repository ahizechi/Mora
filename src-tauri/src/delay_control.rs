//! Serializes changes to the relay delay with relay replacement.
use std::sync::atomic::{AtomicI64, Ordering};
use streamshift_core::config::HARD_CAP_MAX_DELAY_SECS;
use tokio::sync::{Mutex, MutexGuard};

pub(crate) struct DelayControl {
    transition: Mutex<()>,
    /// The delay last selected on Live (saved as `add_delay`), reported as the snapshot's target.
    /// Shortcuts apply their own fixed amounts.
    chosen: AtomicI64,
}

impl Default for DelayControl {
    fn default() -> Self {
        Self {
            transition: Mutex::new(()),
            chosen: AtomicI64::new(30),
        }
    }
}

impl DelayControl {
    pub(crate) async fn lock(&self) -> MutexGuard<'_, ()> {
        self.transition.lock().await
    }

    #[cfg(test)]
    pub(crate) fn chosen(&self) -> i64 {
        self.chosen.load(Ordering::Relaxed)
    }

    pub(crate) fn set_chosen(&self, secs: i64) {
        self.chosen.store(
            secs.clamp(0, i64::from(HARD_CAP_MAX_DELAY_SECS)),
            Ordering::Relaxed,
        );
    }
}
