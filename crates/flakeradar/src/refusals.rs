//! The one limit on auditing refused credentials and Scope misses.
//!
//! Anyone can be refused as often as they like, so whether a refusal is written
//! is decided in memory, before the database is touched: one entry for each
//! source, reason, action, Repo and known Caller in a minute. The others are
//! counted and added to that entry's `suppressed` later, when the next entry is
//! written or an admin reads the log. The counts are per process.
//!
//! Denied reads and writes by id hand their Repo lookup and entry to a bounded
//! background path. A full path drops the work and counts it as suppressed, so a
//! response neither waits on the Audit log nor exposes whether an id exists.

// Rust guideline compliant 2026-07-21

use std::collections::{BTreeMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use chrono::{DateTime, Duration, FixedOffset};
use flakeradar_core::auth::{AccessLevel, AuditOutcome, Caller, CallerKind, Scope};
use flakeradar_db::DbError;
use flakeradar_db::audit::{self, AuditRecord, Target};
use sea_orm::DatabaseConnection;
use serde_json::json;

use crate::app::AppState;

/// The action of a refusal that happens before any route is chosen.
pub(crate) const AUTH_REFUSED: &str = "auth.refused";

/// Why a by-id read or write was refused.
pub(crate) const OUTSIDE_SCOPE: &str = "outside_scope";

/// Why a known Caller was refused an action.
const FORBIDDEN: &str = "forbidden";

/// How long one entry stands for the refusals like it.
const WINDOW: Duration = Duration::minutes(1);

/// Sources remembered at once. Past it, new ones share one entry per reason, so
/// neither memory nor the Audit log grows with the number of addresses a client
/// can walk.
const CAPACITY: usize = 1024;

/// The source named by the entry that new sources share when the memory is full.
const OTHER_SOURCES: &str = "other";

/// Entries the /64s of one IPv6 /48 get of their own in a window, for each
/// reason. A site is often given a whole /48, which holds 65,536 of them, so the
/// rest share one entry.
const NETWORK_SOURCES: usize = 8;

/// Lookups and entries one process may queue for its background worker.
///
/// The path must not grow without a bound under a flood, so a request past this
/// many drops its work and counts it as suppressed.
const BACKGROUND_QUEUE: usize = 32;

/// A known Caller's identity in a refusal key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Actor {
    kind: &'static str,
    id: i64,
}

