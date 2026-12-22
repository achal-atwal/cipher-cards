//! [`Executor`]: how a shuffle proof's independent rounds are run.
//!
//! The rounds of a cut-and-choose proof touch only their own data until they are absorbed
//! into the Fiat–Shamir transcript, so a caller may run them on several cores. The dealer
//! itself starts no thread: it hands the rounds to an executor and absorbs the results in
//! round order, so proofs are byte-identical whatever runs them. The default,
//! [`Sequential`], runs them in order on the calling thread.

use std::fmt;
use std::sync::{Arc, OnceLock};

/// Runs a batch of independent jobs, possibly on several threads.
pub trait Executor: Send + Sync {
    /// Runs `job(i)` once for every `i` in `0..jobs`, in any order and on any threads, and
    /// returns when every job is done. A job that panics may propagate the panic.
    fn run(&self, jobs: usize, job: &(dyn Fn(usize) + Sync));
}

impl fmt::Debug for dyn Executor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Executor(..)")
    }
}

/// Runs every job in order on the calling thread: the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sequential;

impl Executor for Sequential {
    fn run(&self, jobs: usize, job: &(dyn Fn(usize) + Sync)) {
        (0..jobs).for_each(job);
    }
}

/// The executor a dealer or verifier starts with: [`Sequential`]. This crate's own tests
/// run on worker threads instead, so every dealer test also covers the parallel path.
pub(crate) fn default_executor() -> Arc<dyn Executor> {
    #[cfg(test)]
    {
        Arc::new(testing::Threads(4))
    }
    #[cfg(not(test))]
    {
        Arc::new(Sequential)
    }
}

/// `f(i)` for every `i` in `0..n`, run through `executor`, in index order. A job the
/// executor skipped is run here, so a faulty executor cannot change the result.
pub(crate) fn map<T: Send + Sync>(
    executor: &dyn Executor,
    n: usize,
    f: impl Fn(usize) -> T + Sync,
) -> Vec<T> {
    let slots: Vec<OnceLock<T>> = (0..n).map(|_| OnceLock::new()).collect();
    executor.run(n, &|i| {
        if let Some(slot) = slots.get(i) {
            let _ = slot.set(f(i));
        }
    });
    slots
        .into_iter()
        .enumerate()
        .map(|(i, slot)| slot.into_inner().unwrap_or_else(|| f(i)))
        .collect()
}

#[cfg(test)]
pub(crate) mod testing {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::Executor;

    /// Runs jobs on this many scoped threads (tests only; the crate itself starts none).
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct Threads(pub(crate) usize);

    impl Executor for Threads {
        fn run(&self, jobs: usize, job: &(dyn Fn(usize) + Sync)) {
            let next = AtomicUsize::new(0);
            let work = || loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= jobs {
                    break;
                }
                job(i);
            };
            std::thread::scope(|s| {
                for _ in 1..self.0.min(jobs) {
                    s.spawn(work);
                }
                work();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::testing::Threads;
    use super::*;

    /// Runs only the even jobs.
    struct Lazy;

    impl Executor for Lazy {
        fn run(&self, jobs: usize, job: &(dyn Fn(usize) + Sync)) {
            (0..jobs).step_by(2).for_each(job);
        }
    }

    #[test]
    fn map_keeps_index_order_and_runs_each_job_once() {
        for executor in [
            &Sequential as &dyn Executor,
            &Threads(1),
            &Threads(3),
            &Lazy,
        ] {
            let calls = AtomicUsize::new(0);
            let squares = map(executor, 50, |i| {
                calls.fetch_add(1, Ordering::Relaxed);
                i * i
            });
            assert_eq!(squares, (0..50).map(|i| i * i).collect::<Vec<_>>());
            assert_eq!(calls.load(Ordering::Relaxed), 50);
        }
        assert!(map(&Threads(4), 0, |i| i).is_empty());
    }
}
