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
//!
//! Each key performs at most 33 lookups in a window: the running lookup plus at
//! most 32 queued targets. A stream of missing ids therefore cannot become one
//! lookup per request, and a window that spends them all without finding a row
//! stands in one entry without a Repo, which says nothing about any id.
//! A failed window write releases the key for its next refusal, and a failed
//! count flush keeps the counts for the next try. What waits for an entry is an
//! [`AuditCaller`], never a `Caller`: an entry needs no Access or Scope, and a
//! copy kept for a minute must not carry one.

// Rust guideline compliant 2026-07-21

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use chrono::{DateTime, Duration, FixedOffset};
use flakeradar_core::auth::{AuditOutcome, Caller, CallerKind};
use flakeradar_db::DbError;
use flakeradar_db::audit::{self, AuditCaller, AuditRecord, Target};
use sea_orm::DatabaseConnection;
use serde_json::json;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;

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

/// Repo names one Caller, action and reason may separate in a window.
///
/// A client chooses the Repo it names, so after this many names the Repo leaves
/// the key and the rest share one entry. Raising it lets one Caller write more
/// entries per minute; lowering it merges Repos sooner.
const REPO_SOURCES: usize = 8;

/// Lookups and entries one process may queue for its background worker.
///
/// The path must not grow without a bound under a flood, so a request past this
/// many drops its work and counts it as suppressed.
const BACKGROUND_QUEUE: usize = 32;

/// Targets one key's window may try, its running lookup included.
///
/// One lookup runs and at most `BACKGROUND_QUEUE` suppressed targets wait behind
/// it, so a flood of missing ids costs a key at most this many lookups per
/// window. Raising it multiplies the work a key can ask of the database in a
/// minute; lowering it lets fewer missing ids hide an existing one.
const MAX_LOOKUPS: usize = BACKGROUND_QUEUE + 1;

/// Refusal entries one process may be writing at once.
///
/// Each synchronous refusal writes in its own task so a client that hangs up
/// cannot cancel the entry. This cap keeps a flood of refusals from spawning
/// unbounded tasks; work past it counts as suppressed on its window instead.
const WRITE_TASKS: usize = BACKGROUND_QUEUE;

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

/// The identity of one Caller, action and reason for the Repo-name limit.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RepoKey {
    action: &'static str,
    reason: &'static str,
    caller: Option<Actor>,
}

/// The Repo names one [`RepoKey`] has named in its window.
#[derive(Debug)]
struct RepoWindow {
    opened: DateTime<FixedOffset>,
    names: BTreeSet<String>,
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
    /// Whether background work for this window is still running.
    in_flight: bool,
    /// The target of the running denial lookup, when there is one.
    running: Option<(Target, i64)>,
    /// Suppressed targets waiting behind the running lookup, oldest first.
    pending: VecDeque<PendingDenial>,
    /// Lookups this window has started or queued.
    lookups: usize,
}

/// One suppressed by-id miss whose target still needs a lookup.
#[derive(Debug, Clone)]
struct PendingDenial {
    caller: AuditCaller,
    ip: Option<String>,
    target: Target,
    id: i64,
    at: DateTime<FixedOffset>,
}

/// A value that knows when its entry opened.
trait Opened {
    fn opened(&self) -> DateTime<FixedOffset>;
}

impl Opened for Window {
    fn opened(&self) -> DateTime<FixedOffset> {
        self.opened
    }
}

impl Opened for RepoWindow {
    fn opened(&self) -> DateTime<FixedOffset> {
        self.opened
    }
}

/// A `BTreeMap` that owns its capacity, entry lifetime and eviction order.
///
/// Inserting into a full map removes the preferred key when one is named,
/// otherwise the first key in map order. Expiring removes every entry that
/// reached the map's lifetime at the given instant.
#[derive(Debug)]
struct BoundedMap<K, V> {
    entries: BTreeMap<K, V>,
    capacity: usize,
    lifetime: Option<Duration>,
}

impl<K: Ord + Clone, V> BoundedMap<K, V> {
    fn new(capacity: usize, lifetime: Option<Duration>) -> Self {
        Self {
            entries: BTreeMap::new(),
            capacity,
            lifetime,
        }
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn contains_key(&self, key: &K) -> bool {
        self.entries.contains_key(key)
    }

    fn get(&self, key: &K) -> Option<&V> {
        self.entries.get(key)
    }

    fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        self.entries.get_mut(key)
    }

    fn remove(&mut self, key: &K) -> Option<V> {
        self.entries.remove(key)
    }

    fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.entries.iter()
    }

    fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.entries.values_mut()
    }

    #[cfg(test)]
    fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.values()
    }

    /// Makes room for one entry, answering the evicted one when the map was
    /// full.
    fn make_room(&mut self, preferred: impl Fn(&K) -> bool) -> Option<(K, V)> {
        if self.entries.len() < self.capacity {
            return None;
        }
        let victim = self
            .entries
            .keys()
            .find(|key| preferred(key))
            .or_else(|| self.entries.keys().next())
            .cloned()?;
        self.entries.remove_entry(&victim)
    }

    /// Inserts one entry, evicting the first or preferred key when full.
    fn insert(&mut self, key: K, value: V, preferred: impl Fn(&K) -> bool) -> Option<(K, V)> {
        let evicted = self.make_room(preferred);
        let _ = self.entries.insert(key, value);
        evicted
    }

    /// Removes and answers every entry that reached the map's lifetime at
    /// `now`.
    fn expire(&mut self, now: DateTime<FixedOffset>) -> Vec<(K, V)>
    where
        V: Opened,
    {
        let Some(lifetime) = self.lifetime else {
            return Vec::new();
        };
        self.entries
            .extract_if(.., |_, value| now - value.opened() >= lifetime)
            .collect()
    }
}

