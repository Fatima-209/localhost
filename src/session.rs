//! Sessions: remembers each browser (by its session_id cookie) in a HashMap.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const COOKIE_NAME: &str = "session_id";
/// Sessions unused for this long are forgotten (so memory can't grow forever).
pub const SESSION_TTL: Duration = Duration::from_secs(30 * 60);

struct Session {
    hits: u64,
    last_seen: Instant,
}

pub struct SessionStore {
    sessions: HashMap<String, Session>,
}

impl SessionStore {
    pub fn new() -> Self {
        SessionStore {
            sessions: HashMap::new(),
        }
    }

    /// Finds the session for this cookie id, or creates a new one.
    /// Returns (id, visit count, is_new).
    pub fn touch(&mut self, claimed_id: Option<&str>) -> (String, u64, bool) {
        let now = Instant::now();
        if let Some(id) = claimed_id
            && let Some(session) = self.sessions.get_mut(id)
        {
            session.hits += 1;
            session.last_seen = now;
            return (id.to_string(), session.hits, false);
        }
        let id = generate_session_id();
        self.sessions.insert(
            id.clone(),
            Session {
                hits: 1,
                last_seen: now,
            },
        );
        (id, 1, true)
    }

    /// Forgets old sessions. Called every loop turn.
    pub fn prune(&mut self, ttl: Duration) {
        let now = Instant::now();
        self.sessions
            .retain(|_, s| now.duration_since(s.last_seen) < ttl);
    }
}

/// Makes a hard-to-guess id from time + counter + process id (not crypto-secure).
fn generate_session_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id() as u64;

    let mut x =
        nanos ^ count.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ pid.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 33;
    x = x.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    x ^= x >> 33;
    x = x.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    x ^= x >> 33;

    format!("{nanos:016x}{x:016x}")
}

#[cfg(test)]
#[path = "../tests/unit/session_tests.rs"]
mod tests;
