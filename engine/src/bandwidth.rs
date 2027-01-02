use crate::interrupt;
use std::io;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::{Instant, sleep_until};

// Every job and every segment scheduled by one manager shares this clock.
pub(crate) struct Limiter {
    rate: AtomicU64,
    next: Mutex<Instant>,
}

tokio::task_local! {
    pub(crate) static LIMITER: Arc<Limiter>;
}

impl Limiter {
    pub fn new(kbps: u32) -> Self {
        Self {
            rate: AtomicU64::new(u64::from(kbps) * 1000),
            next: Mutex::new(Instant::now()),
        }
    }
    pub fn set(&self, kbps: u32) {
        self.rate.store(u64::from(kbps) * 1000, Ordering::Relaxed);
    }

    // FIFO access and small slices prevent a large chunk from monopolizing
    // the queue. Keep fractional time across writes at high rates.
    async fn grant(&self, remaining: usize) -> usize {
        if self.rate.load(Ordering::Relaxed) == 0 {
            return remaining;
        }
        let mut next = self.next.lock().await;
        let rate = self.rate.load(Ordering::Relaxed);
        if rate == 0 {
            return remaining;
        }
        let count = remaining.min((rate / 50).max(1) as usize);
        let now = Instant::now();
        *next = (*next).max(now - Duration::from_millis(4))
            + Duration::from_secs_f64(count as f64 / rate as f64);
        if *next > now + Duration::from_millis(3) {
            sleep_until(*next).await;
        }
        count
    }
}

pub(crate) fn bytes_per_second() -> u64 {
    LIMITER
        .try_with(|limiter| limiter.rate.load(Ordering::Relaxed))
        .unwrap_or(0)
}

pub(crate) async fn grant(remaining: usize) -> io::Result<usize> {
    match LIMITER.try_with(Arc::clone) {
        Ok(limiter) => interrupt::wait(limiter.grant(remaining)).await,
        Err(_) => Ok(remaining),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn simultaneous_streams_share_one_budget_and_can_be_unlimited() {
        let limit = Arc::new(Limiter::new(100));
        let start = Instant::now();
        let stream = async || {
            let mut left = 50_000;
            while left > 0 {
                left -= grant(left).await.unwrap();
            }
        };
        LIMITER
            .scope(limit.clone(), async {
                tokio::join!(stream(), stream());
                assert!((0.99..1.02).contains(&start.elapsed().as_secs_f64()));
                limit.set(0);
                assert_eq!(grant(200_000).await.unwrap(), 200_000);
            })
            .await;
    }
}
