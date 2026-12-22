//! In-memory limits on password, TOTP and recovery code attempts.
//!
//! Attempts are counted per username and per client address. Both are hashed
//! into a fixed number of buckets, so memory stays bounded however many names or
//! addresses a client invents. The counts are per process and start empty.

// Rust guideline compliant 2026-07-21

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher as _, RandomState};
use std::net::IpAddr;
use std::num::NonZeroU32;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::{DateTime, FixedOffset};
use governor::clock::{Clock as _, FakeRelativeClock};
use governor::middleware::NoOpMiddleware;
use governor::state::keyed::HashMapStateStore;
use governor::{Quota, RateLimiter};

/// Buckets per key kind. A collision only makes two keys share a limit, and the
/// hash is seeded per process so a client cannot choose whom it collides with.
const BUCKETS: u64 = 1 << 16;

/// Attempts one username may make at once.
const USERNAME_BURST: u32 = 10;

/// How long one username waits for one more attempt.
const USERNAME_REFILL: Duration = Duration::from_secs(30);

/// Attempts one address may make at once; higher, as a team can share one.
const ADDRESS_BURST: u32 = 30;

/// How long one address waits for one more attempt.
const ADDRESS_REFILL: Duration = Duration::from_secs(5);

/// Failures after which a login needs a captcha, as the PRD fixes.
const CAPTCHA_AFTER: u32 = 3;

/// How long after the last failure the count is forgotten.
const FAILURE_MEMORY: chrono::Duration = chrono::Duration::minutes(15);

/// What an attempt is counted against.
#[derive(Debug, Clone, Copy)]
pub enum Key<'a> {
    /// A username key, known or not.
    Username(&'a str),
    /// A client address; `None` when the socket named none.
    Address(Option<&'a str>),
}

/// An attempt over the limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Throttled {
    /// Whole seconds until another attempt is accepted, at least 1.
    pub retry_after: u64,
    /// Whether this is the first refusal since the key was last accepted.
    pub first: bool,
}

/// Which limiter a bucket belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Username,
    Address,
}

type Limiter = RateLimiter<
    u64,
    HashMapStateStore<u64>,
    FakeRelativeClock,
    NoOpMiddleware<governor::nanos::Nanos>,
>;

struct State {
    /// Governor's clock, moved forward to each caller's instant.
    clock: FakeRelativeClock,
    epoch: Option<DateTime<FixedOffset>>,
    usernames: Limiter,
    addresses: Limiter,
    failures: HashMap<(Kind, u64), (u32, DateTime<FixedOffset>)>,
    refused: HashSet<(Kind, u64)>,
}

/// The attempt limits and failure counts.
pub struct LoginGuard {
    hasher: RandomState,
    state: Mutex<State>,
}

impl std::fmt::Debug for LoginGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LoginGuard")
    }
}

/// A limiter allowing `burst` attempts and one more every `refill`.
fn limiter(burst: u32, refill: Duration, clock: &FakeRelativeClock) -> Limiter {
    let burst = NonZeroU32::new(burst).unwrap_or(NonZeroU32::MIN);
    let quota = Quota::with_period(refill)
        .unwrap_or_else(|| Quota::per_minute(burst))
        .allow_burst(burst);
    RateLimiter::hashmap_with_clock(quota, clock.clone())
}

impl Default for LoginGuard {
    fn default() -> Self {
        let clock = FakeRelativeClock::default();
        Self {
            hasher: RandomState::new(),
            state: Mutex::new(State {
                usernames: limiter(USERNAME_BURST, USERNAME_REFILL, &clock),
                addresses: limiter(ADDRESS_BURST, ADDRESS_REFILL, &clock),
                clock,
                epoch: None,
                failures: HashMap::new(),
                refused: HashSet::new(),
            }),
        }
    }
}

impl LoginGuard {
    /// The bucket a key falls in. An IPv6 client is counted by its /64, which
    /// one host can walk freely.
    fn bucket(&self, key: Key<'_>) -> (Kind, u64) {
        let (kind, hash) = match key {
            Key::Username(name) => (Kind::Username, self.hasher.hash_one(name)),
            Key::Address(address) => {
                let text = address.unwrap_or_default();
                let hash = match text.parse::<IpAddr>() {
                    Ok(IpAddr::V6(v6)) => self.hasher.hash_one(v6.segments().get(..4)),
                    _ => self.hasher.hash_one(text),
                };
                (Kind::Address, hash)
            }
        };
        (kind, hash % BUCKETS)
    }

    /// The state; a panic elsewhere leaves counts that are still usable.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Spends one attempt for `key` at `now`.
    ///
    /// # Errors
    ///
    /// Returns [`Throttled`] when the key is over its limit.
    pub fn check(&self, key: Key<'_>, now: DateTime<FixedOffset>) -> Result<(), Throttled> {
        let (kind, bucket) = self.bucket(key);
        let mut state = self.state();
        let epoch = *state.epoch.get_or_insert(now);
        let target = (now - epoch).to_std().unwrap_or_default();
        let elapsed = Duration::from_nanos(state.clock.now().as_u64());
        state.clock.advance(target.saturating_sub(elapsed));
        let limiter = match kind {
            Kind::Username => &state.usernames,
            Kind::Address => &state.addresses,
        };
        match limiter.check_key(&bucket) {
            Ok(()) => {
                let _ = state.refused.remove(&(kind, bucket));
                Ok(())
            }
            Err(not_until) => {
                let wait = not_until.wait_time_from(state.clock.now());
                let retry_after = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
                Err(Throttled {
                    retry_after: retry_after.max(1),
                    first: state.refused.insert((kind, bucket)),
                })
            }
        }
    }

    /// Counts one failure against `key`.
    pub fn fail(&self, key: Key<'_>, now: DateTime<FixedOffset>) {
        let bucket = self.bucket(key);
        let mut state = self.state();
        let entry = state.failures.entry(bucket).or_insert((0, now));
        if now - entry.1 >= FAILURE_MEMORY {
            entry.0 = 0;
        }
        *entry = (entry.0.saturating_add(1), now);
    }

    /// Forgets the failures of `key`, after it proved who it is.
    pub fn succeed(&self, key: Key<'_>) {
        let bucket = self.bucket(key);
        let _ = self.state().failures.remove(&bucket);
    }

    /// Whether `key` has failed often enough to need a captcha.
    #[must_use]
    pub fn suspicious(&self, key: Key<'_>, now: DateTime<FixedOffset>) -> bool {
        let bucket = self.bucket(key);
        self.state()
            .failures
            .get(&bucket)
            .is_some_and(|&(count, last)| count >= CAPTCHA_AFTER && now - last < FAILURE_MEMORY)
    }
}