impl<K: Ord, V> std::ops::Index<&K> for BoundedMap<K, V> {
    type Output = V;

    fn index(&self, index: &K) -> &V {
        std::ops::Index::index(&self.entries, index)
    }
}

#[derive(Debug)]
struct State {
    windows: BoundedMap<Key, Window>,
    /// Counts of windows that are gone, by the entry they belong to.
    settled: BTreeMap<i64, i64>,
    /// Counts of entry-less windows that expired, by the key they belong to.
    carried: BoundedMap<Key, i64>,
    /// Repo names each Caller, action and reason has named this window.
    repos: BoundedMap<RepoKey, RepoWindow>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            windows: BoundedMap::new(CAPACITY, Some(WINDOW)),
            settled: BTreeMap::new(),
            carried: BoundedMap::new(CAPACITY, None),
            repos: BoundedMap::new(CAPACITY, Some(WINDOW)),
        }
    }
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

    /// Drops a window, carrying or settling its counts.
    fn drop_window(
        settled: &mut BTreeMap<i64, i64>,
        carried: &mut BoundedMap<Key, i64>,
        key: Key,
        window: &mut Window,
    ) {
        if window.entry.is_some() {
            Self::settle(settled, window);
            return;
        }
        if window.suppressed == 0 {
            return;
        }
        let _ = carried.make_room(|_| false);
        let count = carried.get(&key).copied().unwrap_or(0) + window.suppressed;
        let _ = carried.insert(key, count, |_| false);
        window.suppressed = 0;
    }

    /// Drops every window that has ended, keeping its count.
    fn evict(&mut self, now: DateTime<FixedOffset>) {
        let expired = self.windows.expire(now);
        for (key, mut window) in expired {
            Self::drop_window(&mut self.settled, &mut self.carried, key, &mut window);
        }
        let _ = self.repos.expire(now);
    }

    /// Whether `repo` stays in its key, recording it for the window.
    fn keep_repo(
        &mut self,
        action: &'static str,
        reason: &'static str,
        caller: Option<&Actor>,
        repo: &str,
        now: DateTime<FixedOffset>,
    ) -> bool {
        let key = RepoKey {
            action,
            reason,
            caller: caller.cloned(),
        };
        if let Some(window) = self.repos.get_mut(&key) {
            if window.names.len() < REPO_SOURCES || window.names.contains(repo) {
                let _ = window.names.insert(repo.to_owned());
                return true;
            }
            return false;
        }
        let mut names = BTreeSet::new();
        let _ = names.insert(repo.to_owned());
        let _ = self
            .repos
            .insert(key, RepoWindow { opened: now, names }, |_| false);
        true
    }
}

/// A refusal that is due an Audit entry.
#[derive(Debug)]
pub(crate) struct Ticket {
    key: Key,
    /// The `opened` instant of the window this ticket belongs to.
    opened: DateTime<FixedOffset>,
    /// The instant of the refusal this ticket records.
    now: DateTime<FixedOffset>,
    /// Whether the refusal was already counted in the window's suppressed total.
    counted: bool,
}

/// How a ticket ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// The entry was written with its Audit id.
    Written(i64),
    /// The entry could not be written; the refusal keeps its count.
    Failed,
    /// A path could not take the admitted work; it counts as a failed write.
    Abandoned,
    /// A lookup could not run; the window is released without counting.
    Cancelled,
}

/// One by-id miss waiting for its Repo lookup and Audit entry.
#[derive(Debug)]
struct DenialJob {
    pool: DatabaseConnection,
    ticket: Ticket,
    caller: AuditCaller,
    ip: Option<String>,
    target: Target,
    id: i64,
}

#[derive(Debug, Default)]
struct Background {
    queue: VecDeque<DenialJob>,
    running: bool,
    worker: Option<JoinHandle<()>>,
}

/// The windows of every source that was refused lately and its background path.
#[derive(Debug)]
pub(crate) struct RefusalLimit {
    state: Mutex<State>,
    background: Mutex<Background>,
    writes: Arc<Semaphore>,
}

impl Default for RefusalLimit {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            background: Mutex::default(),
            writes: Arc::new(Semaphore::new(WRITE_TASKS)),
        }
    }
}