impl Actor {
    fn of(caller: &Caller) -> Option<Self> {
        caller.id.map(|id| Self {
            kind: caller.kind.as_str(),
            id,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    action: &'static str,
    reason: &'static str,
    repo: Option<String>,
    source: String,
    caller: Option<Actor>,
}

#[derive(Debug)]
struct Window {
    opened: DateTime<FixedOffset>,
    /// The entry written for this window, once it is.
    entry: Option<i64>,
    /// Refusals not yet added to an entry.
    suppressed: i64,
    /// The IPv6 /48 of the source.
    network: Option<String>,
    /// The tickets whose entry is neither written nor given up, by the id a
    /// by-id miss named.
    pending: Vec<Option<i64>>,
}

#[derive(Debug, Default)]
struct State {
    windows: BTreeMap<Key, Window>,
    /// Counts of windows that are gone, by the entry they belong to.
    settled: BTreeMap<i64, i64>,
}

impl State {
    fn settle(settled: &mut BTreeMap<i64, i64>, window: &mut Window) {
        if let Some(entry) = window.entry
            && window.suppressed > 0
        {
            *settled.entry(entry).or_default() += window.suppressed;
            window.suppressed = 0;
        }
    }

    /// Drops every window that has ended, keeping its count.
    fn evict(&mut self, now: DateTime<FixedOffset>) {
        let settled = &mut self.settled;
        self.windows.retain(|_, window| {
            let live = now - window.opened < WINDOW;
            if !live {
                Self::settle(settled, window);
            }
            live
        });
    }
}

/// A refusal that is due an Audit entry.
#[derive(Debug)]
pub(crate) struct Ticket {
    key: Key,
    now: DateTime<FixedOffset>,
    /// The id of a by-id miss, which may turn out not to exist.
    id: Option<i64>,
}

/// One by-id miss waiting for its Repo lookup and Audit entry.
#[derive(Debug)]
struct DenialJob {
    pool: DatabaseConnection,
    ticket: Ticket,
    caller: Caller,
    ip: Option<String>,
    target: Target,
    id: i64,
}

#[derive(Debug, Default)]
struct Background {
    queue: VecDeque<DenialJob>,
    running: bool,
}

/// The windows of every source that was refused lately and its background path.
#[derive(Debug, Default)]
pub(crate) struct RefusalLimit {
    state: Mutex<State>,
    background: Mutex<Background>,
}

impl RefusalLimit {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts one refusal, and answers a [`Ticket`] when it is due an entry.
    fn admit(
        &self,
        action: &'static str,
        reason: &'static str,
        repo: Option<&str>,
        caller: Option<&Caller>,
        ip: Option<&str>,
        now: DateTime<FixedOffset>,
    ) -> Option<Ticket> {
        self.admit_as(None, action, reason, repo, caller, ip, now)
    }

    /// [`RefusalLimit::admit`] for a by-id miss, whose target may not exist.
    ///
    /// A pending ticket may end without an entry, so until the window has one,
    /// a miss of another id gets a ticket of its own. Otherwise a probe of a
    /// missing id would hide the real one behind it. A repeat of a pending id
    /// has the same answer, so it is only counted.
    fn admit_miss(
        &self,
        action: &'static str,
        reason: &'static str,
        caller: Option<&Caller>,
        ip: Option<&str>,
        now: DateTime<FixedOffset>,
        id: i64,
    ) -> Option<Ticket> {
        self.admit_as(Some(id), action, reason, None, caller, ip, now)
    }

    /// Whether `ticket` still has to write; if another did, counts it there.
    fn claim(&self, ticket: &Ticket) -> bool {
        match self.state().windows.get_mut(&ticket.key) {
            Some(window) if window.opened == ticket.now && window.entry.is_some() => {
                window.suppressed += 1;
                false
            }
            _ => true,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the key of a refusal, its time and the id it named"
    )]
    fn admit_as(
        &self,
        id: Option<i64>,
        action: &'static str,
        reason: &'static str,
        repo: Option<&str>,
        caller: Option<&Caller>,
        ip: Option<&str>,
        now: DateTime<FixedOffset>,
    ) -> Option<Ticket> {
        let mut key = Key {
            action,
            reason,
            repo: repo.map(str::to_owned),
            source: source_of(ip),
            caller: caller.and_then(Actor::of),
        };
        let network = network_of(ip);
        let mut state = self.state();
        // An expired window is absent for every rule below, including the /48.
        state.evict(now);
        if !state.windows.contains_key(&key)
            && let Some(network) = &network
        {
            let of_network = |(other, window): &(&Key, &Window)| {
                other.action == action
                    && other.reason == reason
                    && window.network.as_ref() == Some(network)
            };
            if state.windows.iter().filter(of_network).count() >= NETWORK_SOURCES {
                network.clone_into(&mut key.source);
            }
        }
        if !state.windows.contains_key(&key) && state.windows.len() >= CAPACITY {
            OTHER_SOURCES.clone_into(&mut key.source);
            if !state.windows.contains_key(&key) {
                // Keep a known Caller's name: make room by dropping an anonymous
                // window rather than merging it into one with another Caller.
                let victim = state
                    .windows
                    .iter()
                    .find(|(other, _)| other.caller.is_none())
                    .map(|(other, _)| other.clone())
                    .or_else(|| state.windows.keys().next().cloned());
                if let Some(victim) = victim
                    && let Some(mut window) = state.windows.remove(&victim)
                {
                    State::settle(&mut state.settled, &mut window);
                }
            }
        }
        let State { windows, settled } = &mut *state;
        match windows.get_mut(&key) {
            Some(window) if now - window.opened < WINDOW => {
                let another = id.is_some() && !window.pending.contains(&id);
                if window.entry.is_none() && (window.pending.is_empty() || another) {
                    if window.pending.is_empty() {
                        window.opened = now;
                    }
                    window.pending.push(id);
                    let opened = window.opened;
                    return Some(Ticket {
                        key,
                        now: opened,
                        id,
                    });
                }
                window.suppressed += 1;
                None
            }
            Some(window) => {
                State::settle(settled, window);
                let carried = window.suppressed;
                *window = Window {
                    opened: now,
                    entry: None,
                    suppressed: carried,
                    network: network.filter(|network| *network != key.source),
                    pending: vec![id],
                };
                Some(Ticket { key, now, id })
            }
            None => {
                let _ = windows.insert(
                    key.clone(),
                    Window {
                        opened: now,
                        entry: None,
                        suppressed: 0,
                        // The shared entry of a network is not one of its own entries.
                        network: network.filter(|network| *network != key.source),
                        pending: vec![id],
                    },
                );
                Some(Ticket { key, now, id })
            }
        }
    }

    fn written(&self, ticket: &Ticket, entry: i64) {
        if let Some(window) = self.state().windows.get_mut(&ticket.key)
            && window.opened == ticket.now
        {
            window.entry = Some(entry);
            window.pending.clear();
        }
    }

    /// Counts admitted work the background path could not take.
    fn abandon(&self, ticket: &Ticket) {
        if let Some(window) = self.state().windows.get_mut(&ticket.key)
            && window.opened == ticket.now
        {
            window.pending.retain(|id| *id != ticket.id);
            window.suppressed += 1;
        }
    }

    /// Drops a window whose target did not exist, which leaves no entry.
    fn cancel(&self, ticket: &Ticket) {
        let mut state = self.state();
        if let Some(window) = state.windows.get_mut(&ticket.key)
            && window.opened == ticket.now
            && window.entry.is_none()
        {
            window.pending.retain(|id| *id != ticket.id);
            if window.pending.is_empty() && window.suppressed == 0 {
                let _ = state.windows.remove(&ticket.key);
            }
        }
    }

    /// Takes the counts that entries are still owed, `live` windows' too.
    fn take_counts(&self, live: bool) -> BTreeMap<i64, i64> {
        let mut state = self.state();
        let State { windows, settled } = &mut *state;
        if live {
            for window in windows.values_mut() {
                State::settle(settled, window);
            }
        }
        std::mem::take(settled)
    }
}

/// What refusals from `ip` are counted under. One host can walk its IPv6 /64.
fn source_of(ip: Option<&str>) -> String {
    let text = ip.unwrap_or_default();
    match text.parse::<IpAddr>() {
        Ok(IpAddr::V6(v6)) => {
            let [a, b, c, d, ..] = v6.segments();
            format!("{}/64", Ipv6Addr::new(a, b, c, d, 0, 0, 0, 0))
        }
        _ => text.to_owned(),
    }
}

/// The /48 of an IPv6 address.
fn network_of(ip: Option<&str>) -> Option<String> {
    let IpAddr::V6(v6) = ip?.parse().ok()? else {
        return None;
    };
    let [a, b, c, ..] = v6.segments();
    Some(format!("{}/48", Ipv6Addr::new(a, b, c, 0, 0, 0, 0, 0)))
}

/// The Caller of a request that proved nothing.
fn nobody() -> Caller {
    Caller {
        kind: CallerKind::Anonymous,
        id: None,
        name: String::new(),
        access: AccessLevel::Read,
        scope: Scope::Repos(std::collections::BTreeSet::new()),
        client_name: None,
        secret_id: None,
    }
}

/// Records a refused request, when the limit says it is due.
///
/// `caller` is who was refused, where the request proved who that is.
pub(crate) async fn record(
    state: &AppState,
    action: &'static str,
    reason: &'static str,
    caller: Option<&Caller>,
    ip: Option<&str>,
) {
    let now = state.clock().now();
    if let Some(ticket) = state
        .refusals()
        .admit(action, reason, None, caller, ip, now)
    {
        write(state, ticket, caller, None, None, None, ip).await;
    }
}

/// Records a forbidden request of a known Caller, keyed by Caller, action and
/// Repo, through the same limit.
pub(crate) async fn record_known(
    state: &AppState,
    caller: &Caller,
    ip: Option<&str>,
    action: &'static str,
    repo: Option<&str>,
    target: Option<&str>,
) {
    record_known_on(
        state.pool(),
        state.refusals(),
        state.clock().now(),
        caller,
        ip,
        action,
        repo,
        target,
    )
    .await;
}

/// [`record_known`] over the pool and limit a background task owns.
#[expect(
    clippy::too_many_arguments,
    reason = "a refusal names its Caller, address, action, Repo and target"
)]
pub(crate) async fn record_known_on(
    pool: &DatabaseConnection,
    refusals: &RefusalLimit,
    now: DateTime<FixedOffset>,
    caller: &Caller,
    ip: Option<&str>,
    action: &'static str,
    repo: Option<&str>,
    target: Option<&str>,
) {
    if let Some(ticket) = refusals.admit(action, FORBIDDEN, repo, Some(caller), ip, now) {
        write_on(pool, refusals, ticket, Some(caller), None, repo, target, ip).await;
    }
}

/// [`RefusalLimit::admit`] on the state's limit and clock.
pub(crate) fn admit(
    state: &AppState,
    action: &'static str,
    reason: &'static str,
    caller: Option<&Caller>,
    ip: Option<&str>,
) -> Option<Ticket> {
    let now = state.clock().now();
    state
        .refusals()
        .admit(action, reason, None, caller, ip, now)
}

/// Writes the entry of `ticket`. A failure is logged, and the refusal stands.
pub(crate) async fn write(
    state: &AppState,
    ticket: Ticket,
    caller: Option<&Caller>,
    client_name: Option<&str>,
    repo: Option<&str>,
    target: Option<&str>,
    ip: Option<&str>,
) {
    write_on(
        state.pool(),
        state.refusals(),
        ticket,
        caller,
        client_name,
        repo,
        target,
        ip,
    )
    .await;
}

/// [`write()`] over the pool and limit a background task owns.
#[expect(
    clippy::too_many_arguments,
    reason = "an entry names its ticket, Caller, client, Repo, target and address"
)]
async fn write_on(
    pool: &DatabaseConnection,
    refusals: &RefusalLimit,
    ticket: Ticket,
    caller: Option<&Caller>,
    client_name: Option<&str>,
    repo: Option<&str>,
    target: Option<&str>,
    ip: Option<&str>,
) {
    flush_on(pool, refusals, false).await;
    let mut who = caller.cloned().unwrap_or_else(nobody);
    if let Some(name) = client_name {
        who.client_name = Some(name.to_owned());
    }
    let entry = AuditRecord {
        caller: &who,
        ip,
        action: ticket.key.action,
        repo,
        target,
        outcome: AuditOutcome::Denied,
        detail: Some(json!({
            "reason": ticket.key.reason,
            "source": ticket.key.source,
            "suppressed": 0,
        })),
        at: ticket.now,
    };
    match audit::record_returning_id(pool, entry).await {
        Ok(id) => refusals.written(&ticket, id),
        Err(error) => warn(&error),
    }
}

