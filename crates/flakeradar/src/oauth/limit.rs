//! The limit on registrations from all addresses together.

// Rust guideline compliant 2026-07-21

use std::num::NonZeroU32;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use chrono::{DateTime, FixedOffset};
use governor::clock::{Clock as _, FakeRelativeClock};
use governor::middleware::NoOpMiddleware;
use governor::state::{InMemoryState, NotKeyed};
use governor::{Quota, RateLimiter};

/// Registrations that may arrive at once. Well above the per-address burst, so
/// one address cannot use up everybody's share.
const BURST: u32 = 100;

/// How often one more is allowed.
const REFILL: Duration = Duration::from_secs(6);

type Limiter =
    RateLimiter<NotKeyed, InMemoryState, FakeRelativeClock, NoOpMiddleware<governor::nanos::Nanos>>;

/// A limiter driven by the instants its callers give.
pub struct RegistrationLimit {
    clock: FakeRelativeClock,
    limiter: Limiter,
    epoch: Mutex<Option<DateTime<FixedOffset>>>,
}

impl std::fmt::Debug for RegistrationLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RegistrationLimit")
    }
}

impl Default for RegistrationLimit {
    fn default() -> Self {
        let clock = FakeRelativeClock::default();
        let burst = NonZeroU32::new(BURST).unwrap_or(NonZeroU32::MIN);
        let quota = Quota::with_period(REFILL)
            .unwrap_or_else(|| Quota::per_minute(burst))
            .allow_burst(burst);
        Self {
            limiter: RateLimiter::direct_with_clock(quota, clock.clone()),
            clock,
            epoch: Mutex::new(None),
        }
    }
}

impl RegistrationLimit {
    /// Spends one registration at `now`.
    ///
    /// # Errors
    ///
    /// Returns the seconds to wait when the limit is reached.
    pub fn check(&self, now: DateTime<FixedOffset>) -> Result<(), u64> {
        let mut epoch = self.epoch.lock().unwrap_or_else(PoisonError::into_inner);
        let target = (now - *epoch.get_or_insert(now))
            .to_std()
            .unwrap_or_default();
        let elapsed = Duration::from_nanos(self.clock.now().as_u64());
        self.clock.advance(target.saturating_sub(elapsed));
        self.limiter.check().map_err(|not_until| {
            let wait = not_until.wait_time_from(self.clock.now());
            (wait.as_secs() + u64::from(wait.subsec_nanos() > 0)).max(1)
        })
    }
}