impl RefusalLimit {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts one refusal, and answers a [`Ticket`] when it is due an entry.
    #[expect(
        clippy::too_many_arguments,
        clippy::expect_used,
        clippy::unwrap_in_result,
        reason = "a refusal names its action, reason, Repo, Caller, address, instant and pending job, \
                  and a just-inserted window is present"
    )]
    fn admit(
        &self,
        action: &'static str,
        reason: &'static str,
        repo: Option<&str>,
        caller: Option<&Caller>,
        ip: Option<&str>,
        now: DateTime<FixedOffset>,
        pending: Option<&PendingDenial>,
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
        if let Some(repo) = repo
            && !state.keep_repo(action, reason, key.caller.as_ref(), repo, now)
        {
            key.repo = None;
        }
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
        }
        let State {
            windows,
            settled,
            carried,
            ..
        } = &mut *state;
        if let Some(window) = windows.get_mut(&key) {
            if window.entry.is_none() && !window.in_flight && window.lookups < MAX_LOOKUPS {
                window.lookups += 1;
                window.in_flight = true;
                window.running = pending.map(|pending| (pending.target, pending.id));
                return Some(Ticket {
                    key,
                    opened: window.opened,
                    now,
                    counted: false,
                });
            }
            window.suppressed += 1;
            if window.entry.is_none()
                && window.lookups + window.pending.len() < MAX_LOOKUPS
                && let Some(pending) = pending
                && window.running != Some((pending.target, pending.id))
                && !window
                    .pending
                    .iter()
                    .any(|queued| (queued.target, queued.id) == (pending.target, pending.id))
            {
                window.pending.push_back(pending.clone());
            }
            None
        } else {
            let window = Window {
                opened: now,
                entry: None,
                suppressed: 0,
                // The shared entry of a network is not one of its own entries.
                network: network.clone().filter(|network| *network != key.source),
                in_flight: true,
                running: pending.map(|pending| (pending.target, pending.id)),
                pending: VecDeque::new(),
                lookups: 1,
            };
            let evicted = windows.insert(key.clone(), window, |other| other.caller.is_none());
            if let Some((old_key, mut old_window)) = evicted {
                State::drop_window(settled, carried, old_key, &mut old_window);
            }
            let carried_count = carried.remove(&key).unwrap_or(0);
            windows
                .get_mut(&key)
                .expect("the window was just inserted")
                .suppressed = carried_count;
            Some(Ticket {
                key,
                opened: now,
                now,
                counted: false,
            })
        }
    }

    fn finish(&self, ticket: &Ticket, end: End) {
        let mut state = self.state();
        let Some(window) = state.windows.get_mut(&ticket.key) else {
            return;
        };
        if window.opened != ticket.opened {
            return;
        }
        match end {
            End::Written(entry) => {
                window.entry = Some(entry);
                window.in_flight = false;
                window.running = None;
                window.pending.clear();
                if ticket.counted {
                    window.suppressed = window.suppressed.saturating_sub(1);
                }
            }
            End::Failed | End::Abandoned => {
                if window.entry.is_none() {
                    window.in_flight = false;
                    window.running = None;
                    window.pending.clear();
                    if !ticket.counted {
                        window.suppressed += 1;
                    }
                }
            }
            End::Cancelled => {
                if window.entry.is_none() {
                    window.in_flight = false;
                    window.running = None;
                    window.pending.clear();
                }
            }
        }
    }

    /// Moves a window whose target did not exist to its next pending target.
    fn next_after_miss(&self, ticket: &Ticket) -> Option<PendingDenial> {
        let mut state = self.state();
        let window = state.windows.get_mut(&ticket.key)?;
        if window.opened != ticket.opened || window.entry.is_some() {
            return None;
        }
        if let Some(pending) = window.pending.pop_front() {
            window.lookups += 1;
            window.in_flight = true;
            window.running = Some((pending.target, pending.id));
            return Some(pending);
        }
        window.in_flight = false;
        window.running = None;
        None
    }

    /// Takes the counts that entries are still owed, `live` windows' too.
    fn take_counts(&self, live: bool) -> BTreeMap<i64, i64> {
        let mut state = self.state();
        let State {
            windows, settled, ..
        } = &mut *state;
        if live {
            for window in windows.values_mut() {
                State::settle(settled, window);
            }
        }
        std::mem::take(settled)
    }

    /// Puts back counts whose flush failed.
    fn restore_counts(&self, counts: BTreeMap<i64, i64>) {
        let mut state = self.state();
        for (entry, count) in counts {
            *state.settled.entry(entry).or_default() += count;
        }
    }

    /// Takes the background worker handle, if one was spawned.
    fn take_worker(&self) -> Option<JoinHandle<()>> {
        self.background
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .worker
            .take()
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

/// The Caller facts of a request that proved nothing.
fn nobody() -> AuditCaller {
    AuditCaller {
        kind: CallerKind::Anonymous,
        id: None,
        name: String::new(),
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
        .admit(action, reason, None, caller, ip, now, None)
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
    let refusals = state.shared_refusals();
    record_known_on(
        state.pool(),
        &refusals,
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
    refusals: &Arc<RefusalLimit>,
    now: DateTime<FixedOffset>,
    caller: &Caller,
    ip: Option<&str>,
    action: &'static str,
    repo: Option<&str>,
    target: Option<&str>,
) {
    if let Some(ticket) = refusals.admit(action, FORBIDDEN, repo, Some(caller), ip, now, None) {
        write_spawned(
            pool.clone(),
            Arc::clone(refusals),
            ticket,
            Some(AuditCaller::from(caller)),
            None,
            repo.map(str::to_owned),
            target.map(str::to_owned),
            ip.map(str::to_owned),
        )
        .await;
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
        .admit(action, reason, None, caller, ip, now, None)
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
    write_spawned(
        state.pool().clone(),
        state.shared_refusals(),
        ticket,
        caller.map(AuditCaller::from),
        client_name.map(str::to_owned),
        repo.map(str::to_owned),
        target.map(str::to_owned),
        ip.map(str::to_owned),
    )
    .await;
}

/// Writes `ticket` in a bounded spawned task so a hang-up cannot cancel it.
#[expect(
    clippy::too_many_arguments,
    reason = "an entry names its pool, limit, ticket, Caller, client, Repo, target and address"
)]
async fn write_spawned(
    pool: DatabaseConnection,
    refusals: Arc<RefusalLimit>,
    ticket: Ticket,
    caller: Option<AuditCaller>,
    client_name: Option<String>,
    repo: Option<String>,
    target: Option<String>,
    ip: Option<String>,
) {
    let Ok(permit) = Arc::clone(&refusals.writes).try_acquire_owned() else {
        refusals.finish(&ticket, End::Abandoned);
        return;
    };
    let task = tokio::spawn(async move {
        let _permit = permit;
        write_on(
            &pool,
            &refusals,
            ticket,
            caller,
            client_name,
            repo.as_deref(),
            target.as_deref(),
            ip.as_deref(),
        )
        .await;
    });
    let _ = task.await;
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
    caller: Option<AuditCaller>,
    client_name: Option<String>,
    repo: Option<&str>,
    target: Option<&str>,
    ip: Option<&str>,
) {
    flush_on(pool, refusals, false).await;
    let mut who = caller.unwrap_or_else(nobody);
    if let Some(name) = client_name {
        who.client_name = Some(name);
    }
    let entry = entry_of(&ticket, who, repo, target, ip);
    match audit::record_returning_id(pool, entry).await {
        Ok(id) => refusals.finish(&ticket, End::Written(id)),
        Err(error) => {
            warn(&error);
            refusals.finish(&ticket, End::Failed);
        }
    }
}

/// The entry `ticket` writes for `who`.
fn entry_of<'a>(
    ticket: &Ticket,
    who: AuditCaller,
    repo: Option<&'a str>,
    target: Option<&'a str>,
    ip: Option<&'a str>,
) -> AuditRecord<'a, AuditCaller> {
    AuditRecord {
        caller: who,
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
    }
}