/// Adds the counted refusals to their entries, `live` windows' too, in one
/// statement.
pub(crate) async fn flush(state: &AppState, live: bool) {
    flush_on(state.pool(), state.refusals(), live).await;
}

/// [`flush`] over the pool and limit a background task owns.
async fn flush_on(pool: &DatabaseConnection, refusals: &RefusalLimit, live: bool) {
    let counts: Vec<(i64, i64)> = refusals.take_counts(live).into_iter().collect();
    if let Err(error) = audit::add_suppressed_many(pool, &counts).await {
        warn(&error);
    }
}

/// Hands a by-id miss to the bounded background denial path.
///
/// The in-memory limit runs first; the background path then looks the Repo up
/// and writes one entry when the target exists. An id that does not exist
/// leaves no entry.
#[expect(
    clippy::too_many_arguments,
    reason = "a miss names its pool, limit, clock, Caller, address, action and target"
)]
pub(crate) fn deny_miss(
    pool: DatabaseConnection,
    refusals: &Arc<RefusalLimit>,
    now: DateTime<FixedOffset>,
    caller: &Caller,
    ip: Option<&str>,
    action: &'static str,
    target: Target,
    id: i64,
) {
    let Some(ticket) = refusals.admit_miss(action, OUTSIDE_SCOPE, Some(caller), ip, now, id) else {
        return;
    };
    let caller = caller.clone();
    let ip = ip.map(str::to_owned);
    let start = {
        let mut background = refusals
            .background
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if background.queue.len() >= BACKGROUND_QUEUE {
            drop(background);
            refusals.abandon(&ticket);
            return;
        }
        background.queue.push_back(DenialJob {
            pool,
            ticket,
            caller,
            ip,
            target,
            id,
        });
        if background.running {
            false
        } else {
            background.running = true;
            true
        }
    };
    if start {
        let worker = Arc::clone(refusals);
        drop(tokio::spawn(async move { worker.run().await }));
    }
}

