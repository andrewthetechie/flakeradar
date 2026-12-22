//! A bound on expensive work run on the blocking pool.

// Rust guideline compliant 2026-07-21

use std::sync::Arc;

use tokio::sync::Semaphore;

/// How much work runs at once; for Argon2 about 80 MiB at the peak.
const RUNNING: usize = 4;

/// How much more may wait for a turn. Each wait is tens of milliseconds, so a
/// full queue clears in under a second; more would only make real users wait
/// behind a flood.
const WAITING: usize = 32;

/// Why work was not done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateError {
    /// The queue is full.
    Busy,
    /// The blocking task died.
    Task,
}

/// Runs a few pieces of work at a time and refuses more than a short queue.
#[derive(Debug, Clone)]
pub struct Gate {
    admitted: Arc<Semaphore>,
    running: Arc<Semaphore>,
}

impl Default for Gate {
    fn default() -> Self {
        Self::with_capacity(RUNNING + WAITING)
    }
}

impl Gate {
    /// A gate that holds at most `capacity` pieces of work, running or waiting.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            admitted: Arc::new(Semaphore::new(capacity)),
            running: Arc::new(Semaphore::new(RUNNING)),
        }
    }

    /// Runs `work` on the blocking pool when its turn comes.
    ///
    /// # Errors
    ///
    /// Returns [`GateError`] when the queue is full or the work dies.
    pub async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, GateError> {
        let admitted = Arc::clone(&self.admitted)
            .try_acquire_owned()
            .map_err(|_full| GateError::Busy)?;
        let running = Arc::clone(&self.running)
            .acquire_owned()
            .await
            .map_err(|_closed| GateError::Task)?;
        tokio::task::spawn_blocking(move || {
            // The permits travel with the work, so a dropped request does not
            // free them while its work is still running.
            let _permits = (admitted, running);
            work()
        })
        .await
        .map_err(|_join| GateError::Task)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::{Gate, GateError, RUNNING, WAITING};

    #[tokio::test]
    async fn a_full_queue_refuses_more_work_until_some_finishes() {
        let gate = Gate::default();
        let (release, blocked) = mpsc::channel::<()>();
        let blocked = std::sync::Arc::new(std::sync::Mutex::new(blocked));
        let mut held = tokio::task::JoinSet::new();
        for _ in 0..RUNNING + WAITING {
            let (gate, blocked) = (gate.clone(), std::sync::Arc::clone(&blocked));
            let _ = held.spawn(async move {
                gate.run(move || {
                    let _ = blocked.lock().map(|channel| channel.recv());
                })
                .await
            });
        }
        while gate.admitted.available_permits() > 0 {
            tokio::task::yield_now().await;
        }
        assert_eq!(gate.run(|| ()).await, Err(GateError::Busy));
        assert_eq!(
            gate.running.available_permits(),
            0,
            "no more than {RUNNING}"
        );
        drop(release);
        while let Some(done) = held.join_next().await {
            assert_eq!(done.expect("the task runs"), Ok(()));
        }
        assert_eq!(gate.run(|| ()).await, Ok(()));
    }
}
