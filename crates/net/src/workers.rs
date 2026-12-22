//! [`Workers`]: the threads a node's shuffle proofs run on when
//! [`NetConfig::parallel_proofs`](crate::NetConfig::parallel_proofs) is on.

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;

use cipher_cards_session::{Executor, Sequential};

/// The executor of a node's session: [`Workers::available`] with parallel proofs on,
/// [`Sequential`] (no thread started) with them off. Proofs are the same bytes either way.
pub(crate) fn proof_executor(parallel: bool) -> Arc<dyn Executor> {
    if parallel {
        Arc::new(Workers::available())
    } else {
        Arc::new(Sequential)
    }
}

/// Runs a shuffle proof's rounds on up to this many threads with [`std::thread::scope`]:
/// the calling thread plus helpers started per proof, all taking the next round from a
/// shared counter. Proofs and verdicts are the same bytes as with [`Sequential`]; only the
/// wall time changes. A helper the OS refuses to start is skipped and its share runs on
/// the remaining threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Workers {
    threads: NonZeroUsize,
}

impl Workers {
    /// Up to `threads` threads per proof (1 runs every round on the calling thread).
    pub(crate) fn new(threads: NonZeroUsize) -> Self {
        Workers { threads }
    }

    /// One thread per core the OS reports ([`std::thread::available_parallelism`]), or 1
    /// when it cannot tell.
    pub(crate) fn available() -> Self {
        Self::new(thread::available_parallelism().unwrap_or(NonZeroUsize::MIN))
    }
}

impl Executor for Workers {
    fn run(&self, jobs: usize, job: &(dyn Fn(usize) + Sync)) {
        let helpers = self.threads.get().min(jobs).saturating_sub(1);
        if helpers == 0 {
            (0..jobs).for_each(job);
            return;
        }
        let next = AtomicUsize::new(0);
        let work = || loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            if i >= jobs {
                break;
            }
            job(i);
        };
        thread::scope(|s| {
            for _ in 0..helpers {
                if thread::Builder::new().spawn_scoped(s, work).is_err() {
                    break;
                }
            }
            work();
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU32;
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn every_job_runs_exactly_once_on_any_number_of_threads() {
        for threads in [1, 2, 8] {
            let workers = Workers::new(NonZeroUsize::new(threads).unwrap());
            for jobs in [0, 1, 7, 64] {
                let runs: Vec<AtomicU32> = (0..jobs).map(|_| AtomicU32::new(0)).collect();
                workers.run(jobs, &|i| {
                    runs[i].fetch_add(1, Ordering::Relaxed);
                });
                assert!(runs.iter().all(|r| r.load(Ordering::Relaxed) == 1));
            }
        }
        assert!(Workers::available().threads.get() >= 1);
    }

    #[test]
    fn proofs_off_run_in_order_on_the_calling_thread() {
        let caller = thread::current().id();
        let seen = Mutex::new(Vec::new());
        proof_executor(false).run(16, &|i| {
            assert_eq!(thread::current().id(), caller);
            seen.lock().unwrap().push(i);
        });
        assert_eq!(seen.into_inner().unwrap(), (0..16).collect::<Vec<_>>());

        // On: every round runs once, on helpers too when the machine has more than a core.
        let helpers = AtomicU32::new(0);
        let runs: Vec<AtomicU32> = (0..64).map(|_| AtomicU32::new(0)).collect();
        proof_executor(true).run(64, &|i| {
            runs[i].fetch_add(1, Ordering::Relaxed);
            if thread::current().id() != caller {
                helpers.fetch_add(1, Ordering::Relaxed);
            }
            thread::sleep(std::time::Duration::from_millis(1));
        });
        assert!(runs.iter().all(|r| r.load(Ordering::Relaxed) == 1));
        let cores = Workers::available().threads.get();
        assert_eq!(helpers.load(Ordering::Relaxed) > 0, cores > 1);
    }
}