impl RefusalLimit {
    /// Drains the background queue, one lookup and entry at a time.
    async fn run(self: Arc<Self>) {
        loop {
            let job = {
                let mut background = self
                    .background
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if let Some(job) = background.queue.pop_front() {
                    job
                } else {
                    background.running = false;
                    return;
                }
            };
            let repo = audit::target_repo_of(&job.pool, job.target, job.id).await;
            match repo {
                Ok(Some(repo)) if self.claim(&job.ticket) => {
                    write_on(
                        &job.pool,
                        &self,
                        job.ticket,
                        Some(&job.caller),
                        None,
                        Some(&repo),
                        Some(&job.id.to_string()),
                        job.ip.as_deref(),
                    )
                    .await;
                }
                Ok(Some(_)) => {}
                Ok(None) => self.cancel(&job.ticket),
                Err(error) => {
                    warn(&error);
                    self.cancel(&job.ticket);
                }
            }
        }
    }
}

/// [`deny_miss`] on one app state.
pub(crate) fn deny_miss_on(
    state: &AppState,
    caller: &Caller,
    ip: Option<&str>,
    action: &'static str,
    target: Target,
    id: i64,
) {
    let refusals = state.shared_refusals();
    deny_miss(
        state.pool().clone(),
        &refusals,
        state.clock().now(),
        caller,
        ip,
        action,
        target,
        id,
    );
}

