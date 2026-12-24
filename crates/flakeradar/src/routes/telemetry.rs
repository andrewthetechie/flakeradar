//! The dashboard's browser intake: `POST /api/telemetry/browser`.
//!
//! A hostile browser is the threat model. The route needs a User session (the
//! default-deny gate already requires a matching `Origin` for a cookie write),
//! refuses an API token, bounds the body to [`BODY_LIMIT`], limits each User
//! and the whole process, and checks every record against the routes and assets
//! the server serves. It answers `204` in every accepted case, also when
//! dashboard telemetry is off, and it writes no Audit log entry.

// Rust guideline compliant 2026-07-21

use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Extension, FromRequestParts, State};
use axum::http::StatusCode;
use axum::http::header::RETRY_AFTER;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use chrono::{DateTime, FixedOffset};
use governor::clock::{Clock as _, FakeRelativeClock};
use governor::middleware::NoOpMiddleware;
use governor::state::keyed::HashMapStateStore;
use governor::state::{InMemoryState, NotKeyed};
use governor::{Quota, RateLimiter};

use crate::app::AppState;
use crate::caller::Auth;
use crate::error::{ApiError, RouteResult};
use crate::extract::SecretJson;
use crate::settings::telemetry::SamplerSetting;
use crate::telemetry::browser::{self, Batch, INTAKE_PATH, Known};

/// The largest body the intake accepts.
pub const BODY_LIMIT: usize = 64 * 1024;

/// Batches one User may send at once, and how long one more takes.
///
/// The dashboard sends a batch every 10 seconds and when the page hides, so 12
/// at once covers a burst of hidden pages and one batch per 5 seconds is twice
/// the steady rate.
const USER_LIMIT: (u32, Duration) = (12, Duration::from_secs(5));

/// Batches the whole process may take at once, and how long one more takes.
///
/// One batch per 100 ms is enough for hundreds of open tabs, while a flood of
/// sessions cannot use up the server's database or CPU.
const TOTAL_LIMIT: (u32, Duration) = (600, Duration::from_millis(100));

/// A bool-like rate limiter over the process's clock.
type DirectLimiter =
    RateLimiter<NotKeyed, InMemoryState, FakeRelativeClock, NoOpMiddleware<governor::nanos::Nanos>>;

/// A rate limiter with one bucket per User.
type UserLimiter = RateLimiter<
    i64,
    HashMapStateStore<i64>,
    FakeRelativeClock,
    NoOpMiddleware<governor::nanos::Nanos>,
>;

/// One limiter of `burst` requests and one more every `refill`.
fn limiter_quota((burst, refill): (u32, Duration)) -> Quota {
    let burst = NonZeroU32::new(burst).unwrap_or(NonZeroU32::MIN);
    Quota::with_period(refill)
        .unwrap_or_else(|| Quota::per_minute(burst))
        .allow_burst(burst)
}

/// The per-User and process-wide limits.
pub struct IntakeLimit {
    clock: FakeRelativeClock,
    epoch: Mutex<Option<DateTime<FixedOffset>>>,
    /// One bucket per User id. The key is a User, so the map is bounded by the
    /// User table and never needs an eviction pass.
    users: UserLimiter,
    total: DirectLimiter,
}

impl std::fmt::Debug for IntakeLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("IntakeLimit")
    }
}

impl Default for IntakeLimit {
    fn default() -> Self {
        Self::with_quotas(USER_LIMIT, TOTAL_LIMIT)
    }
}

impl IntakeLimit {
    /// A limit with the given User and process quotas.
    fn with_quotas(user: (u32, Duration), total: (u32, Duration)) -> Self {
        let clock = FakeRelativeClock::default();
        Self {
            users: RateLimiter::hashmap_with_clock(limiter_quota(user), clock.clone()),
            total: RateLimiter::direct_with_clock(limiter_quota(total), clock.clone()),
            clock,
            epoch: Mutex::new(None),
        }
    }

    /// Spends one batch for `user` at `now`.
    ///
    /// # Errors
    ///
    /// Returns the seconds to wait when either limit is reached.
    pub(crate) fn check(&self, user: i64, now: DateTime<FixedOffset>) -> Result<(), u64> {
        let mut epoch = self.epoch.lock().unwrap_or_else(PoisonError::into_inner);
        let target = (now - *epoch.get_or_insert(now))
            .to_std()
            .unwrap_or_default();
        let elapsed = Duration::from_nanos(self.clock.now().as_u64());
        self.clock.advance(target.saturating_sub(elapsed));
        drop(epoch);
        if let Err(not_until) = self.users.check_key(&user) {
            return Err(retry_after(not_until.wait_time_from(self.clock.now())));
        }
        if let Err(not_until) = self.total.check() {
            return Err(retry_after(not_until.wait_time_from(self.clock.now())));
        }
        Ok(())
    }
}

/// Whole seconds to wait, at least 1.
fn retry_after(wait: Duration) -> u64 {
    (wait.as_secs() + u64::from(wait.subsec_nanos() > 0)).max(1)
}

