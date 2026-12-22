//! The one limit on auditing refused credentials.
//!
//! Anyone can be refused as often as they like, so whether a refusal is written
//! is decided in memory, before the database is touched: one entry for each
//! source, reason and action in a minute. The others are counted and added to
//! that entry's `suppressed` later, when the next entry is written or an admin
//! reads the log. The counts are per process.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Mutex, MutexGuard, PoisonError};

use chrono::{DateTime, Duration, FixedOffset};
use flakeradar_core::auth::{AccessLevel, AuditOutcome, Caller, CallerKind, Scope};
use flakeradar_db::DbError;
use flakeradar_db::audit::{self, AuditRecord};
use serde_json::json;

use crate::app::AppState;

/// The action of a refusal that happens before any route is chosen.
pub(crate) const AUTH_REFUSED: &str = "auth.refused";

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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    action: &'static str,
    reason: &'static str,
    source: String,
    caller: Option<i64>,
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
}

/// The windows of every source that was refused lately.
#[derive(Debug, Default)]
pub(crate) struct RefusalLimit {
    state: Mutex<State>,
}

impl RefusalLimit {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts one refusal, and answers a [`Ticket`] when it is due an entry.
    pub(crate) fn admit(
        &self,
        action: &'static str,
        reason: &'static str,
        caller: Option<i64>,
        ip: Option<&str>,
        now: DateTime<FixedOffset>,
    ) -> Option<Ticket> {
        let mut key = Key {
            action,
            reason,
            source: source_of(ip),
            caller,
        };
        let network = network_of(ip);
        let mut state = self.state();
        if !state.windows.contains_key(&key)
            && let Some(network) = &network
        {
            let of_network = |(other, window): &(&Key, &Window)| {
                other.action == action
                    && other.reason == reason
                    && window.network.as_ref() == Some(network)
                    && now - window.opened < WINDOW
            };
            if state.windows.iter().filter(of_network).count() >= NETWORK_SOURCES {
                network.clone_into(&mut key.source);
                key.caller = None;
            }
        }
        if !state.windows.contains_key(&key) && state.windows.len() >= CAPACITY {
            state.evict(now);
            if state.windows.len() >= CAPACITY {
                OTHER_SOURCES.clone_into(&mut key.source);
                key.caller = None;
            }
        }
        let State { windows, settled } = &mut *state;
        let carried = match windows.get_mut(&key) {
            Some(window) if now - window.opened < WINDOW => {
                window.suppressed += 1;
                return None;
            }
            Some(window) => {
                State::settle(settled, window);
                // Left only when the old entry was never written.
                window.suppressed
            }
            None => 0,
        };
        let _ = windows.insert(
            key.clone(),
            Window {
                opened: now,
                entry: None,
                suppressed: carried,
                // The shared entry of a network is not one of its own entries.
                network: network.filter(|network| *network != key.source),
            },
        );
        Some(Ticket { key, now })
    }

    fn written(&self, ticket: &Ticket, entry: i64) {
        if let Some(window) = self.state().windows.get_mut(&ticket.key)
            && window.opened == ticket.now
        {
            window.entry = Some(entry);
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
    let id = caller.and_then(|caller| caller.id);
    if let Some(ticket) = admit(state, action, reason, id, ip) {
        write(state, ticket, caller, None, ip).await;
    }
}

/// [`RefusalLimit::admit`] on the state's limit and clock.
pub(crate) fn admit(
    state: &AppState,
    action: &'static str,
    reason: &'static str,
    caller: Option<i64>,
    ip: Option<&str>,
) -> Option<Ticket> {
    let now = state.clock().now();
    state.refusals().admit(action, reason, caller, ip, now)
}

/// Writes the entry of `ticket`. A failure is logged, and the refusal stands.
pub(crate) async fn write(
    state: &AppState,
    ticket: Ticket,
    caller: Option<&Caller>,
    client_name: Option<&str>,
    ip: Option<&str>,
) {
    flush(state, false).await;
    let mut who = caller.cloned().unwrap_or_else(nobody);
    if let Some(name) = client_name {
        who.client_name = Some(name.to_owned());
    }
    let entry = AuditRecord {
        caller: &who,
        ip,
        action: ticket.key.action,
        repo: None,
        target: None,
        outcome: AuditOutcome::Denied,
        detail: Some(json!({
            "reason": ticket.key.reason,
            "source": ticket.key.source,
            "suppressed": 0,
        })),
        at: ticket.now,
    };
    match audit::record_returning_id(state.pool(), entry).await {
        Ok(id) => state.refusals().written(&ticket, id),
        Err(error) => warn(&error),
    }
}

/// Adds the counted refusals to their entries, `live` windows' too.
pub(crate) async fn flush(state: &AppState, live: bool) {
    for (entry, count) in state.refusals().take_counts(live) {
        if let Err(error) = audit::add_suppressed(state.pool(), entry, count).await {
            warn(&error);
        }
    }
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
        let admit = |ip: String| limit.admit("a", "r", None, Some(&ip), now);
        let admitted = (0..1200)
            .filter_map(|n| admit(format!("2001:db8:1:{n:x}::1")))
            .count();
        assert_eq!(admitted, super::NETWORK_SOURCES + 1);
        assert!(admit("2001:db8:2::1".to_owned()).is_some(), "another /48");
    }

    #[test]
    fn many_sources_cannot_grow_the_memory_or_the_entries() {
        let limit = RefusalLimit::default();
        let now = DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant");
        let admit = |n: usize, now| {
            limit.admit(
                "a",
                "r",
                None,
                Some(&format!("10.0.{}.{}", n / 256, n % 256)),
                now,
            )
        };
        let admitted = (0..CAPACITY * 4).filter_map(|n| admit(n, now)).count();
        assert_eq!(admitted, CAPACITY + 1, "one shared entry past the capacity");
        assert_eq!(limit.state().windows.len(), CAPACITY + 1);

        let ticket = admit(CAPACITY * 5, now + Duration::minutes(1)).expect("room again");
        assert_ne!(ticket.key.source, OTHER_SOURCES);
        assert_eq!(limit.state().windows.len(), 1);
    }
}
