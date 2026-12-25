//! Injectable UTC Clock abstraction eliminating real sleep() calls in lease/backoff tests.

use std::sync::Mutex;

use chrono::{DateTime, Duration, TimeZone, Utc};

/// Time source injected into repository, worker loop, and ULID minting.
pub trait Clock: Send + Sync {
    /// Return timezone-aware UTC datetime.
    fn now(&self) -> DateTime<Utc>;

    /// Return epoch milliseconds.
    fn now_ms(&self) -> i64 {
        self.now().timestamp_millis()
    }
}

/// Production wall-clock implementation.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// Deterministic manually-advanced UTC clock for lease expiry and backoff tests.
#[derive(Debug)]
pub struct FakeClock {
    current: Mutex<DateTime<Utc>>,
}

impl Default for FakeClock {
    fn default() -> Self {
        Self::new(None)
    }
}

impl FakeClock {
    #[must_use]
    pub fn new(initial: Option<DateTime<Utc>>) -> Self {
        let start = initial.unwrap_or_else(|| {
            Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0)
                .single()
                .expect("valid default FakeClock epoch")
        });
        Self {
            current: Mutex::new(start),
        }
    }

    /// Advance the fake clock by `seconds` (must be non-negative).
    pub fn advance_secs(&self, seconds: f64) -> DateTime<Utc> {
        assert!(seconds >= 0.0, "FakeClock cannot move backwards");
        let micros = (seconds * 1_000_000.0).round() as i64;
        let mut guard = self.current.lock().expect("FakeClock mutex poisoned");
        *guard += Duration::microseconds(micros);
        *guard
    }
}

impl Clock for FakeClock {
    fn now(&self) -> DateTime<Utc> {
        *self.current.lock().expect("FakeClock mutex poisoned")
    }
}
