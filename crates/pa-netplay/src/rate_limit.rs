use std::time::{Duration, Instant};

use dashmap::DashMap;

const TOKEN_EPSILON: f64 = 1e-12;

#[derive(Debug, Clone)]
pub struct TokenBucket {
    tokens: f64,
    last_updated: Instant,
    capacity: f64,
    refill_per_sec: f64,
}

impl TokenBucket {
    pub fn new(refill_per_sec: f64, burst: u32) -> Self {
        let capacity = burst.max(1) as f64;
        Self {
            tokens: capacity,
            last_updated: Instant::now(),
            capacity,
            refill_per_sec,
        }
    }

    pub fn try_consume(&mut self) -> Result<(), u64> {
        self.try_consume_at(Instant::now())
    }

    pub fn try_consume_at(&mut self, now: Instant) -> Result<(), u64> {
        if now > self.last_updated {
            let elapsed = now.duration_since(self.last_updated).as_secs_f64();
            self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
            self.last_updated = now;
        }
        if self.tokens + TOKEN_EPSILON >= 1.0 {
            self.tokens = (self.tokens - 1.0).max(0.0);
            Ok(())
        } else {
            let deficit = (1.0 - self.tokens).max(0.0);
            let wait_secs = (deficit / self.refill_per_sec.max(1e-9)).ceil();
            Err(wait_secs.max(1.0) as u64)
        }
    }
}

#[derive(Debug)]
pub struct KeyedLimiter {
    buckets: DashMap<String, TokenBucket>,
    refill_per_sec: f64,
    burst: u32,
}

impl KeyedLimiter {
    pub fn per_minute(per_min: u32, burst: u32) -> Self {
        Self {
            buckets: DashMap::new(),
            refill_per_sec: (per_min.max(1) as f64) / 60.0,
            burst: burst.max(1),
        }
    }

    pub fn check(&self, key: &str) -> Result<(), u64> {
        self.check_at(key, Instant::now())
    }

    pub fn check_at(&self, key: &str, now: Instant) -> Result<(), u64> {
        if let Some(mut bucket) = self.buckets.get_mut(key) {
            return bucket.try_consume_at(now);
        }
        let mut entry = self
            .buckets
            .entry(key.to_string())
            .or_insert_with(|| TokenBucket {
                tokens: self.burst as f64,
                last_updated: now,
                capacity: self.burst as f64,
                refill_per_sec: self.refill_per_sec,
            });
        entry.try_consume_at(now)
    }

    pub fn prune_idle(&self, max_idle: Duration, now: Instant) {
        self.buckets
            .retain(|_, b| now.saturating_duration_since(b.last_updated) < max_idle);
    }
}
