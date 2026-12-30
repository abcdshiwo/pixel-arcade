use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dashmap::DashMap;

const TOKEN_EPSILON: f64 = 1e-12;
pub const DEFAULT_MAX_ENTRIES: usize = 50_000;
const FULL_PRUNE_COOLDOWN: Duration = Duration::from_secs(1);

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
    max_entries: usize,
    enabled: bool,
    last_cap_prune: Arc<Mutex<Option<Instant>>>,
}

impl KeyedRateLimiter {
    pub fn new(per_minute: u32) -> Self {
        Self::with_burst(per_minute, per_minute)
    }

    pub fn with_burst(per_minute: u32, burst: u32) -> Self {
        Self::with_burst_and_max_entries(per_minute, burst, DEFAULT_MAX_ENTRIES)
    }

    pub fn with_burst_and_max_entries(per_minute: u32, burst: u32, max_entries: usize) -> Self {
        if per_minute == 0 {
            return Self {
                buckets: DashMap::new(),
                capacity: 0.0,
                refill_per_sec: 0.0,
                max_entries,
                enabled: false,
                last_cap_prune: Arc::new(Mutex::new(None)),
            };
        }

        let capacity = (burst.max(1)) as f64;
        let refill_per_sec = (per_minute as f64) / 60.0;
        Self {
            buckets: DashMap::new(),
            capacity,
            refill_per_sec,
            max_entries: max_entries.max(1),
            enabled: true,
            last_cap_prune: Arc::new(Mutex::new(None)),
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

    pub fn max_entries(&self) -> usize {
        self.max_entries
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

        // Enforce upper bound before allocating a new bucket entry.
        if self.buckets.len() >= self.max_entries {
            self.try_prune_refilled_at(now);
            if self.buckets.len() >= self.max_entries {
                // Fail closed so a flood of random keys cannot exhaust memory or evict active penalties.
                return Err(1);
            }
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

    fn try_prune_refilled_at(&self, now: Instant) {
        let should_prune = {
            let mut guard = self
                .last_cap_prune
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match *guard {
                Some(last) if now.saturating_duration_since(last) < FULL_PRUNE_COOLDOWN => false,
                _ => {
                    *guard = Some(now);
                    true
                }
            }
        };
        if !should_prune {
            return;
        }
        // Only remove buckets that have refilled back to full capacity (no active penalty).
        self.buckets.retain(|_, bucket| {
            let elapsed_secs = now
                .saturating_duration_since(bucket.last_updated)
                .as_secs_f64();
            let projected = (bucket.tokens + elapsed_secs * self.refill_per_sec).min(self.capacity);
            projected + TOKEN_EPSILON < self.capacity
        });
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

    #[test]
    fn enforces_max_entries_and_reclaims_refilled_buckets_only() {
        // 60 req/min = 1 token/sec, burst 2, max 3 entries
        let limiter = KeyedRateLimiter::with_burst_and_max_entries(60, 2, 3);
        let t0 = Instant::now();
        assert_eq!(limiter.check_at("k1", t0), Ok(()));
        assert_eq!(limiter.check_at("k2", t0), Ok(()));
        assert_eq!(limiter.check_at("k3", t0), Ok(()));
        assert_eq!(limiter.len(), 3);

        // New key rejected while all 3 buckets are actively consumed
        assert_eq!(limiter.check_at("k4", t0), Err(1));
        assert_eq!(limiter.len(), 3);

        // Existing tracked keys still work normally
        assert_eq!(limiter.check_at("k1", t0), Ok(()));
        assert_eq!(limiter.check_at("k1", t0), Err(1));

        // After 1s, k2 and k3 have refilled back to full capacity (2 tokens), while k1 only has 1 token.
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(limiter.check_at("k4", t1), Ok(()));
        // k1 must still be retained with its partial token balance (not evicted)
        assert_eq!(limiter.len(), 2);
        assert_eq!(limiter.check_at("k1", t1), Ok(()));
        assert_eq!(limiter.check_at("k1", t1), Err(1));
    }
}
