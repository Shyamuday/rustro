use std::collections::VecDeque;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::{sleep_until, Instant};

const WINDOW: Duration = Duration::from_secs(1);

/// Limits the number of admissions in any rolling one-second window.
pub struct RateLimiter {
    capacity: usize,
    recent: Mutex<VecDeque<Instant>>,
}

impl RateLimiter {
    pub fn new(requests_per_second: u32) -> Self {
        Self {
            capacity: requests_per_second.max(1) as usize,
            recent: Mutex::new(VecDeque::new()),
        }
    }

    fn remove_expired(recent: &mut VecDeque<Instant>, now: Instant) {
        while recent.front().is_some_and(|stamp| *stamp + WINDOW <= now) {
            recent.pop_front();
        }
    }

    async fn admit(&self) -> std::result::Result<(), Instant> {
        let mut recent = self.recent.lock().await;
        let now = Instant::now();
        Self::remove_expired(&mut recent, now);
        if recent.len() < self.capacity {
            recent.push_back(now);
            Ok(())
        } else {
            Err(*recent.front().expect("a full rate limit has one admission") + WINDOW)
        }
    }

    pub async fn try_acquire(&self) -> bool {
        self.admit().await.is_ok()
    }

    pub async fn acquire(&self) {
        while let Err(next) = self.admit().await {
            sleep_until(next).await;
        }
    }

    pub async fn available(&self) -> u32 {
        let mut recent = self.recent.lock().await;
        Self::remove_expired(&mut recent, Instant::now());
        (self.capacity - recent.len()) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn enforces_rolling_rate_even_after_an_idle_window() {
        let limiter = RateLimiter::new(2);
        tokio::time::sleep(WINDOW).await;
        assert!(limiter.try_acquire().await);
        assert!(limiter.try_acquire().await);
        assert!(!limiter.try_acquire().await);
        limiter.acquire().await;
        assert_eq!(limiter.available().await, 1);
    }
}
