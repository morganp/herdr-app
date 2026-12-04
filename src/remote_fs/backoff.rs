//! Exponential backoff with a cap and jitter, as a pure function so it can be tested.

use std::time::Duration;

#[derive(Clone, Copy, Debug)]
pub struct Backoff {
    pub base: Duration,
    pub cap: Duration,
    /// Fraction of the delay added or removed at random, 0.25 for +-25 %.
    pub jitter: f64,
}

impl Backoff {
    pub const DEFAULT: Backoff = Backoff { base: Duration::from_millis(500), cap: Duration::from_secs(30), jitter: 0.25 };

    /// The wait before attempt `attempt` (0 is the first retry). `unit` is a
    /// random number in `[0, 1)`; it is a parameter so tests need no randomness.
    pub fn delay(&self, attempt: u32, unit: f64) -> Duration {
        let unit = unit.clamp(0.0, 1.0);
        let doubled = self.base.as_secs_f64() * 2f64.powi(attempt.min(30) as i32);
        let plain = doubled.min(self.cap.as_secs_f64());
        let jittered = plain * (1.0 + self.jitter * (2.0 * unit - 1.0));
        Duration::from_secs_f64(jittered.clamp(0.0, self.cap.as_secs_f64()))
    }
}

/// A cheap random number in `[0, 1)` (xorshift on the clock); jitter needs no more.
pub fn unit_random() -> f64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static STATE: AtomicU64 = AtomicU64::new(0);
    let mut x = STATE.load(Ordering::Relaxed);
    if x == 0 {
        x = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0x9E37_79B9, |d| d.as_nanos() as u64) | 1;
    }
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    STATE.store(x, Ordering::Relaxed);
    (x >> 11) as f64 / (1u64 << 53) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_double_until_the_cap() {
        let b = Backoff { base: Duration::from_millis(500), cap: Duration::from_secs(30), jitter: 0.0 };
        let secs: Vec<f64> = (0..9).map(|n| b.delay(n, 0.5).as_secs_f64()).collect();
        assert_eq!(secs, vec![0.5, 1.0, 2.0, 4.0, 8.0, 16.0, 30.0, 30.0, 30.0]);
    }

    #[test]
    fn jitter_stays_within_its_fraction_and_under_the_cap() {
        let b = Backoff::DEFAULT;
        let low = b.delay(2, 0.0).as_secs_f64();
        let high = b.delay(2, 0.999_999).as_secs_f64();
        assert!((low - 1.5).abs() < 1e-6, "{low}");
        assert!((high - 2.5).abs() < 1e-3, "{high}");
        for attempt in [10, 31, u32::MAX] {
            assert!(b.delay(attempt, 0.999_999) <= b.cap);
        }
    }

    #[test]
    fn random_units_are_in_range_and_vary() {
        let values: Vec<f64> = (0..50).map(|_| unit_random()).collect();
        assert!(values.iter().all(|v| (0.0..1.0).contains(v)));
        assert!(values.windows(2).any(|w| w[0] != w[1]));
    }
}
