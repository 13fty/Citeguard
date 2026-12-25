//! Lexicographically monotonic ULID generator for deterministic FIFO tie-breaking.

use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use rand::RngCore;

const CROCKFORD_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const MAX_80BIT: u128 = (1u128 << 80) - 1;
const MAX_48BIT: u64 = (1u64 << 48) - 1;

fn encode_base32(mut value: u128, length: usize) -> String {
    let mut chars = vec![b'0'; length];
    for idx in (0..length).rev() {
        chars[idx] = CROCKFORD_ALPHABET[(value & 0x1F) as usize];
        value >>= 5;
    }
    String::from_utf8(chars).expect("Crockford Base32 alphabet is valid UTF-8")
}

fn random_80bit() -> u128 {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes[6..16]);
    u128::from_be_bytes(bytes) & MAX_80BIT
}

#[derive(Debug, Default)]
struct UlidState {
    last_ms: Option<u64>,
    last_rand: u128,
}

/// Thread-safe monotonic ULID factory (ULID spec compliant).
///
/// Guarantees `ulid_a < ulid_b` even when multiple IDs are minted within the
/// same millisecond (critical for `ORDER BY available_at ASC, id ASC` under `FakeClock`).
#[derive(Debug, Default)]
pub struct MonotonicUlidGenerator {
    state: Mutex<UlidState>,
}

impl MonotonicUlidGenerator {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Generate a 26-character lexicographically monotonic ULID.
    pub fn generate(&self, now_ms: Option<i64>) -> String {
        let ts_ms_i64 = now_ms.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0)
        });
        assert!(
            ts_ms_i64 >= 0 && (ts_ms_i64 as u64) <= MAX_48BIT,
            "ULID timestamp out of 48-bit bounds: {ts_ms_i64}"
        );
        let ts_ms = ts_ms_i64 as u64;

        let rand_bits = {
            let mut guard = self.state.lock().expect("ULID generator mutex poisoned");
            if guard.last_ms == Some(ts_ms) {
                guard.last_rand = guard
                    .last_rand
                    .checked_add(1)
                    .filter(|&v| v <= MAX_80BIT)
                    .expect("80-bit monotonic ULID entropy overflow in single ms");
            } else {
                guard.last_ms = Some(ts_ms);
                guard.last_rand = random_80bit();
            }
            guard.last_rand
        };

        let mut out = String::with_capacity(26);
        out.push_str(&encode_base32(u128::from(ts_ms), 10));
        out.push_str(&encode_base32(rand_bits, 16));
        out
    }
}

static DEFAULT_GENERATOR: LazyLock<MonotonicUlidGenerator> =
    LazyLock::new(MonotonicUlidGenerator::new);

/// Generate a 26-character lexicographically monotonic ULID using the global generator.
#[must_use]
pub fn new_ulid(now_ms: Option<i64>) -> String {
    DEFAULT_GENERATOR.generate(now_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ulids_are_strictly_monotonic_within_same_millisecond() {
        let ulid_gen = MonotonicUlidGenerator::new();
        let a = ulid_gen.generate(Some(1_700_000_000_000));
        let b = ulid_gen.generate(Some(1_700_000_000_000));
        let c = ulid_gen.generate(Some(1_700_000_000_001));
        assert_eq!(a.len(), 26);
        assert!(a < b);
        assert!(b < c);
    }
}
