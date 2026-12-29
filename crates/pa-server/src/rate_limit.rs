use std::time::{Duration, Instant};

use dashmap::DashMap;

const TOKEN_EPSILON: f64 = 1e-12;

#[derive(Debug, Clone)]
pub struct TokenBucket {
    pub tokens: f64,
    pub last_updated: Instant,
}

#[derive(Debug, Clone)]
pub struct KeyedRateLimiter {
    buckets: DashMap<String, TokenBucket>,
    capacity: f64,
    refill_per_sec: f64,
    enabled: bool,
}

impl KeyedRateLimiter {
    pub fn new(per_minute: u32) -> Self {
        Self::with_burst(per_minute, per_minute)
    }

    pub fn with_burst(per_minute: u32, burst: u32) -> Self {
        if per_minute == 0 {
            return Self {
                buckets: DashMap::new(),
                capacity: 0.0,
                refill_per_sec: 0.0,
                enabled: false,
            };
        }

        let capacity = (burst.max(1)) as f64;
        let refill_per_sec = (per_minute as f64) / 60.0;
        Self {
            buckets: DashMap::new(),
            capacity,
            refill_per_sec,
            enabled: true,
        }
    }

    pub fn disabled() -> Self {
        Self::new(0)
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn capacity(&self) -> f64 {
        self.capacity
    }

    pub fn refill_per_sec(&self) -> f64 {
        self.refill_per_sec
    }

    pub fn len(&self) -> usize {
        self.buckets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buckets.is_empty()
    }

    pub fn check(&self, key: &str) -> Result<(), u64> {
        self.check_at(key, Instant::now())
    }

    pub fn check_at(&self, key: &str, now: Instant) -> Result<(), u64> {
        if !self.enabled {
            return Ok(());
        }

        if let Some(mut bucket) = self.buckets.get_mut(key) {
            return self.consume(&mut bucket, now);
        }

        let mut entry = self
            .buckets
            .entry(key.to_string())
            .or_insert_with(|| TokenBucket {
                tokens: self.capacity,
                last_updated: now,
            });
        self.consume(entry.value_mut(), now)
    }

    pub fn prune_idle(&self, max_idle: Duration) {
        self.prune_idle_at(max_idle, Instant::now());
    }

    pub fn prune_idle_at(&self, max_idle: Duration, now: Instant) {
        self.buckets
            .retain(|_, bucket| now.saturating_duration_since(bucket.last_updated) < max_idle);
    }

    fn consume(&self, bucket: &mut TokenBucket, now: Instant) -> Result<(), u64> {
        if now > bucket.last_updated {
            let elapsed_secs = now.duration_since(bucket.last_updated).as_secs_f64();
            bucket.tokens = (bucket.tokens + elapsed_secs * self.refill_per_sec).min(self.capacity);
            bucket.last_updated = now;
        }

        if bucket.tokens + TOKEN_EPSILON >= 1.0 {
            bucket.tokens = (bucket.tokens - 1.0).max(0.0);
            Ok(())
        } else {
            let deficit = (1.0 - bucket.tokens).max(0.0);
            let wait_secs = (deficit / self.refill_per_sec).ceil();
            let retry_after = if wait_secs.is_finite() && wait_secs >= 1.0 {
                wait_secs as u64
            } else {
                1
            };
            Err(retry_after.max(1))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_when_per_minute_is_zero() {
        let limiter = KeyedRateLimiter::new(0);
        assert!(!limiter.is_enabled());
        for _ in 0..500 {
            assert_eq!(limiter.check("203.0.113.1"), Ok(()));
        }
        assert_eq!(limiter.len(), 0);
    }

    #[test]
    fn enforces_burst_refill_and_retry_after_secs() {
        // 30 req/min => burst capacity 30, refill 0.5 tokens/sec (1 token per 2s)
        let limiter = KeyedRateLimiter::new(30);
        let t0 = Instant::now();

        for _ in 0..30 {
            assert_eq!(limiter.check_at("ip-a", t0), Ok(()));
        }
        // 31st immediate check must fail with retry_after_secs = 2
        assert_eq!(limiter.check_at("ip-a", t0), Err(2));

        // Independent key still has full burst
        assert_eq!(limiter.check_at("ip-b", t0), Ok(()));

        // After 1.2s => 0.6 tokens accumulated => deficit 0.4 => 0.8s remaining => ceil = 1s
        let t1 = t0 + Duration::from_millis(1200);
        assert_eq!(limiter.check_at("ip-a", t1), Err(1));

        // After 2.0s total => 1.0 token accumulated => allowed!
        let t2 = t0 + Duration::from_secs(2);
        assert_eq!(limiter.check_at("ip-a", t2), Ok(()));
        assert_eq!(limiter.check_at("ip-a", t2), Err(2));
    }

    #[test]
    fn handles_non_divisible_rates_without_f64_rounding_drift() {
        let limiter = KeyedRateLimiter::new(49);
        let t0 = Instant::now();
        for _ in 0..49 {
            assert_eq!(limiter.check_at("client", t0), Ok(()));
        }
        assert!(limiter.check_at("client", t0).is_err());

        // Exactly 60 seconds later, all 49 tokens must be available again
        let t_min = t0 + Duration::from_secs(60);
        for _ in 0..49 {
            assert_eq!(limiter.check_at("client", t_min), Ok(()));
        }
        assert_eq!(limiter.check_at("client", t_min), Err(2));
    }

    #[test]
    fn prunes_idle_entries_while_preserving_recent_keys() {
        let limiter = KeyedRateLimiter::new(60);
        let t0 = Instant::now();
        limiter.check_at("stale-1", t0).unwrap();
        limiter.check_at("stale-2", t0).unwrap();

        let t1 = t0 + Duration::from_secs(45);
        limiter.check_at("active-1", t1).unwrap();
        assert_eq!(limiter.len(), 3);

        let t2 = t0 + Duration::from_secs(60);
        limiter.prune_idle_at(Duration::from_secs(30), t2);
        assert_eq!(limiter.len(), 1);

        // prune_idle(Duration::ZERO) evicts everything
        limiter.prune_idle(Duration::ZERO);
        assert!(limiter.is_empty());
    }
}