/// What every intake request reaches.
pub(crate) struct Intake {
    limit: IntakeLimit,
    routes: Vec<String>,
}

impl std::fmt::Debug for Intake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Intake")
            .field("routes", &self.routes.len())
            .finish_non_exhaustive()
    }
}

/// The intake route.
pub fn router() -> Router<AppState> {
    let document = crate::docs::document();
    let mut routes: Vec<String> = document.paths.paths.keys().cloned().collect();
    routes.sort();
    let intake = Arc::new(Intake {
        limit: IntakeLimit::default(),
        routes,
    });
    Router::new()
        .route(INTAKE_PATH, post(browser_intake))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(Extension(intake))
}

/// The User id of an intake request, which must come from a User session.
pub(crate) struct IntakeUser(i64);

impl FromRequestParts<AppState> for IntakeUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let auth = Auth::from_request_parts(parts, state).await?;
        if !auth.via_cookie {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "A User session is required",
            ));
        }
        #[expect(
            clippy::expect_used,
            reason = "a cookie session resolves only to a User with an id"
        )]
        let id = auth
            .caller
            .id
            .expect("a cookie session always names its User");
        Ok(Self(id))
    }
}

/// Accepts one batch of the dashboard's records.
///
/// # Errors
///
/// Answers 401 without a session, 403 for an API token, 413 for a body over
/// [`BODY_LIMIT`], 415 for another content type, 422 for an unusable body, and
/// 429 over a limit. It never writes an Audit log entry.
#[utoipa::path(post, path = "/api/telemetry/browser", tag = "auth", request_body = Batch,
    responses(
        (status = 204, description = "Accepted, or dropped when dashboard telemetry is off"),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "A User session is required"),
        (status = 413, description = "The body exceeds 64 KiB"),
        (status = 429, description = "Too many batches")
    ),
    security(("session" = []))
)]
pub(crate) async fn browser_intake(
    State(state): State<AppState>,
    Extension(intake): Extension<Arc<Intake>>,
    user: IntakeUser,
    SecretJson(batch): SecretJson<Batch>,
) -> RouteResult<Response> {
    if let Err(wait) = intake.limit.check(user.0, state.clock().now()) {
        return Ok((
            StatusCode::TOO_MANY_REQUESTS,
            [(RETRY_AFTER, wait.to_string())],
        )
            .into_response());
    }
    if !state.settings().telemetry.dashboard {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let scripts = |script: &str| crate::app::serves_asset(state.assets(), script);
    let known = Known {
        routes: &intake.routes,
        scripts: &scripts,
    };
    let records = browser::check(batch, &known);
    if records.is_empty() {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let sampler = state
        .settings()
        .telemetry
        .export
        .as_ref()
        .map_or(SamplerSetting::ParentAlwaysOn, |export| export.sampler);
    let (spans, errors) = browser::translate(records, state.clock().now().into(), &sampler);
    if let Some(sink) = state.telemetry().browser.as_ref() {
        sink.send(spans, errors);
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use chrono::{DateTime, FixedOffset};

    use super::{Intake, IntakeLimit};

    fn instant(seconds: i64) -> DateTime<FixedOffset> {
        DateTime::from_timestamp(seconds, 0)
            .expect("a timestamp")
            .fixed_offset()
    }

    #[test]
    fn a_flood_stops_at_its_user_limit_and_another_user_still_works() {
        let limit =
            IntakeLimit::with_quotas((2, Duration::from_secs(10)), (3, Duration::from_secs(10)));
        let now = instant(1_700_000_000);
        assert_eq!(limit.check(1, now), Ok(()));
        assert_eq!(limit.check(1, now), Ok(()));
        assert_eq!(limit.check(1, now), Err(10));
        assert_eq!(limit.check(2, now), Ok(()));
        assert_eq!(limit.check(2, now), Err(10));
        // Once the refill passes, the User is allowed one more.
        assert_eq!(limit.check(1, instant(1_700_000_010)), Ok(()));
    }

    #[test]
    fn the_process_limit_refuses_every_user_and_says_how_long_to_wait() {
        let limit = IntakeLimit::with_quotas(
            (5, Duration::from_secs(10)),
            (2, Duration::from_millis(1_500)),
        );
        let now = instant(1_700_000_000);
        assert_eq!(limit.check(1, now), Ok(()));
        assert_eq!(limit.check(2, now), Ok(()));
        assert_eq!(limit.check(3, now), Err(2));
        assert_eq!(limit.check(4, instant(1_700_000_002)), Ok(()));
    }

    #[test]
    fn debug_output_names_the_limiter_and_only_counts_the_routes() {
        let intake = Intake {
            limit: IntakeLimit::default(),
            routes: vec!["/api/tests".to_owned()],
        };
        assert_eq!(format!("{:?}", intake.limit), "IntakeLimit");
        assert_eq!(format!("{intake:?}"), "Intake { routes: 1, .. }");
    }
}
