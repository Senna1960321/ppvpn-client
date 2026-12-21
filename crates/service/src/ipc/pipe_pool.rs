//! Synchronous pipe handles stay synchronous for frame I/O. Waiting for a
//! client and authenticating it are separate jobs on Tokio's blocking pool.

use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;

// Leave capacity for a burst even when several connects finish together.
pub(super) const LISTENERS: usize = 32;

pub(super) struct Pool<T> {
    pending: JoinSet<(T, bool)>,
    retry: Option<tokio::time::Instant>,
    inflight: Arc<Semaphore>,
}

impl<T: Send + 'static> Pool<T> {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            pending: JoinSet::new(),
            retry: None,
            inflight: Arc::new(Semaphore::new(limit)),
        }
    }

    pub(super) fn listen(&mut self, mut pipe: T, connect: fn(&mut T) -> bool) {
        self.pending.spawn_blocking(move || {
            let ok = connect(&mut pipe);
            (pipe, ok)
        });
    }

    pub(super) async fn accept(&mut self) -> anyhow::Result<(T, bool)> {
        Ok(self
            .pending
            .join_next()
            .await
            .expect("active pipe listener")?)
    }

    // A completed task retains its pipe in the JoinSet until joined.
    // During a refill failure drain the backlog except for the last handle.
    // Keep the retry deadline across calls so a busy pool still recovers.
    pub(super) async fn next(
        &mut self,
        mut make: impl FnMut() -> Option<T>,
        connect: fn(&mut T) -> bool,
    ) -> anyhow::Result<(T, bool)> {
        loop {
            if let Some(deadline) = self.retry {
                tokio::select! {
                    biased;
                    _ = tokio::time::sleep_until(deadline) => self.retry = None,
                    ready = self.accept(), if self.pending.len() > 1 => return ready,
                }
            }
            while self.pending.len() < LISTENERS {
                let Some(pipe) = make() else {
                    self.retry =
                        Some(tokio::time::Instant::now() + std::time::Duration::from_millis(200));
                    break;
                };
                self.listen(pipe, connect);
            }
            if self.retry.is_none() {
                return self.accept().await;
            }
        }
    }

    pub(super) fn dispatch(
        &self,
        pipe: T,
        serve: impl FnOnce(T, OwnedSemaphorePermit) + Send + 'static,
    ) {
        let Ok(permit) = self.inflight.clone().try_acquire_owned() else {
            log::warn!("reject named-pipe client: IPC_TOO_MANY_CONNECTIONS");
            return;
        };
        tokio::task::spawn_blocking(move || serve(pipe, permit));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::timeout;

    #[tokio::test]
    async fn failed_refill_keeps_one_instance_but_does_not_block_other_clients() {
        let mut pool = Pool::new(4);
        for id in 1..=3 {
            pool.listen(id, |_| true);
        }
        for _ in 0..2 {
            timeout(Duration::from_secs(2), pool.next(|| None, |_| true))
                .await
                .unwrap()
                .unwrap();
        }
        assert_eq!(pool.pending.len(), 1);
        // With one live handle the server must replenish before handing it off.
        assert!(
            timeout(Duration::from_millis(20), pool.next(|| None, |_| true))
                .await
                .is_err()
        );
        timeout(Duration::from_secs(2), pool.next(|| Some(4), |_| true))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pool.pending.len(), LISTENERS - 1);
    }

    #[tokio::test]
    async fn blocked_validation_does_not_delay_a_burst_or_exceed_the_limit() {
        let mut pool = Pool::new(2);
        let (release, gate) = std::sync::mpsc::channel();
        let (entered, ready) = tokio::sync::oneshot::channel();
        pool.dispatch(0, move |_, _permit| {
            entered.send(()).unwrap();
            let _ = gate.recv_timeout(Duration::from_secs(10));
        });
        ready.await.unwrap();
        for id in 1..=LISTENERS {
            pool.listen(id, |_| true);
        }
        let (finished, mut results) = tokio::sync::mpsc::unbounded_channel();
        timeout(Duration::from_secs(5), async {
            for _ in 0..LISTENERS {
                let (pipe, ok) = pool.accept().await.unwrap();
                assert!(ok);
                let finished = finished.clone();
                pool.dispatch(pipe, move |id, permit| {
                    drop(permit);
                    finished.send(id).unwrap();
                });
                assert_eq!(results.recv().await, Some(pipe));
            }
        })
        .await
        .unwrap();
        let held = pool.inflight.clone().try_acquire_owned().unwrap();
        let (excess, rejected) = tokio::sync::oneshot::channel();
        pool.dispatch(99, move |_, _| {
            let _ = excess.send(());
        });
        assert!(rejected.await.is_err());
        drop(held);
        release.send(()).unwrap();
        let permits = timeout(Duration::from_secs(5), pool.inflight.acquire_many(2))
            .await
            .unwrap()
            .unwrap();
        drop(permits);
    }
}
