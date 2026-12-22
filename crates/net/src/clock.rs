//! The time a node gives its session: stall and rejoin deadlines are judged by it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A monotonic clock. A node reads it on every heartbeat tick and after every change and
/// passes it to its session ([`Session::observe`](cipher_cards_session::Session::observe)).
pub trait Clock: Send + Sync + 'static {
    /// The time since an arbitrary fixed start.
    fn now(&self) -> Duration;
}

/// The OS monotonic clock, counted from when it was made.
#[derive(Clone, Copy, Debug)]
pub struct SystemClock(Instant);

impl SystemClock {
    /// A clock starting now.
    pub fn new() -> Self {
        SystemClock(Instant::now())
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

/// A clock that moves only when told to, shared by its clones: tests advance every node's
/// time at once to cross a deadline.
#[derive(Clone, Debug, Default)]
pub struct ManualClock(Arc<AtomicU64>);

impl ManualClock {
    /// A clock at zero.
    pub fn new() -> Self {
        Self::default()
    }

    /// Moves the clock forward by `by` (whole milliseconds; saturating).
    pub fn advance(&self, by: Duration) {
        let ms = u64::try_from(by.as_millis()).unwrap_or(u64::MAX);
        let mut now = self.0.load(Ordering::SeqCst);
        while let Err(seen) = self.0.compare_exchange_weak(
            now,
            now.saturating_add(ms),
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            now = seen;
        }
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Duration {
        Duration::from_millis(self.0.load(Ordering::SeqCst))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_clocks_share_their_time() {
        let a = ManualClock::new();
        let b = a.clone();
        assert_eq!(b.now(), Duration::ZERO);
        a.advance(Duration::from_secs(61));
        assert_eq!(b.now(), Duration::from_secs(61));
        let system = SystemClock::new();
        assert!(system.now() <= system.now());
    }
}