fn warn(error: &DbError) {
    tracing::warn!(
        name: "auth.audit_refusal.failed",
        error = %error,
        "a refused request could not be recorded",
    );
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Duration};

    use super::{CAPACITY, OTHER_SOURCES, RefusalLimit};

    #[test]
    fn the_subnets_of_one_48_share_an_entry_past_a_few() {
        let limit = RefusalLimit::default();
        let now = DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant");
        let admit = |ip: String| limit.admit("a", "r", None, None, Some(&ip), now);
        let admitted = (0..1200)
            .filter_map(|n| admit(format!("2001:db8:1:{n:x}::1")))
            .count();
        assert_eq!(admitted, super::NETWORK_SOURCES + 1);
        assert!(admit("2001:db8:2::1".to_owned()).is_some(), "another /48");
    }

    #[test]
    fn an_expired_window_is_absent_before_the_48_rule() {
        let limit = RefusalLimit::default();
        let start = DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant");
        for minute in 0..127 {
            let now = start + Duration::minutes(minute);
            for n in 0..8 {
                let ip = format!("2001:db8:1:{}::1", minute * 8 + n);
                let _ = limit.admit("a", "r", None, None, Some(&ip), now);
            }
        }
        let now = start + Duration::minutes(127);
        let last_minute = (0..1016)
            .filter(|n| {
                let ip = format!("2001:db8:1:{n}::1");
                limit.admit("a", "r", None, None, Some(&ip), now).is_some()
            })
            .count();
        assert!(
            last_minute <= 9,
            "wrote {last_minute} entries in one minute"
        );
    }

    #[test]
    fn many_sources_cannot_grow_the_memory_or_the_entries() {
        let limit = RefusalLimit::default();
        let now = DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant");
        let admit = |n: usize, now| {
            let ip = format!("10.0.{}.{}", n / 256, n % 256);
            limit.admit("a", "r", None, None, Some(&ip), now)
        };
        let admitted = (0..CAPACITY * 4).filter_map(|n| admit(n, now)).count();
        assert_eq!(admitted, CAPACITY + 1, "one shared entry past the capacity");
        assert!(limit.state().windows.len() <= CAPACITY + 1);

        let ticket = admit(CAPACITY * 5, now + Duration::minutes(1)).expect("room again");
        assert_ne!(ticket.key.source, OTHER_SOURCES);
        assert_eq!(limit.state().windows.len(), 1);
    }

    #[test]
    fn a_pending_miss_does_not_hide_the_one_after_it() {
        let limit = RefusalLimit::default();
        let now = DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant");
        let admit = |id| limit.admit_miss("a", "r", None, Some("192.0.2.1"), now, id);
        let missing = admit(999).expect("the first miss is looked up");
        let real = admit(1).expect("the one behind a pending lookup is too");
        let other = admit(2).expect("and so is another id");
        assert!(
            admit(1).is_none(),
            "a repeat of a pending id is only counted"
        );

        limit.cancel(&missing);
        assert!(limit.claim(&real), "the real miss is written");
        limit.written(&real, 7);

        assert!(!limit.claim(&other), "one entry for the window");
        assert!(admit(3).is_none(), "no lookup once the entry exists");
        assert_eq!(limit.take_counts(true).get(&7), Some(&3));
    }
}
