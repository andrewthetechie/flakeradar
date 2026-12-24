//! In-memory limits on password, TOTP and recovery code attempts.
//!
//! The hard limits are per client address and per username-and-address, and each
//! [`Route`] has its own, so no client can use up another's attempts. Failures
//! are also counted per username alone, which never blocks and only asks for a
//! captcha. Keys are hashed into a fixed number of buckets, so memory stays
//! bounded however many names or addresses a client invents. The counts are per
//! process and start empty.

// Rust guideline compliant 2026-07-21

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher as _, RandomState};
use std::net::{IpAddr, Ipv6Addr};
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

/// Attempts one address may make at once on one username.
const PAIR_BURST: u32 = 10;

/// How long one address waits for one more attempt on one username.
const PAIR_REFILL: Duration = Duration::from_secs(30);

/// Attempts one address may make at once; higher, as a team can share one.
const ADDRESS_BURST: u32 = 30;

/// How long one address waits for one more attempt.
const ADDRESS_REFILL: Duration = Duration::from_secs(5);

/// Attempts one IPv6 /48 may make at once. A site is often given a whole /48,
/// which holds 65,536 of the /64s the address limit counts.
const NETWORK_BURST: u32 = 120;

/// How long one IPv6 /48 waits for one more attempt.
const NETWORK_REFILL: Duration = Duration::from_secs(1);

/// Failures after which a login needs a captcha, as the PRD fixes.
const CAPTCHA_AFTER: u32 = 3;

/// How long after the last failure the count is forgotten.
const FAILURE_MEMORY: chrono::Duration = chrono::Duration::minutes(15);

/// What a failure is counted against, to decide whether to ask for a captcha.
#[derive(Debug, Clone, Copy)]
pub enum Key<'a> {
    /// A username key, known or not.
    Username(&'a str),
    /// A client address; `None` when the socket named none.
    Address(Option<&'a str>),
}

/// Which requests share a set of hard limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Route {
    /// The password step of a sign-in.
    Login,
    /// The second step with an authenticator code.
    Totp,
    /// The second step with a recovery code.
    Recovery,
    /// The account routes of a signed-in User.
    Account,
    /// Making a captcha challenge.
    Captcha,
    /// Registering an MCP client.
    Register,
    /// Fetching an MCP client's metadata document.
    Metadata,
    /// Looking up the User a single-use link names.
    LinkPreview,
    /// Starting a provider login.
    OidcStart,
    /// Finishing a provider login.
    OidcCallback,
}

/// What one attempt is spent from.
#[derive(Debug, Clone, Copy)]
pub enum Limit<'a> {
    /// A client address, and its /48 when it is IPv6.
    Address(Option<&'a str>),
    /// One username key tried from one client address.
    Pair(&'a str, Option<&'a str>),
}

/// An attempt over the limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Throttled {
    /// Whole seconds until another attempt is accepted, at least 1.
    pub retry_after: u64,
    /// Whether this is the first refusal since the key was last accepted.
    pub first: bool,
}

/// What a bucket counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Username,
    Address,
    Network,
    Pair,
}

/// One route's bucket of one kind.
type Slot = (Route, u64);

type Limiter = RateLimiter<
    Slot,
    HashMapStateStore<Slot>,
    FakeRelativeClock,
    NoOpMiddleware<governor::nanos::Nanos>,
>;

struct State {
    /// Governor's clock, moved forward to each caller's instant.
    clock: FakeRelativeClock,
    epoch: Option<DateTime<FixedOffset>>,
    pairs: Limiter,
    addresses: Limiter,
    networks: Limiter,
    failures: HashMap<(Kind, u64), (u32, DateTime<FixedOffset>)>,
    refused: HashSet<(Kind, Slot)>,
}

