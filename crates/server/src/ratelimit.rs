//! Small fixed-window rate limiter for authentication and invitation
//! endpoints. In-memory; bounded in size.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const MAX_KEYS: usize = 50_000;

#[derive(Default)]
pub struct Limiter {
    inner: Mutex<HashMap<String, (Instant, u32)>>,
}

impl Limiter {
    /// Count one attempt for `key`. Returns `Err(retry_after_secs)` when the
    /// limit for the window has been exceeded.
    pub fn check(&self, key: &str, limit: u32, window: Duration) -> Result<(), u64> {
        let now = Instant::now();
        let mut m = self.inner.lock().expect("limiter");
        if m.len() > MAX_KEYS {
            m.retain(|_, (start, _)| now.duration_since(*start) < window);
            if m.len() > MAX_KEYS {
                m.clear();
            }
        }
        let e = m.entry(key.to_string()).or_insert((now, 0));
        if now.duration_since(e.0) >= window {
            *e = (now, 0);
        }
        e.1 += 1;
        if e.1 > limit {
            let left = window
                .saturating_sub(now.duration_since(e.0))
                .as_secs()
                .max(1);
            return Err(left);
        }
        Ok(())
    }

    pub fn reset(&self, key: &str) {
        self.inner.lock().expect("limiter").remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn limits_per_key() {
        let l = Limiter::default();
        for _ in 0..3 {
            l.check("a", 3, Duration::from_secs(60)).unwrap();
        }
        assert!(l.check("a", 3, Duration::from_secs(60)).is_err());
        l.check("b", 3, Duration::from_secs(60)).unwrap();
    }
}