/// Adds the counted refusals to their entries, `live` windows' too, in one
/// statement.
pub(crate) async fn flush(state: &AppState, live: bool) {
    flush_on(state.pool(), state.refusals(), live).await;
}

/// [`flush`] over the pool and limit a background task owns.
async fn flush_on(pool: &DatabaseConnection, refusals: &RefusalLimit, live: bool) {
    let taken = refusals.take_counts(live);
    if taken.is_empty() {
        return;
    }
    let counts: Vec<(i64, i64)> = taken
        .iter()
        .map(|(entry, count)| (*entry, *count))
        .collect();
    if let Err(error) = audit::add_suppressed_many(pool, &counts).await {
        warn(&error);
        refusals.restore_counts(taken);
    }
}

/// Drains queued denials and writes pending counts on shutdown.
pub(crate) async fn shutdown(
    pool: &DatabaseConnection,
    refusals: &RefusalLimit,
    timeout: std::time::Duration,
) {
    if let Some(mut handle) = refusals.take_worker()
        && tokio::time::timeout(timeout, &mut handle).await.is_err()
    {
        handle.abort();
        tracing::warn!(
            name: "server.refusals_drain_timed_out",
            millis = timeout.as_millis(),
            "the refusal queue did not drain before the shutdown timeout",
        );
    }
    if tokio::time::timeout(timeout, flush_on(pool, refusals, true))
        .await
        .is_err()
    {
        tracing::warn!(
            name: "server.refusals_flush_timed_out",
            millis = timeout.as_millis(),
            "the pending refusal counts did not flush before the shutdown timeout",
        );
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
    let pending = PendingDenial {
        caller: AuditCaller::from(caller),
        ip: ip.map(str::to_owned),
        target,
        id,
        at: now,
    };
    let Some(ticket) = refusals.admit(
        action,
        OUTSIDE_SCOPE,
        None,
        Some(caller),
        ip,
        now,
        Some(&pending),
    ) else {
        return;
    };
    let mut background = refusals
        .background
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if background.queue.len() >= BACKGROUND_QUEUE {
        drop(background);
        refusals.finish(&ticket, End::Abandoned);
        return;
    }
    background.queue.push_back(DenialJob {
        pool,
        ticket,
        caller: pending.caller,
        ip: pending.ip,
        target: pending.target,
        id: pending.id,
    });
    if !background.running {
        background.running = true;
        let worker = Arc::clone(refusals);
        background.worker = Some(tokio::spawn(async move { worker.run().await }));
    }
}

impl RefusalLimit {
    /// The ticket of the stand-in entry, when `missed` was the last lookup of
    /// its window and no row was found.
    ///
    /// Until then a later id can still be looked up and get its own entry.
    fn claim_stand_in(&self, missed: &Ticket) -> Option<Ticket> {
        let mut state = self.state();
        let window = state.windows.get_mut(&missed.key)?;
        if window.opened != missed.opened
            || window.entry.is_some()
            || window.in_flight
            || window.lookups < MAX_LOOKUPS
        {
            return None;
        }
        window.in_flight = true;
        Some(Ticket {
            key: missed.key.clone(),
            opened: missed.opened,
            now: missed.now,
            counted: false,
        })
    }

    /// Writes the stand-in entry of a window that spent its lookups on ids
    /// that do not exist.
    ///
    /// Later ids in that window are only counted, so the entry names the Caller
    /// and, on the next flush, their number. It carries no id, so it cannot say
    /// whether one exists. A failed write releases the window without counting.
    async fn stand_in(&self, job: &DenialJob) {
        let Some(ticket) = self.claim_stand_in(&job.ticket) else {
            return;
        };
        let entry = entry_of(&ticket, job.caller.clone(), None, None, job.ip.as_deref());
        match audit::record_returning_id(&job.pool, entry).await {
            Ok(id) => self.finish(&ticket, End::Written(id)),
            Err(error) => {
                warn(&error);
                self.finish(&ticket, End::Cancelled);
            }
        }
    }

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
                Ok(Some(repo)) => {
                    let target = job.target.audit_target(job.id);
                    write_on(
                        &job.pool,
                        &self,
                        job.ticket,
                        Some(job.caller),
                        None,
                        Some(&repo),
                        Some(&target),
                        job.ip.as_deref(),
                    )
                    .await;
                }
                Ok(None) => match self.next_after_miss(&job.ticket) {
                    Some(next) => {
                        let ticket = Ticket {
                            key: job.ticket.key,
                            opened: job.ticket.opened,
                            now: next.at,
                            counted: true,
                        };
                        let next_job = DenialJob {
                            pool: job.pool,
                            ticket,
                            caller: next.caller,
                            ip: next.ip,
                            target: next.target,
                            id: next.id,
                        };
                        let mut background = self
                            .background
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        background.queue.push_front(next_job);
                    }
                    None => self.stand_in(&job).await,
                },
                Err(error) => {
                    warn(&error);
                    self.finish(&job.ticket, End::Cancelled);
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
    use std::sync::Arc;

    use chrono::{DateTime, Duration, FixedOffset};
    use flakeradar_core::auth::{AccessLevel, Caller, Scope};
    use flakeradar_db::audit::Target;
    use sea_orm::DatabaseConnection;

    use super::{
        CAPACITY, DenialJob, End, MAX_LOOKUPS, OTHER_SOURCES, OUTSIDE_SCOPE, PendingDenial,
        REPO_SOURCES, RefusalLimit, Ticket, WRITE_TASKS, deny_miss, flush_on, nobody, shutdown,
        write_on, write_spawned,
    };

    #[test]
    fn the_subnets_of_one_48_share_an_entry_past_a_few() {
        let limit = RefusalLimit::default();
        let now = DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant");
        let admit = |ip: String| limit.admit("a", "r", None, None, Some(&ip), now, None);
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
                let _ = limit.admit("a", "r", None, None, Some(&ip), now, None);
            }
        }
        let now = start + Duration::minutes(127);
        let last_minute = (0..1016)
            .filter(|n| {
                let ip = format!("2001:db8:1:{n}::1");
                limit
                    .admit("a", "r", None, None, Some(&ip), now, None)
                    .is_some()
            })
            .count();
        assert!(
            last_minute <= 9,
            "wrote {last_minute} entries in one minute"
        );
    }

    #[test]
    fn a_stream_of_missing_ids_has_a_bounded_number_of_lookups_per_key() {
        let limit = RefusalLimit::default();
        let now = DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant");
        let pending = |id| PendingDenial {
            caller: nobody(),
            ip: Some("192.0.2.1".to_owned()),
            target: Target::Test,
            id,
            at: now,
        };
        let first = pending(0);
        let ticket = limit
            .admit("a", "r", None, None, Some("192.0.2.1"), now, Some(&first))
            .expect("the first lookup is admitted");
        for id in 1..1000 {
            let next = pending(id);
            assert!(
                limit
                    .admit("a", "r", None, None, Some("192.0.2.1"), now, Some(&next))
                    .is_none()
            );
        }
        let mut promoted = 0;
        while limit.next_after_miss(&ticket).is_some() {
            promoted += 1;
        }
        assert_eq!(
            promoted + 1,
            MAX_LOOKUPS,
            "one running and the queued targets"
        );
        assert!(limit.next_after_miss(&ticket).is_none());
        let more = pending(1000);
        assert!(
            limit
                .admit("a", "r", None, None, Some("192.0.2.1"), now, Some(&more))
                .is_none()
        );
        let state = limit.state();
        let window = state.windows.values().next().expect("the window");
        assert_eq!(window.lookups, MAX_LOOKUPS);
        assert_eq!(window.pending.len(), 0);
    }

    #[test]
    fn a_pending_miss_does_not_hide_the_ones_after_it() {
        let limit = RefusalLimit::default();
        let now = DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant");
        let pending = |id| PendingDenial {
            caller: nobody(),
            ip: Some("192.0.2.1".to_owned()),
            target: Target::Test,
            id,
            at: now,
        };
        let first = pending(999);
        let missing = limit
            .admit("a", "r", None, None, Some("192.0.2.1"), now, Some(&first))
            .expect("the first miss is looked up");
        let repeat = pending(999);
        assert!(
            limit
                .admit("a", "r", None, None, Some("192.0.2.1"), now, Some(&repeat))
                .is_none()
        );
        let real = pending(1);
        assert!(
            limit
                .admit("a", "r", None, None, Some("192.0.2.1"), now, Some(&real))
                .is_none()
        );
        let other = pending(2);
        assert!(
            limit
                .admit("a", "r", None, None, Some("192.0.2.1"), now, Some(&other))
                .is_none()
        );
        let repeat = pending(1);
        assert!(
            limit
                .admit("a", "r", None, None, Some("192.0.2.1"), now, Some(&repeat))
                .is_none()
        );
        let queued = limit.next_after_miss(&missing).expect("the real miss next");
        assert_eq!((queued.target, queued.id), (Target::Test, 1));
        let queued = limit.next_after_miss(&missing).expect("then the other");
        assert_eq!((queued.target, queued.id), (Target::Test, 2));
        assert!(limit.next_after_miss(&missing).is_none());
        let state = limit.state();
        let window = state.windows.values().next().expect("the window");
        assert_eq!(window.pending.len(), 0);
        assert_eq!(
            window.suppressed, 4,
            "the repeats and queued misses are counted until one writes"
        );
    }

    #[test]
    fn many_sources_cannot_grow_the_memory_or_the_entries() {
        let limit = RefusalLimit::default();
        let now = DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant");
        let admit = |n: usize, now| {
            let ip = format!("10.0.{}.{}", n / 256, n % 256);
            limit.admit("a", "r", None, None, Some(&ip), now, None)
        };
        let admitted = (0..CAPACITY * 4).filter_map(|n| admit(n, now)).count();
        assert_eq!(admitted, CAPACITY + 1, "one shared entry past the capacity");
        assert!(limit.state().windows.len() <= CAPACITY + 1);

        let ticket = admit(CAPACITY * 5, now + Duration::minutes(1)).expect("room again");
        assert_ne!(ticket.key.source, OTHER_SOURCES);
        assert_eq!(limit.state().windows.len(), 1);
    }

    #[test]
    fn a_window_stands_in_only_once_its_lookups_are_spent() {
        let limit = RefusalLimit::default();
        let now = DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant");
        let miss = |id| PendingDenial {
            caller: nobody(),
            ip: None,
            target: Target::Test,
            id,
            at: now,
        };
        let admit = |ip, id| limit.admit("a", "r", None, None, Some(ip), now, Some(&miss(id)));

        // Two quick missing ids leave lookups to spend, so a later existing id
        // must still be looked up rather than counted into an entry without a row.
        let first = admit("192.0.2.1", 1).expect("looked up");
        assert!(admit("192.0.2.1", 2).is_none(), "queued behind the first");
        let _ = limit.next_after_miss(&first).expect("the second is next");
        assert!(limit.next_after_miss(&first).is_none(), "nothing left");
        assert!(limit.claim_stand_in(&first).is_none());
        assert!(admit("192.0.2.1", 3).is_some(), "still looked up");

        // Paced one at a time, nothing is ever counted, yet the window runs out
        // of lookups and every later id goes unread.
        let mut stand_ins = 0;
        for n in 0..MAX_LOOKUPS {
            let id = 100 + i64::try_from(n).expect("a small number");
            let ticket = admit("192.0.2.2", id).expect("within the budget");
            assert!(limit.next_after_miss(&ticket).is_none());
            stand_ins += usize::from(limit.claim_stand_in(&ticket).is_some());
        }
        assert_eq!(stand_ins, 1, "the last miss names the Caller");
    }

    fn start() -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant")
    }

    fn reader(id: i64) -> Caller {
        Caller::api_token(id, "ci".to_owned(), AccessLevel::Read, Scope::All, id)
    }

    /// Evaluates the log fields too, as a configured server does.
    fn logging() -> tracing::subscriber::DefaultGuard {
        tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::TRACE)
                .with_test_writer()
                .finish(),
        )
    }

    #[test]
    fn full_tables_drop_the_oldest_record_instead_of_growing() {
        let limit = RefusalLimit::default();
        // Entry-less counts of expired windows, twice over the capacity.
        for round in 0..3 {
            let now = start() + Duration::minutes(2 * round);
            for n in 0..CAPACITY {
                // The last round repeats the second's keys.
                let ip = format!("10.{}.{}.{}", round.min(1), n / 256, n % 256);
                for _ in 0..2 {
                    let _ = limit.admit("a", "r", None, None, Some(&ip), now, None);
                }
            }
        }
        assert!(limit.state().carried.len() <= CAPACITY);

        // More Callers naming a Repo than are remembered, all of them known, so a
        // full window table has no anonymous window to drop either.
        let now = start() + Duration::minutes(30);
        for id in 0..i64::try_from(CAPACITY + 8).expect("a small number") {
            let ip = format!("10.9.{}.{}", id / 256, id % 256);
            let caller = reader(id);
            let _ = limit.admit(
                "a",
                "r",
                Some("acme/app"),
                Some(&caller),
                Some(&ip),
                now,
                None,
            );
        }
        let state = limit.state();
        assert!(state.repos.len() <= CAPACITY);
        assert!(state.windows.len() <= CAPACITY + 1);
    }

    #[test]
    fn a_named_repo_keeps_its_own_entry_and_each_refusal_its_own_network_count() {
        let limit = RefusalLimit::default();
        let caller = reader(1);
        let admit =
            |repo: &str| limit.admit("a", "r", Some(repo), Some(&caller), None, start(), None);
        for n in 0..REPO_SOURCES {
            assert!(admit(&format!("acme/{n}")).is_some());
        }
        assert!(admit("acme/0").is_none(), "already has its window");
        assert!(admit("acme/late").is_some(), "the shared window");
        assert!(admit("acme/later").is_none(), "which is shared");

        for (action, reason) in [("b", "r"), ("c", "r"), ("b", "s")] {
            let ip = Some("2001:db8:7:1::1");
            assert!(
                limit
                    .admit(action, reason, None, None, ip, start(), None)
                    .is_some()
            );
        }
    }

    #[test]
    fn a_ticket_of_an_ended_or_written_window_changes_nothing() {
        let limit = RefusalLimit::default();
        let admit = |ip, now| limit.admit("a", "r", None, None, Some(ip), now, None);
        let later = start() + Duration::seconds(61);
        let old = admit("192.0.2.1", start()).expect("due");
        let new = admit("192.0.2.1", later).expect("a new window");
        let stale = |ticket: &Ticket| {
            limit.finish(ticket, End::Written(1));
            limit.finish(ticket, End::Failed);
            limit.finish(ticket, End::Cancelled);
            assert!(limit.next_after_miss(ticket).is_none());
            assert!(limit.claim_stand_in(ticket).is_none());
        };
        stale(&old);
        assert!(
            limit.claim_stand_in(&new).is_none(),
            "its lookup is running"
        );

        limit.finish(&new, End::Written(2));
        limit.finish(&new, End::Failed);
        limit.finish(&new, End::Cancelled);
        assert!(limit.next_after_miss(&new).is_none());
        assert!(limit.claim_stand_in(&new).is_none());
        assert!(limit.take_counts(true).is_empty(), "nothing was counted");

        // A window that is gone.
        let _ = admit("192.0.2.2", later + Duration::minutes(5));
        stale(&new);

        // A counted ticket is not counted again when its write fails.
        let mut counted = admit("192.0.2.3", later).expect("due");
        counted.counted = true;
        limit.finish(&counted, End::Failed);
        assert_eq!(limit.state().windows[&counted.key].suppressed, 0);

        // A flush leaves a live window without an entry as it is.
        let _ = admit("192.0.2.3", later);
        let _ = admit("192.0.2.3", later);
        assert!(limit.take_counts(true).is_empty());
    }

    #[tokio::test]
    async fn a_database_that_fails_keeps_the_counts_and_frees_the_key() {
        let _log = logging();
        let down = DatabaseConnection::default();
        let limit = Arc::new(RefusalLimit::default());
        let admit = || limit.admit("a", "r", None, None, Some("192.0.2.1"), start(), None);

        // A failed entry write leaves the key due again.
        let ticket = admit().expect("due");
        write_on(&down, &limit, ticket, None, None, None, None, None).await;
        let ticket = admit().expect("due again");

        // A failed flush puts the counts back.
        limit.finish(&ticket, End::Written(7));
        assert!(admit().is_none());
        flush_on(&down, &limit, true).await;
        let kept = limit.take_counts(true);
        assert_eq!(kept.get(&7), Some(&2), "the failed write's and this one");

        // A failed lookup releases the window without an entry.
        let ip = Some("192.0.2.2");
        deny_miss(
            down.clone(),
            &limit,
            start(),
            &reader(1),
            ip,
            "a",
            Target::Test,
            1,
        );
        limit
            .take_worker()
            .expect("a worker started")
            .await
            .expect("the worker ends");
        let caller = reader(1);
        assert!(
            limit
                .admit("a", OUTSIDE_SCOPE, None, Some(&caller), ip, start(), None)
                .is_some()
        );

        // So does a failed stand-in.
        let miss = PendingDenial {
            caller: nobody(),
            ip: None,
            target: Target::Test,
            id: 1,
            at: start(),
        };
        let mut spent = None;
        for _ in 0..MAX_LOOKUPS {
            let ticket = limit
                .admit("b", "r", None, None, ip, start(), Some(&miss))
                .expect("within the budget");
            let _ = limit.next_after_miss(&ticket);
            spent = Some(ticket);
        }
        let ticket = spent.expect("the last lookup");
        let key = ticket.key.clone();
        limit
            .stand_in(&DenialJob {
                pool: down,
                ticket,
                caller: nobody(),
                ip: None,
                target: Target::Test,
                id: 1,
            })
            .await;
        let state = limit.state();
        assert!(state.windows[&key].entry.is_none());
        assert!(!state.windows[&key].in_flight);
    }

    #[tokio::test]
    async fn a_write_past_the_task_bound_is_only_counted() {
        let limit = Arc::new(RefusalLimit::default());
        let permits = u32::try_from(WRITE_TASKS).expect("a small number");
        let _all = Arc::clone(&limit.writes)
            .acquire_many_owned(permits)
            .await
            .expect("the permits");
        let ticket = limit
            .admit("a", "r", None, None, None, start(), None)
            .expect("due");
        let key = ticket.key.clone();
        let down = DatabaseConnection::default();
        write_spawned(
            down,
            Arc::clone(&limit),
            ticket,
            None,
            None,
            None,
            None,
            None,
        )
        .await;
        assert_eq!(limit.state().windows[&key].suppressed, 1);
    }

    #[tokio::test]
    async fn a_shutdown_gives_up_on_a_stuck_worker_and_a_slow_flush() {
        let _log = logging();
        let db = flakeradar_test_support::TestDb::new()
            .await
            .expect("a test database");
        let limit = RefusalLimit::default();
        let ticket = limit
            .admit("a", "r", None, None, None, start(), None)
            .expect("due");
        limit.finish(&ticket, End::Written(1));
        assert!(
            limit
                .admit("a", "r", None, None, None, start(), None)
                .is_none()
        );
        limit.background.lock().expect("the lock").worker =
            Some(tokio::spawn(std::future::pending()));
        shutdown(db.connection(), &limit, std::time::Duration::ZERO).await;
        assert!(limit.take_worker().is_none());
    }

    /// The paths of a database that answers, beside those of one that does not.
    #[tokio::test]
    async fn counts_reach_their_entry_and_a_shutdown_waits_for_the_worker() {
        let db = flakeradar_test_support::TestDb::new()
            .await
            .expect("a test database");
        let limit = Arc::new(RefusalLimit::default());
        let admit = || limit.admit("a", "r", None, None, Some("192.0.2.1"), start(), None);

        // The entry of a refusal that was already counted takes it off the count.
        let mut ticket = admit().expect("due");
        assert!(admit().is_none(), "counted");
        ticket.counted = true;
        limit.finish(&ticket, End::Written(1));
        assert_eq!(limit.state().windows[&ticket.key].suppressed, 0);

        assert!(admit().is_none(), "counted into the entry");
        flush_on(db.connection(), &limit, true).await;
        assert!(limit.take_counts(true).is_empty(), "the flush took it");

        limit.background.lock().expect("the lock").worker = Some(tokio::spawn(async {}));
        assert!(admit().is_none());
        shutdown(db.connection(), &limit, std::time::Duration::from_secs(30)).await;
        assert!(limit.take_worker().is_none());
        assert!(limit.take_counts(true).is_empty(), "nothing is left behind");
    }

    #[derive(Debug)]
    struct Dated(DateTime<FixedOffset>);

    impl super::Opened for Dated {
        fn opened(&self) -> DateTime<FixedOffset> {
            self.0
        }
    }

    #[test]
    fn a_full_bounded_map_evicts_its_first_key() {
        let mut map = super::BoundedMap::new(2, Some(super::WINDOW));
        let at = start();
        assert!(
            map.insert(1_u8, Dated(at), |_| false).is_none(),
            "room for the first"
        );
        assert!(
            map.insert(2_u8, Dated(at), |_| false).is_none(),
            "room for the second"
        );
        let (evicted, _) = map
            .insert(3_u8, Dated(at), |_| false)
            .expect("the first key leaves");
        assert_eq!(evicted, 1);
        assert_eq!(map.len(), 2);
        assert_eq!(
            map.iter().map(|(key, _)| *key).collect::<Vec<_>>(),
            vec![2, 3]
        );
    }

    #[test]
    fn a_bounded_map_expires_an_entry_at_its_lifetime_limit() {
        let mut map = super::BoundedMap::new(2, Some(super::WINDOW));
        let at = start();
        let _ = map.insert(1_u8, Dated(at), |_| false);
        assert!(
            map.expire(at + super::WINDOW - Duration::milliseconds(1))
                .is_empty(),
            "one millisecond before the limit is live"
        );
        let expired = map.expire(at + super::WINDOW);
        assert_eq!(expired.len(), 1, "the limit itself is expired");
        assert_eq!(expired[0].0, 1);
        assert_eq!(map.len(), 0);

        let mut permanent = super::BoundedMap::new(1, None);
        let _ = permanent.insert(1_u8, Dated(at), |_| false);
        assert!(
            permanent.expire(at + Duration::days(1)).is_empty(),
            "a map without a lifetime expires nothing"
        );
        assert_eq!(permanent.len(), 1);
    }

    #[test]
    fn a_bounded_map_evicts_its_preferred_key_then_in_key_order() {
        let mut map = super::BoundedMap::new(3, Some(super::WINDOW));
        let at = start();
        for key in [2_u8, 1, 3] {
            assert!(map.insert(key, Dated(at), |_| false).is_none());
        }
        let (evicted, _) = map
            .insert(4_u8, Dated(at), |key| *key == 3)
            .expect("the preferred key leaves");
        assert_eq!(evicted, 3);
        assert_eq!(
            map.iter().map(|(key, _)| *key).collect::<Vec<_>>(),
            vec![1, 2, 4]
        );
        let (evicted, _) = map
            .insert(5_u8, Dated(at), |_| false)
            .expect("the first key leaves");
        assert_eq!(evicted, 1, "BTreeMap key order");
        assert_eq!(
            map.iter().map(|(key, _)| *key).collect::<Vec<_>>(),
            vec![2, 4, 5]
        );
    }
}