impl State {
    /// Spends one attempt from the `kind` limiter's `slot`.
    fn spend(&mut self, kind: Kind, slot: Slot) -> Result<(), Throttled> {
        let limiter = match kind {
            Kind::Pair => &self.pairs,
            Kind::Network => &self.networks,
            Kind::Address | Kind::Username => &self.addresses,
        };
        match limiter.check_key(&slot) {
            Ok(()) => {
                let _ = self.refused.remove(&(kind, slot));
                Ok(())
            }
            Err(not_until) => {
                let wait = not_until.wait_time_from(self.clock.now());
                let retry_after = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
                Err(Throttled {
                    retry_after: retry_after.max(1),
                    first: self.refused.insert((kind, slot)),
                })
            }
        }
    }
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

/// How many attempts may be made at once, and how long one more takes.
type Quotas = (u32, Duration);

impl Default for LoginGuard {
    fn default() -> Self {
        Self::with_quotas(
            (ADDRESS_BURST, ADDRESS_REFILL),
            (NETWORK_BURST, NETWORK_REFILL),
        )
    }
}

impl LoginGuard {
    /// A guard with its own limits for an address and for an IPv6 /48.
    pub(crate) fn with_quotas(address: Quotas, network: Quotas) -> Self {
        let clock = FakeRelativeClock::default();
        Self {
            hasher: RandomState::new(),
            state: Mutex::new(State {
                pairs: limiter(PAIR_BURST, PAIR_REFILL, &clock),
                addresses: limiter(address.0, address.1, &clock),
                networks: limiter(network.0, network.1, &clock),
                clock,
                epoch: None,
                failures: HashMap::new(),
                refused: HashSet::new(),
            }),
        }
    }
}

/// The text an address is counted by: an IPv6 client is counted by its /64,
/// which one host can walk freely.
fn client(address: Option<&str>) -> (Option<Ipv6Addr>, &str) {
    let text = address.unwrap_or_default();
    match text.parse::<IpAddr>() {
        Ok(IpAddr::V6(v6)) => (Some(v6), ""),
        _ => (None, text),
    }
}

impl LoginGuard {
    /// The bucket of `value`.
    fn hashed(&self, value: impl std::hash::Hash) -> u64 {
        self.hasher.hash_one(value) % BUCKETS
    }

    /// The bucket a failure is counted in.
    fn bucket(&self, key: Key<'_>) -> (Kind, u64) {
        match key {
            Key::Username(name) => (Kind::Username, self.hashed(name)),
            Key::Address(address) => (Kind::Address, self.address_bucket(address)),
        }
    }

    /// The bucket of one address or IPv6 /64.
    fn address_bucket(&self, address: Option<&str>) -> u64 {
        let (v6, text) = client(address);
        self.hashed((v6.map(|v6| v6.segments().first_chunk::<4>().copied()), text))
    }

    /// The state; a panic elsewhere leaves counts that are still usable.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Spends one attempt on `route` from `limit` at `now`.
    ///
    /// # Errors
    ///
    /// Returns [`Throttled`] when a limit is used up.
    pub fn check(
        &self,
        route: Route,
        limit: Limit<'_>,
        now: DateTime<FixedOffset>,
    ) -> Result<(), Throttled> {
        let mut state = self.state();
        let epoch = *state.epoch.get_or_insert(now);
        let target = (now - epoch).to_std().unwrap_or_default();
        let elapsed = Duration::from_nanos(state.clock.now().as_u64());
        state.clock.advance(target.saturating_sub(elapsed));
        match limit {
            Limit::Pair(name, address) => {
                let bucket = self.hashed((name, self.address_bucket(address)));
                state.spend(Kind::Pair, (route, bucket))
            }
            Limit::Address(address) => {
                let bucket = self.address_bucket(address);
                state.spend(Kind::Address, (route, bucket))?;
                let Some(v6) = client(address).0 else {
                    return Ok(());
                };
                let network = self.hashed(v6.segments().first_chunk::<3>());
                state.spend(Kind::Network, (route, network))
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

#[cfg(test)]
mod tests {
    use chrono::DateTime;

    use super::{FAILURE_MEMORY, Key, Limit, LoginGuard, NETWORK_BURST, Route};

    #[test]
    fn old_failures_are_forgotten() {
        let guard = LoginGuard::default();
        let now = DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant");
        for _ in 0..3 {
            guard.fail(Key::Username("ada"), now);
        }
        assert!(guard.suspicious(Key::Username("ada"), now));
        let later = now + FAILURE_MEMORY;
        guard.fail(Key::Username("ada"), later);
        assert!(!guard.suspicious(Key::Username("ada"), later));
    }

    #[test]
    fn many_ipv6_subnets_of_one_48_share_a_coarser_limit() {
        let guard = LoginGuard::default();
        let now = DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant");
        let check =
            |address: String| guard.check(Route::Login, Limit::Address(Some(&address)), now);
        for subnet in 0..NETWORK_BURST {
            check(format!("2001:db8:1:{subnet:x}::1")).expect("within the /48 limit");
        }
        check("2001:db8:1:ffff::1".to_owned()).expect_err("the /48 is used up");
        check("2001:db8:2::1".to_owned()).expect("another /48 is not affected");
    }
}
