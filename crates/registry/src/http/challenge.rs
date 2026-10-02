//! One-time challenges held in memory.
//!
//! A challenge is good for one signed request within its lifetime. A restart
//! forgets every outstanding challenge, and clients then ask for a new one.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use registry_api::{CHALLENGE_LIFETIME, Challenge};

/// How long an issued challenge stays valid: the contract's lifetime.
pub const LIFETIME: Duration = CHALLENGE_LIFETIME;

/// The most challenges outstanding at once.
pub const CAPACITY: usize = 10_000;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum IssueError {
    #[error("too many challenges are outstanding")]
    Full,
    #[error("cannot read operating-system randomness: {0}")]
    Randomness(String),
}

/// Outstanding challenges and when each expires.
#[derive(Debug)]
pub struct Store {
    lifetime: Duration,
    capacity: usize,
    expiries: Mutex<HashMap<Challenge, Instant>>,
}

impl Default for Store {
    fn default() -> Self {
        Self::new(LIFETIME, CAPACITY)
    }
}

impl Store {
    #[must_use]
    pub fn new(lifetime: Duration, capacity: usize) -> Self {
        Self {
            lifetime,
            capacity,
            expiries: Mutex::new(HashMap::new()),
        }
    }

    #[must_use]
    pub const fn lifetime(&self) -> Duration {
        self.lifetime
    }

    /// Issue a fresh challenge now.
    ///
    /// # Errors
    ///
    /// Returns [`IssueError::Full`] while [`CAPACITY`] challenges are
    /// outstanding, or [`IssueError::Randomness`] when the operating system
    /// cannot supply random bytes.
    pub fn issue(&self) -> Result<Challenge, IssueError> {
        self.issue_at(Instant::now())
    }

    /// Issue a fresh challenge as of `now`.
    ///
    /// # Errors
    ///
    /// As for [`Store::issue`].
    pub fn issue_at(&self, now: Instant) -> Result<Challenge, IssueError> {
        let mut expiries = self.expiries.lock().unwrap_or_else(PoisonError::into_inner);
        expiries.retain(|_, expiry| *expiry > now);
        if expiries.len() >= self.capacity {
            return Err(IssueError::Full);
        }
        let mut bytes = [0_u8; 32];
        getrandom::fill(&mut bytes).map_err(|error| IssueError::Randomness(error.to_string()))?;
        let challenge = Challenge::from_bytes(bytes);
        expiries.insert(challenge, now.checked_add(self.lifetime).unwrap_or(now));
        Ok(challenge)
    }

    /// Spend `challenge` now; `true` only for its first use within its lifetime.
    #[must_use]
    pub fn take(&self, challenge: &Challenge) -> bool {
        self.take_at(challenge, Instant::now())
    }

    /// Spend `challenge` as of `now`. Unknown, spent and expired challenges
    /// are indistinguishable: each returns `false`.
    #[must_use]
    pub fn take_at(&self, challenge: &Challenge, now: Instant) -> bool {
        self.expiries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(challenge)
            .is_some_and(|expiry| expiry > now)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::{CAPACITY, IssueError, LIFETIME, Store};

    #[test]
    fn deployed_limits_are_sixty_seconds_and_ten_thousand() {
        assert_eq!(LIFETIME, Duration::from_secs(60));
        assert_eq!(CAPACITY, 10_000);
        assert_eq!(Store::default().lifetime(), LIFETIME);
    }

    #[test]
    fn a_challenge_is_spent_by_its_first_use() {
        let store = Store::default();
        let challenge = store.issue().expect("issue");
        assert!(store.take(&challenge));
        assert!(!store.take(&challenge));
    }

    #[test]
    fn a_challenge_expires_after_its_lifetime() {
        let store = Store::new(Duration::from_secs(60), 10);
        let start = Instant::now();
        let early = store.issue_at(start).expect("issue");
        let late = store.issue_at(start).expect("issue");
        assert!(store.take_at(&early, start + Duration::from_secs(59)));
        assert!(!store.take_at(&late, start + Duration::from_secs(60)));
    }

    #[test]
    fn unknown_challenges_are_refused() {
        let store = Store::default();
        let foreign = Store::default().issue().expect("issue elsewhere");
        assert!(!store.take(&foreign));
    }

    #[test]
    fn a_full_store_refuses_until_challenges_expire() {
        let store = Store::new(Duration::from_secs(60), 2);
        let start = Instant::now();
        store.issue_at(start).expect("first");
        store.issue_at(start).expect("second");
        assert_eq!(store.issue_at(start), Err(IssueError::Full));
        store
            .issue_at(start + Duration::from_secs(61))
            .expect("space after expiry");
    }

    #[test]
    fn challenges_are_distinct() {
        let store = Store::default();
        let issued: HashSet<_> = (0..100).map(|_| store.issue().expect("issue")).collect();
        assert_eq!(issued.len(), 100);
    }

    #[test]
    fn concurrent_requests_spend_a_challenge_exactly_once() {
        let store = Arc::new(Store::default());
        let challenge = store.issue().expect("issue");
        let winners = (0..8)
            .map(|_| {
                let store = Arc::clone(&store);
                thread::spawn(move || store.take(&challenge))
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|handle| handle.join().expect("taker thread"))
            .filter(|won| *won)
            .count();
        assert_eq!(winners, 1);
    }
}
