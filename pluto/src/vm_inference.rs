use anyhow::{Context, Result};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub const MEMORY_CONTEXT_TOKENS: usize = 4096;

/// Serializes inference requests and gives queued foreground memory work priority.
pub struct InferenceCoordinator {
    gate: Arc<Semaphore>,
    stm_waiters: AtomicUsize,
}

impl InferenceCoordinator {
    pub fn new() -> Self {
        Self {
            gate: Arc::new(Semaphore::new(1)),
            stm_waiters: AtomicUsize::new(0),
        }
    }

    pub async fn acquire_stm(&self) -> Result<OwnedSemaphorePermit> {
        let _waiting = Waiter::new(&self.stm_waiters);
        self.gate
            .clone()
            .acquire_owned()
            .await
            .context("Memory inference gate closed")
    }

    pub async fn acquire_ltm(&self) -> Result<OwnedSemaphorePermit> {
        loop {
            let permit = self
                .gate
                .clone()
                .acquire_owned()
                .await
                .context("Memory inference gate closed")?;
            if self.stm_waiters.load(Ordering::Acquire) == 0 {
                return Ok(permit);
            }
            drop(permit);
            tokio::task::yield_now().await;
        }
    }
}

struct Waiter<'a>(&'a AtomicUsize);

impl<'a> Waiter<'a> {
    fn new(waiters: &'a AtomicUsize) -> Self {
        waiters.fetch_add(1, Ordering::AcqRel);
        Self(waiters)
    }
}

impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
