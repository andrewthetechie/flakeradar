//! Filing an issue for every Test and Job that now meets the gate.
//!
//! The candidates are `flakeradar_db::filing`'s and the bodies are `bodies`', and
//! this file decides the batch's order and what a filing answer costs. A filing `POST` is never interrupted, because its issue would be
//! stranded; the batch stops before the next one once the leader's stop signal
//! fires. Never raises: an outage costs filings, not Report processing.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;

use chrono::Utc;
use flakeradar_core::model::EntityKind;
use flakeradar_db::filing::{self, FilingGate};
use flakeradar_db::issue_links;
use flakeradar_db::tracker_write_keys::{self, IdempotencyKey};
use flakeradar_db::trackers::{self, RepoSourceForge};
use flakeradar_db::{DbError, clock::SharedClock, reads::get_job};
use futures_util::StreamExt as _;
use sea_orm::{ConnectionTrait, TransactionTrait};
use tokio_util::sync::CancellationToken;

use crate::settings::Settings;
use crate::trackers::bodies::{
    BODY_EXECUTIONS, TestIssueContext, job_issue_body, job_title, test_issue_body, test_title,
};
use crate::trackers::policy::{
    Action, BatchReport, BatchStop, Operation, Verdict, action, batch_stop,
};
use crate::trackers::registry::LoadedTracker;
use crate::trackers::sync::close_issues_for_client;
use crate::trackers::{CreateIssue, IssueRef, Tracker, TrackerError, clear_refused_key};
use sea_orm::DatabaseConnection;

/// The comment a reopen posts on the issue it reopens.
pub const REOPEN_COMMENT: &str =
    "FlakeRadar reopened this issue: the flaky test or CI job it tracks is flaky again.";

/// The issue-filing gate the configuration states.
#[must_use]
pub fn filing_gate(settings: &Settings) -> FilingGate {
    let github = settings.filing();
    let fixed_streak = (github.fixed_streak > 0).then_some(github.fixed_streak);
    FilingGate::new(
        github.issue_min_score,
        github.issue_min_proven_flakes,
        github.issue_min_failures,
        fixed_streak,
    )
}

/// One filing candidate, whichever entity it describes.
///
/// `TestCandidate` and `JobCandidate` share only the `repo` field, so this is what
/// the shared pipeline iterates and the two `match` sites of [`requests`] hold the
/// rest.
enum Candidate {
    Test(filing::TestCandidate),
    Job(filing::JobCandidate),
}

impl Candidate {
    /// The id of the Test or Job the candidate read returned.
    fn id(&self) -> i32 {
        match self {
            Self::Test(candidate) => candidate.test.id,
            Self::Job(candidate) => candidate.job.id,
        }
    }

    /// The Repo's `owner/name` or `group/subgroup/name` the candidate belongs to.
    fn repo(&self) -> &str {
        match self {
            Self::Test(candidate) => &candidate.repo,
            Self::Job(candidate) => &candidate.repo,
        }
    }

    /// The effective Destination the issue goes to.
    fn destination(&self) -> &str {
        match self {
            Self::Test(candidate) => &candidate.destination,
            Self::Job(candidate) => &candidate.destination,
        }
    }

    /// The Tracker the Repo currently resolves to.
    fn tracker_id(&self) -> i32 {
        match self {
            Self::Test(candidate) => candidate.tracker_id,
            Self::Job(candidate) => candidate.tracker_id,
        }
    }
}

/// The requests one filing batch files, whichever entity it describes.
///
/// The steps are stated once: the candidate read, an empty answer when that read
/// fails, the reopens through [`reopen_map`], then per candidate a history read, a
/// title, a body and the push. Two `match` sites keep what differs per entity: the
/// candidate read, and the history a body quotes. A history read that fails costs
/// the body its table, not the filing: the gate already decided this row is worth
/// an issue.
/// Reads the candidates of `kind`, logging and answering `None` on a failed read.
async fn read_candidates(
    db: &impl ConnectionTrait,
    kind: EntityKind,
    ids: &[i32],
    gate: &FilingGate,
    window: usize,
    now: chrono::DateTime<chrono::FixedOffset>,
) -> Option<Vec<Candidate>> {
    match kind {
        EntityKind::Test => match filing::test_candidates(db, ids, gate, window, now).await {
            Ok(candidates) => Some(candidates.into_iter().map(Candidate::Test).collect()),
            Err(error) => {
                tracing::warn!(
                    name: "tracker.filing.test_candidates_unreadable",
                    error = %error,
                    "Tracker issue filing could not read its Test candidates",
                );
                None
            }
        },
        EntityKind::Job => match filing::job_candidates(db, ids, gate, window, now).await {
            Ok(candidates) => Some(candidates.into_iter().map(Candidate::Job).collect()),
            Err(error) => {
                tracing::warn!(
                    name: "tracker.filing.job_candidates_unreadable",
                    error = %error,
                    "Tracker issue filing could not read its Job candidates",
                );
                None
            }
        },
    }
}

async fn requests(
    db: &(impl ConnectionTrait + TransactionTrait),
    kind: EntityKind,
    ids: &[i32],
    settings: &Settings,
    clock: &SharedClock,
    limits: &BTreeMap<i32, (usize, usize)>,
) -> Vec<FileRequest> {
    let gate = filing_gate(settings);
    let window = settings.score_window;
    let now = clock.now();
    let Some(candidates) = read_candidates(db, kind, ids, &gate, window, now).await else {
        return Vec::new();
    };
    let targets: BTreeMap<i32, issue_links::ReopenTarget> = candidates
        .iter()
        .map(|candidate| {
            (
                candidate.id(),
                issue_links::ReopenTarget {
                    tracker_id: candidate.tracker_id(),
                    destination: candidate.destination().to_owned(),
                },
            )
        })
        .collect();
    let reopen = reopen_map(db, kind, &targets, settings, clock).await;
    let repos: Vec<String> = candidates
        .iter()
        .map(|candidate| candidate.repo().to_owned())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let source_forges = match trackers::source_forges_for_repos(db, &repos).await {
        Ok(forges) => forges,
        Err(error) => {
            tracing::warn!(
                name: "tracker.filing.source_forges_unreadable",
                error = %error,
                "Tracker issue filing could not read Repo source Forges",
            );
            BTreeMap::new()
        }
    };
    let mut batch = Vec::new();
    for candidate in candidates {
        let (title_max_chars, body_max_chars) = limits
            .get(&candidate.tracker_id())
            .copied()
            .unwrap_or((usize::MAX, usize::MAX));
        let source_forge = source_forges.get(candidate.repo());
        let (title, body) = candidate_issue(
            db,
            &candidate,
            settings,
            clock,
            title_max_chars,
            body_max_chars,
            source_forge,
        )
        .await;
        batch.push(FileRequest {
            reopen: reopen.get(&candidate.id()).cloned(),
            tracker_id: candidate.tracker_id(),
            destination: candidate.destination().to_owned(),
            ..FileRequest::new(
                kind,
                candidate.id(),
                candidate.repo().to_owned(),
                title,
                body,
            )
        });
    }
    batch
}

/// Renders one Test's or Job's issue title and body.
async fn candidate_issue(
    db: &(impl ConnectionTrait + TransactionTrait),
    candidate: &Candidate,
    settings: &Settings,
    clock: &SharedClock,
    title_max_chars: usize,
    body_max_chars: usize,
    source_forge: Option<&RepoSourceForge>,
) -> (String, String) {
    match candidate {
        Candidate::Test(c) => {
            let read = filing::recent_executions(db, c.test.id, BODY_EXECUTIONS).await;
            let recent = match read {
                Ok(recent) => recent,
                Err(error) => {
                    tracing::warn!(
                        name: "tracker.filing.test_executions_unreadable",
                        error = %error,
                        "Tracker issue filing could not read a Test's Executions",
                    );
                    Vec::new()
                }
            };
            (
                crate::trackers::text::fit_title(
                    &test_title(&c.test.classname, &c.test.name),
                    title_max_chars,
                ),
                test_issue_body(
                    &c.test,
                    &recent,
                    TestIssueContext {
                        repo: &c.repo,
                        project: &c.project,
                        root: &c.root,
                        source_forge,
                    },
                    settings,
                    body_max_chars,
                ),
            )
        }
        Candidate::Job(c) => {
            let read = get_job(
                db,
                &flakeradar_db::reads::Scope::for_access(flakeradar_core::auth::Scope::all()),
                i64::from(c.job.id),
                &settings.reads(std::sync::Arc::clone(clock)),
                BODY_EXECUTIONS,
            )
            .await;
            let history = match read {
                Ok(history) => history,
                Err(error) => {
                    tracing::warn!(
                        name: "tracker.filing.job_executions_unreadable",
                        error = %error,
                        repo = %c.repo,
                        entity_id = c.job.id,
                        "Tracker issue filing could not read a Job's Executions"
                    );
                    None
                }
            };
            (
                crate::trackers::text::fit_title(
                    &job_title(&c.pipeline, &c.job.name),
                    title_max_chars,
                ),
                job_issue_body(
                    &c.job,
                    &c.pipeline,
                    &c.repo,
                    history.as_ref(),
                    settings,
                    body_max_chars,
                ),
            )
        }
    }
}

/// The issue numbers a reopen may revive, keyed by the entity id that remembers them.
///
/// A row whose completed close the issue-state sync stored within
/// `reopen_days` before `clock` now reopens that issue instead of filing
/// a fresh one; a close older than the window, or the setting at 0, files fresh.
/// The window itself is [`issue_links::reopenable`]'s answer; this reads the
/// clock once and costs one `warn` when the read fails, so a failed read loses
/// the reopen but not the filing.
async fn reopen_map(
    db: &(impl ConnectionTrait + TransactionTrait),
    kind: EntityKind,
    targets: &BTreeMap<i32, issue_links::ReopenTarget>,
    settings: &Settings,
    clock: &SharedClock,
) -> BTreeMap<i32, issue_links::RememberedClose> {
    let now = clock.now().with_timezone(&Utc);
    match issue_links::reopenable(db, kind, targets, settings.filing().reopen_days, now).await {
        Ok(reopen) => reopen,
        Err(error) => {
            tracing::warn!(
                name: "tracker.filing.last_closed_unreadable",
                error = %error,
                entity = kind.as_str(),
                "Tracker issue filing could not read the closes a re-arm remembered",
            );
            BTreeMap::new()
        }
    }
}

/// One rendered issue to file.
#[derive(Debug, Clone)]
struct FileRequest {
    target: EntityKind,
    entity_id: i32,
    repo: String,
    title: String,
    body: String,
    /// The Tracker the Repo currently resolves to.
    tracker_id: i32,
    /// The effective Destination the issue goes to.
    destination: String,
    /// The issue a recent completed close cleared, when this filing reopens it.
    reopen: Option<issue_links::RememberedClose>,
}

impl FileRequest {
    /// One rendered issue, from the entity it was rendered for.
    #[must_use]
    fn new(target: EntityKind, entity_id: i32, repo: String, title: String, body: String) -> Self {
        Self {
            target,
            entity_id,
            destination: repo.clone(),
            repo,
            title,
            body,
            tracker_id: 0,
            reopen: None,
        }
    }
}

/// Files issues for the `kind` rows across the ready Trackers, grouped by Tracker.
///
/// The candidate query runs once; each ready Tracker gets its own batch with its
/// own limits and stop rules. Never raises.
pub async fn file_for_clients(
    db: &DatabaseConnection,
    kind: EntityKind,
    ids: &[i32],
    settings: &Settings,
    trackers: &[LoadedTracker],
    clock: &SharedClock,
    stop: &CancellationToken,
) -> BatchReport {
    if ids.is_empty() {
        return BatchReport::default();
    }
    let limits: BTreeMap<i32, (usize, usize)> = trackers
        .iter()
        .filter_map(|loaded| {
            loaded.ready().map(|client| {
                let limits = client.limits();
                (
                    loaded.tracker.id,
                    (limits.title_max_chars, limits.body_max_chars),
                )
            })
        })
        .collect();
    let requests = requests(db, kind, ids, settings, clock, &limits).await;
    let mut by_tracker: BTreeMap<i32, Vec<FileRequest>> = BTreeMap::new();
    for request in requests {
        by_tracker
            .entry(request.tracker_id)
            .or_default()
            .push(request);
    }
    let runs: Vec<(LoadedTracker, Vec<FileRequest>)> = trackers
        .iter()
        .filter(|loaded| loaded.ready().is_some())
        .filter_map(|loaded| {
            by_tracker
                .remove(&loaded.tracker.id)
                .map(|requests| (loaded.clone(), requests))
        })
        .collect();
    let results =
        futures_util::stream::iter(runs.into_iter().map(|(loaded, requests)| async move {
            let (tracker_id, report, health) = match loaded.ready() {
                Some(client) => {
                    let mut health = Health::default();
                    let report = file_batch(
                        db,
                        requests,
                        client,
                        &loaded.tracker.issue_label,
                        clock,
                        stop,
                        &mut health,
                    )
                    .await;
                    (loaded.tracker.id, report, health)
                }
                None => (loaded.tracker.id, BatchReport::default(), Health::default()),
            };
            (tracker_id, report, health)
        }))
        .buffer_unordered(8)
        .collect::<Vec<_>>()
        .await;
    let mut combined = BatchReport::default();
    for (tracker_id, report, health) in results {
        combined.linked.extend(report.linked);
        combined.skipped.extend(report.skipped);
        if combined.stopped.is_none() {
            combined.stopped = report.stopped;
        }
        mark_health(db, tracker_id, health, clock).await;
    }
    combined.log(Operation::File, None);
    combined
}

/// Runs one Tracker's filing batch for `requests`.
async fn file_batch(
    db: &DatabaseConnection,
    batch: Vec<FileRequest>,
    client: &dyn Tracker,
    issue_label: &str,
    clock: &SharedClock,
    stop: &CancellationToken,
    health: &mut Health,
) -> BatchReport {
    let mut report = BatchReport::default();
    for (index, request) in batch.iter().enumerate() {
        if stop.is_cancelled() {
            tracing::info!(
                name: "tracker.filing.stopped",
                entity = request.target.as_str(),
                "stopping the issue-filing batch: leadership ended"
            );
            let remaining = batch.get(index..).unwrap_or_default();
            mark_pending_creates(db, remaining, &report.skipped, clock).await;
            report.stopped = Some(BatchStop::Stopped);
            break;
        }
        if report.skipped.contains(&request.repo) {
            continue;
        }
        match file_one(db, request, client, issue_label, clock, health).await {
            Filed::Linked(entity_id) => {
                report.linked.insert(entity_id);
            }
            Filed::Next => {}
            Filed::SkipRepo => {
                report.skipped.insert(request.repo.clone());
            }
            Filed::Stop(stop_reason) => {
                report.stopped = Some(stop_reason);
                break;
            }
        }
    }
    report
}

/// Leaves a pending create row for every candidate a stopped batch did not reach.
///
/// The row is the durable hand-back: a new leader reads it and files the row,
/// even when the stopped process ends before another leadership term starts.
async fn mark_pending_creates(
    db: &DatabaseConnection,
    remaining: &[FileRequest],
    skipped_repos: &std::collections::BTreeSet<String>,
    clock: &SharedClock,
) {
    let now = clock.now().with_timezone(&Utc);
    for request in remaining {
        if skipped_repos.contains(&request.repo) {
            continue;
        }
        if let Err(error) = tracker_write_keys::key_for(
            db,
            issue_target(request),
            tracker_write_keys::Operation::Create,
            request.tracker_id,
            &request.destination,
            "",
            now,
        )
        .await
        {
            tracing::warn!(
                name: "tracker.filing.key_failed",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                repo = %request.repo,
                error = %error,
                "Tracker issue filing could not store its pending write before stopping"
            );
            break;
        }
    }
}

/// Records a batch's success or error on its Tracker, once per pass.
pub(crate) async fn mark_health(
    db: &DatabaseConnection,
    tracker_id: i32,
    health: Health,
    clock: &SharedClock,
) {
    let now = clock.now().with_timezone(&Utc);
    if let Some(error) = health.error {
        let _ = trackers::mark_tracker_error(db, tracker_id, now, &error).await;
    }
    if health.accepted {
        let _ = trackers::mark_tracker_success(db, tracker_id, now).await;
    }
}

/// What one Tracker's calls said about its health.
#[derive(Debug, Default)]
pub(crate) struct Health {
    /// At least one call was accepted.
    pub accepted: bool,
    /// The last failure detail, scrubbed by the adapter.
    pub error: Option<String>,
}

impl Health {
    /// Records one success.
    pub(crate) fn ok(&mut self) {
        self.accepted = true;
    }

    /// Records one failure.
    pub(crate) fn fail(&mut self, error: &TrackerError) {
        self.error = Some(error.detail.clone());
    }
}

/// Files one batch of rendered issues for one Tracker client.
async fn file_one(
    db: &DatabaseConnection,
    request: &FileRequest,
    client: &dyn Tracker,
    issue_label: &str,
    clock: &SharedClock,
    health: &mut Health,
) -> Filed {
    // Re-read the link state right before this candidate's call: a link a
    // person added after the batch read stops the create. Only a link added
    // during the call itself remains an open window.
    match issue_links::has_live_link(db, issue_target(request)).await {
        Ok(true) => {
            tracing::warn!(
                name: "tracker.filing.already_linked",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                destination = %request.destination,
                "a live Issue link appeared before the create; skipped it"
            );
            return Filed::Next;
        }
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(
                name: "tracker.filing.link_check_unreadable",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                repo = %request.repo,
                error = %error,
                "Tracker issue filing could not check for a live Issue link; skipped the row"
            );
            return Filed::Next;
        }
    }
    if let Some(close) = &request.reopen {
        match reopen_one(db, request, close, client, clock, health).await {
            Reopened::Decided(filed) => return filed,
            Reopened::Rearm => {}
        }
    }
    let key = match create_write_key(db, request, client, clock, health).await {
        Ok(key) => key,
        Err(filed) => return filed,
    };
    let call = create_call(client, request, issue_label, key.as_ref()).await;
    match call {
        Ok(created) => {
            health.ok();
            record_filed(db, request, &created, client, key.as_ref(), clock, health).await
        }
        Err(error) => {
            health.fail(&error);
            if let Some(key) = &key {
                clear_refused_key(
                    db,
                    issue_target(request),
                    tracker_write_keys::Operation::Create,
                    key,
                    &error,
                )
                .await;
            } else if !error.keeps_idempotency_key()
                && let Err(clear_error) = tracker_write_keys::clear_for_target(
                    db,
                    issue_target(request),
                    tracker_write_keys::Operation::Create,
                )
                .await
            {
                tracing::warn!(
                    name: "tracker.write_key.clear_failed",
                    error = %clear_error,
                    "Tracker write key could not be cleared after a permanent refusal"
                );
            }
            create_failure(request, &error)
        }
    }
}

/// The pending key for one plugin create, or a refusal that costs the row.
async fn create_write_key(
    db: &DatabaseConnection,
    request: &FileRequest,
    client: &dyn Tracker,
    clock: &SharedClock,
    health: &mut Health,
) -> Result<Option<IdempotencyKey>, Filed> {
    match write_key(
        db,
        request,
        client,
        tracker_write_keys::Operation::Create,
        "",
        clock,
    )
    .await
    {
        Ok(key) => Ok(key),
        Err(error) => {
            let detail = crate::trackers::http::scrub(
                &format!("Tracker issue filing could not store its write key: {error}"),
                "",
            );
            tracing::warn!(
                name: "tracker.filing.key_failed",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                repo = %request.repo,
                error = %error,
                "Tracker issue filing could not store its write key"
            );
            health.fail(&TrackerError {
                verdict: Verdict::Other,
                retry_after: None,
                detail,
                remaining: None,
                status: None,
                unstamped: false,
            });
            Err(Filed::Next)
        }
    }
}

/// Sends one create with the pending key when the Tracker needs one.
async fn create_call(
    client: &dyn Tracker,
    request: &FileRequest,
    issue_label: &str,
    key: Option<&IdempotencyKey>,
) -> Result<crate::trackers::CreatedIssue, TrackerError> {
    let req = CreateIssue {
        destination: &request.destination,
        title: &request.title,
        body: &request.body,
        label: issue_label,
    };
    match key {
        Some(key) => client.create_issue_with_key(req, key).await,
        None => client.create_issue(req).await,
    }
}

/// Logs one refused create and answers the batch's next step.
fn create_failure(request: &FileRequest, error: &TrackerError) -> Filed {
    if error.verdict == Verdict::Unreachable {
        tracing::warn!(
            name: "tracker.filing.unreachable",
            error = %error.detail,
            entity = request.target.as_str(),
            "Tracker unreachable, skipping issue filing"
        );
        return Filed::Stop(BatchStop::Unreachable);
    }
    if error.status == Some(201) && error.verdict == Verdict::Other {
        tracing::warn!(
            name: "tracker.filing.create_without_number",
            repo = %request.repo,
            body = %error.detail,
            "Tracker issue creation returned 201 with no issue number"
        );
        return Filed::Next;
    }
    match action(Operation::File, error.verdict) {
        Action::Use => {
            tracing::warn!(
                name: "tracker.filing.create_failed",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                repo = %request.repo,
                body = %error.detail,
                "Tracker issue creation failed"
            );
            Filed::Next
        }
        Action::Stop => {
            tracing::warn!(
                name: "tracker.filing.rate_limited",
                remaining = %error.remaining.as_deref().unwrap_or("unknown"),
                "Tracker rate limit; stopping the filing batch"
            );
            Filed::Stop(batch_stop(error.verdict))
        }
        Action::SkipRepo => {
            tracing::warn!(
                name: "tracker.filing.repo_skipped",
                repo = %request.repo,
                body = %error.detail,
                "Tracker issue creation skipped for this Repo"
            );
            Filed::SkipRepo
        }
        Action::SkipRow | Action::Rearm => {
            tracing::warn!(
                name: "tracker.filing.create_failed",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                repo = %request.repo,
                status = error.status.unwrap_or(0),
                body = %error.detail,
                "Tracker issue creation failed"
            );
            Filed::Next
        }
    }
}

/// What one reopen attempt came to.
enum Reopened {
    /// The batch's direction for this row is decided.
    Decided(Filed),
    /// The issue is gone, so the create path files a fresh one.
    Rearm,
}

/// Reopens one issue whose completed close the sync remembered, and stores its link.
async fn reopen_one(
    db: &DatabaseConnection,
    request: &FileRequest,
    close: &issue_links::RememberedClose,
    client: &dyn Tracker,
    clock: &SharedClock,
    health: &mut Health,
) -> Reopened {
    let issue = IssueRef {
        tracker_id: request.tracker_id,
        destination: request.destination.clone(),
        issue_id: close.issue_id.clone(),
        key: close.key.clone(),
        url: close.url.clone(),
    };
    match client.reopen(&issue).await {
        Ok(()) => {
            health.ok();
            let key = reopen_comment_key(db, request, close, client, clock, health).await;
            comment_on_reopen(db, request, &issue, client, key.as_ref(), health).await;
            store_reopened_link(db, request, close, key.as_ref(), clock).await
        }
        Err(error) => {
            health.fail(&error);
            if error.verdict == Verdict::Unreachable {
                tracing::warn!(
                    name: "tracker.filing.reopen_unreachable",
                    error = %error.detail,
                    entity = request.target.as_str(),
                    "Tracker unreachable, skipping issue filing"
                );
                return Reopened::Decided(Filed::Stop(BatchStop::Unreachable));
            }
            match action(Operation::Reopen, error.verdict) {
                Action::Use => Reopened::Decided(Filed::Next),
                Action::Stop => {
                    tracing::warn!(
                        name: "tracker.filing.rate_limited",
                        remaining = %error.remaining.as_deref().unwrap_or("unknown"),
                        "Tracker rate limit; stopping the filing batch"
                    );
                    Reopened::Decided(Filed::Stop(batch_stop(error.verdict)))
                }
                Action::SkipRepo => {
                    tracing::warn!(
                        name: "tracker.filing.repo_skipped",
                        repo = %request.repo,
                        body = %error.detail,
                        "Tracker issue reopen skipped for this Repo"
                    );
                    Reopened::Decided(Filed::SkipRepo)
                }
                Action::SkipRow => {
                    tracing::warn!(
                        name: "tracker.filing.reopen_failed",
                        entity = request.target.as_str(),
                        entity_id = request.entity_id,
                        repo = %request.repo,
                        status = error.status.unwrap_or(0),
                        body = %error.detail,
                        "Tracker issue reopen failed"
                    );
                    Reopened::Decided(Filed::Next)
                }
                Action::Rearm => {
                    tracing::info!(
                        name: "tracker.filing.reopen_gone",
                        entity = request.target.as_str(),
                        entity_id = request.entity_id,
                        repo = %request.repo,
                        number = %close.issue_id,
                        "the issue to reopen is gone; filing a fresh issue"
                    );
                    Reopened::Rearm
                }
            }
        }
    }
}

/// Stores the reopened issue's link, logging what became of the row.
async fn store_reopened_link(
    db: &DatabaseConnection,
    request: &FileRequest,
    close: &issue_links::RememberedClose,
    key: Option<&IdempotencyKey>,
    clock: &SharedClock,
) -> Reopened {
    let link = NewLink {
        tracker_id: request.tracker_id,
        destination: request.destination.clone(),
        issue_id: close.issue_id.clone(),
        key: close.key.clone(),
        url: close.url.clone(),
    };
    let pending = key.map(|key| (key, tracker_write_keys::Operation::ReopenComment));
    match commit_filed_link(db, request, &link, pending, clock).await {
        FiledLink::Stored => {
            tracing::info!(
                name: "tracker.filing.reopened",
                repo = %request.repo,
                number = %close.issue_id,
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                "reopened a Tracker issue"
            );
            Reopened::Decided(Filed::Linked(request.entity_id))
        }
        FiledLink::AlreadyLinked => {
            tracing::warn!(
                name: "tracker.filing.reopen_already_linked",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                destination = %request.destination,
                number = %close.issue_id,
                "a live Issue link appeared while reopening; left the issue open"
            );
            Reopened::Decided(Filed::Next)
        }
        FiledLink::TrackerGone => {
            tracing::warn!(
                name: "tracker.filing.reopen_tracker_gone",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                destination = %request.destination,
                number = %close.issue_id,
                "the Tracker was deleted while reopening; left the issue open"
            );
            Reopened::Decided(Filed::Next)
        }
        FiledLink::RowGone => {
            tracing::warn!(
                name: "tracker.filing.reopen_row_gone",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                repo = %request.repo,
                number = %close.issue_id,
                "row deleted (admin delete) while reopening; left the issue open"
            );
            Reopened::Decided(Filed::Next)
        }
        FiledLink::StoreFailed(error) => {
            tracing::error!(
                name: "tracker.filing.store_failed",
                error = %error,
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                repo = %request.repo,
                number = %close.issue_id,
                "Tracker filing could not store its link; the reopened issue stays \
                 open and the batch stops"
            );
            Reopened::Decided(Filed::Stop(BatchStop::StoreFailed))
        }
    }
}

/// The pending key for one plugin reopen comment, when one is needed.
async fn reopen_comment_key(
    db: &DatabaseConnection,
    request: &FileRequest,
    close: &issue_links::RememberedClose,
    client: &dyn Tracker,
    clock: &SharedClock,
    health: &mut Health,
) -> Option<IdempotencyKey> {
    match write_key(
        db,
        request,
        client,
        tracker_write_keys::Operation::ReopenComment,
        &close.issue_id,
        clock,
    )
    .await
    {
        Ok(key) => key,
        Err(error) => {
            let detail = crate::trackers::http::scrub(
                &format!("Tracker reopen comment could not store its write key: {error}"),
                "",
            );
            tracing::warn!(
                name: "tracker.filing.key_failed",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                repo = %request.repo,
                error = %error,
                "Tracker reopen comment could not store its write key"
            );
            health.fail(&TrackerError {
                verdict: Verdict::Other,
                retry_after: None,
                detail,
                remaining: None,
                status: None,
                unstamped: false,
            });
            None
        }
    }
}

/// Posts the reopen comment, best effort: a failure is logged, nothing undone.
async fn comment_on_reopen(
    db: &DatabaseConnection,
    request: &FileRequest,
    issue: &IssueRef,
    client: &dyn Tracker,
    key: Option<&IdempotencyKey>,
    health: &mut Health,
) {
    let call = match (client.requires_idempotency_key(), key) {
        (true, None) => return,
        (true, Some(key)) => client.comment_with_key(issue, REOPEN_COMMENT, key).await,
        (false, _) => client.comment(issue, REOPEN_COMMENT).await,
    };
    match call {
        Ok(()) => health.ok(),
        Err(error) => {
            health.fail(&error);
            if let Some(key) = key {
                clear_refused_key(
                    db,
                    issue_target(request),
                    tracker_write_keys::Operation::ReopenComment,
                    key,
                    &error,
                )
                .await;
            }
            tracing::warn!(
                name: "tracker.filing.reopen_comment_failed",
                repo = %request.repo,
                issue_id = %issue.issue_id,
                body = %error.detail,
                "the reopen comment failed; the reopen and its link stand"
            );
        }
    }
}

/// What storing one filed issue's number found.
#[derive(Debug)]
enum FiledLink {
    /// The issue is stored on the row.
    Stored,
    /// A live link appeared before the store, so this new issue is left open.
    AlreadyLinked,
    /// The row was deleted between the filing `POST` and this store.
    RowGone,
    /// The Tracker row was deleted between the filing `POST` and this store.
    TrackerGone,
    /// The store failed, so the row may still be there and the issue is live.
    StoreFailed(DbError),
}

/// What one row of the filing batch came to.
enum Filed {
    /// The link to the issue just created is stored on this entity.
    Linked(i32),
    /// Nothing was filed for this row, and the batch carries on.
    Next,
    /// The Tracker will not take this Repo's calls for the rest of the batch.
    SkipRepo,
    /// The batch is over, because of this.
    Stop(BatchStop),
}

/// One filed issue's facts to store.
struct NewLink {
    tracker_id: i32,
    destination: String,
    issue_id: String,
    key: String,
    url: String,
}

/// The link target a rendered request writes for.
fn issue_target(request: &FileRequest) -> issue_links::IssueTarget {
    issue_links::IssueTarget {
        entity: request.target,
        entity_id: request.entity_id,
    }
}

/// The pending write key for one plugin request, committed before its call.
async fn write_key(
    db: &DatabaseConnection,
    request: &FileRequest,
    client: &dyn Tracker,
    operation: tracker_write_keys::Operation,
    issue_id: &str,
    clock: &SharedClock,
) -> Result<Option<IdempotencyKey>, DbError> {
    if !client.requires_idempotency_key() {
        return Ok(None);
    }
    tracker_write_keys::key_for(
        db,
        issue_target(request),
        operation,
        request.tracker_id,
        &request.destination,
        issue_id,
        clock.now().with_timezone(&Utc),
    )
    .await
    .map(Some)
}

/// Records one filed issue's outcome, answering where the batch goes next.
async fn record_filed(
    db: &DatabaseConnection,
    request: &FileRequest,
    created: &crate::trackers::CreatedIssue,
    client: &dyn Tracker,
    key: Option<&IdempotencyKey>,
    clock: &SharedClock,
    health: &mut Health,
) -> Filed {
    let link = NewLink {
        tracker_id: request.tracker_id,
        destination: request.destination.clone(),
        issue_id: created.issue_id.clone(),
        key: created.key.clone(),
        url: created.url.clone(),
    };
    let pending = key.map(|key| (key, tracker_write_keys::Operation::Create));
    match commit_filed_link(db, request, &link, pending, clock).await {
        FiledLink::Stored => {
            tracing::info!(
                name: "tracker.filing.filed",
                repo = %request.repo,
                number = %created.issue_id,
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                "filed a Tracker issue"
            );
            Filed::Linked(request.entity_id)
        }
        FiledLink::RowGone => {
            let issue = IssueRef {
                tracker_id: request.tracker_id,
                destination: request.destination.clone(),
                issue_id: created.issue_id.clone(),
                key: created.key.clone(),
                url: created.url.clone(),
            };
            let _ =
                close_issues_for_client(client, &request.destination, std::slice::from_ref(&issue))
                    .await;
            tracing::warn!(
                name: "tracker.filing.row_gone",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                repo = %request.repo,
                number = %created.issue_id,
                "row deleted (admin delete) while filing; closed the new issue"
            );
            Filed::Next
        }
        FiledLink::AlreadyLinked => {
            tracing::warn!(
                name: "tracker.filing.already_linked",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                destination = %request.destination,
                number = %created.issue_id,
                "a live Issue link appeared before the filed issue could be stored; left the new issue open"
            );
            Filed::Next
        }
        FiledLink::TrackerGone => {
            let issue = IssueRef {
                tracker_id: request.tracker_id,
                destination: request.destination.clone(),
                issue_id: created.issue_id.clone(),
                key: created.key.clone(),
                url: created.url.clone(),
            };
            let _ =
                close_issues_for_client(client, &request.destination, std::slice::from_ref(&issue))
                    .await;
            tracing::warn!(
                name: "tracker.filing.tracker_gone",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                destination = %request.destination,
                number = %created.issue_id,
                "the Tracker was deleted while filing; closed the new issue"
            );
            Filed::Next
        }
        FiledLink::StoreFailed(error) => {
            health.fail(&TrackerError {
                verdict: Verdict::Other,
                retry_after: None,
                detail: error.to_string(),
                remaining: None,
                status: None,
                unstamped: false,
            });
            tracing::error!(
                name: "tracker.filing.store_failed",
                error = %error,
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                repo = %request.repo,
                number = %created.issue_id,
                "Tracker filing could not store its link; the issue stays open and the \
                 batch stops"
            );
            Filed::Stop(BatchStop::StoreFailed)
        }
    }
}

/// Stores the created issue's identity, reporting what became of the row.
async fn commit_filed_link(
    db: &DatabaseConnection,
    request: &FileRequest,
    link: &NewLink,
    key: Option<(&IdempotencyKey, tracker_write_keys::Operation)>,
    clock: &SharedClock,
) -> FiledLink {
    let transaction = match db.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return FiledLink::StoreFailed(DbError::Database(error)),
    };
    let stored = issue_links::store_filed_link(
        &transaction,
        issue_target(request),
        issue_links::NewFiledLink {
            tracker_id: Some(link.tracker_id),
            destination: Some(link.destination.clone()),
            issue_id: link.issue_id.clone(),
            key: link.key.clone(),
            url: link.url.clone(),
        },
        clock.now().with_timezone(&Utc),
    )
    .await;
    let outcome = match stored {
        Ok(outcome) => outcome,
        Err(error) => {
            let _ = transaction.rollback().await;
            return FiledLink::StoreFailed(error);
        }
    };
    // A vanished row or Tracker can end in a foreign-key violation that leaves the
    // transaction aborted; the read path's early answer rolls back a clean one.
    if matches!(
        outcome,
        issue_links::StoreFiled::EntityGone | issue_links::StoreFiled::TrackerGone
    ) {
        let _ = transaction.rollback().await;
        return if matches!(outcome, issue_links::StoreFiled::EntityGone) {
            FiledLink::RowGone
        } else {
            FiledLink::TrackerGone
        };
    }
    let cleared = match key {
        Some((key, tracker_write_keys::Operation::Create)) => {
            tracker_write_keys::clear_matching(
                &transaction,
                issue_target(request),
                tracker_write_keys::Operation::Create,
                key,
            )
            .await
        }
        Some((key, operation)) => {
            if let Err(error) = tracker_write_keys::clear_for_target(
                &transaction,
                issue_target(request),
                tracker_write_keys::Operation::Create,
            )
            .await
            {
                let _ = transaction.rollback().await;
                return FiledLink::StoreFailed(error);
            }
            tracker_write_keys::clear_matching(&transaction, issue_target(request), operation, key)
                .await
        }
        None => {
            tracker_write_keys::clear_for_target(
                &transaction,
                issue_target(request),
                tracker_write_keys::Operation::Create,
            )
            .await
        }
    };
    if let Err(error) = cleared {
        let _ = transaction.rollback().await;
        return FiledLink::StoreFailed(error);
    }
    if let Err(error) = transaction.commit().await {
        return FiledLink::StoreFailed(DbError::Database(error));
    }
    match outcome {
        issue_links::StoreFiled::Stored => FiledLink::Stored,
        issue_links::StoreFiled::AlreadyLinked => FiledLink::AlreadyLinked,
        issue_links::StoreFiled::EntityGone => FiledLink::RowGone,
        issue_links::StoreFiled::TrackerGone => FiledLink::TrackerGone,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::time::Duration;

    use chrono::Utc;
    use flakeradar_core::model::EntityKind;
    use flakeradar_core::tracker::TrackerKind;
    use flakeradar_db::issue_links::IssueTarget;
    use flakeradar_db::tracker_write_keys::{self, IdempotencyKey};
    use flakeradar_test_support::{
        CapturedLog, TestDb, make_project, make_test_case, make_tracker, system_clock,
    };
    use sea_orm::{ConnectionTrait as _, DbBackend, Statement};
    use tokio_util::sync::CancellationToken;

    use super::{
        FileRequest, Filed, FiledLink, Health, NewLink, commit_filed_link, file_batch, file_one,
    };
    use crate::trackers::policy::{BatchStop, Verdict};
    use crate::trackers::{
        CloseReason, CreateIssue, CreatedIssue, IssueOutcome, IssueRef, Tracker, TrackerError,
        TrackerLimits,
    };

    /// A Tracker whose create fails with a chosen verdict and optional stop signal.
    struct CreatedRefusal {
        verdict: Verdict,
        status: Option<u16>,
        requires_key: bool,
        cancel: Option<CancellationToken>,
    }

    impl CreatedRefusal {
        /// The refusal whose answer is a 201 with no issue number.
        fn new(verdict: Verdict) -> Self {
            Self {
                verdict,
                status: Some(201),
                requires_key: false,
                cancel: None,
            }
        }

        /// A permanent 422 refusal that clears the pending create.
        fn permanent() -> Self {
            Self {
                verdict: Verdict::Other,
                status: Some(422),
                requires_key: false,
                cancel: None,
            }
        }
    }

    impl Tracker for CreatedRefusal {
        fn name(&self) -> &'static str {
            "stub"
        }

        fn kind(&self) -> TrackerKind {
            TrackerKind::GitHub
        }

        fn limits(&self) -> TrackerLimits {
            TrackerLimits {
                title_max_chars: 100,
                body_max_chars: 100,
                state_batch: 1,
            }
        }

        fn check_connection(&self) -> crate::BoxFuture<'_, Result<String, TrackerError>> {
            Box::pin(async { Ok("connected".to_owned()) })
        }

        fn requires_idempotency_key(&self) -> bool {
            self.requires_key
        }

        fn create_issue<'a>(
            &'a self,
            _req: CreateIssue<'a>,
        ) -> crate::BoxFuture<'a, Result<CreatedIssue, TrackerError>> {
            let verdict = self.verdict;
            let status = self.status;
            let cancel = self.cancel.clone();
            Box::pin(async move {
                if let Some(stop) = cancel {
                    stop.cancel();
                }
                let detail = if status == Some(201) {
                    "a rate-limited answer with status 201".to_owned()
                } else {
                    format!("a permanent refusal with status {}", status.unwrap_or(0))
                };
                Err(TrackerError {
                    verdict,
                    retry_after: (status == Some(201)).then(|| Duration::from_secs(60)),
                    detail,
                    remaining: (status == Some(201)).then(|| "0".to_owned()),
                    status,
                    unstamped: false,
                })
            })
        }

        fn comment<'a>(
            &'a self,
            _issue: &'a IssueRef,
            _body: &'a str,
        ) -> crate::BoxFuture<'a, Result<(), TrackerError>> {
            Box::pin(async { Ok(()) })
        }

        fn close<'a>(
            &'a self,
            _issue: &'a IssueRef,
            _reason: CloseReason,
        ) -> crate::BoxFuture<'a, Result<(), TrackerError>> {
            Box::pin(async { Ok(()) })
        }

        fn reopen<'a>(
            &'a self,
            _issue: &'a IssueRef,
        ) -> crate::BoxFuture<'a, Result<(), TrackerError>> {
            Box::pin(async { Ok(()) })
        }

        fn read_states<'a>(
            &'a self,
            _issues: &'a [IssueRef],
        ) -> crate::BoxFuture<'a, Result<Vec<IssueOutcome>, TrackerError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn find_issue<'a>(
            &'a self,
            _destination: &'a str,
            _key: Option<&'a str>,
            _url: Option<&'a str>,
        ) -> crate::BoxFuture<'a, Result<crate::trackers::FoundIssue, TrackerError>> {
            Box::pin(async {
                Err(TrackerError {
                    verdict: Verdict::Other,
                    retry_after: None,
                    detail: "not used".to_owned(),
                    remaining: None,
                    status: None,
                    unstamped: false,
                })
            })
        }
    }

    #[tokio::test]
    async fn a_201_with_a_rate_limited_verdict_stops_after_its_own_rule() {
        let db = TestDb::new().await.expect("a test database");
        let request = FileRequest::new(
            EntityKind::Test,
            1,
            "acme/app".to_owned(),
            "title".to_owned(),
            "body".to_owned(),
        );
        let clock = system_clock();
        let mut health = Health::default();
        let filed = file_one(
            db.connection(),
            &request,
            &CreatedRefusal::new(Verdict::RateLimited),
            "flakeradar",
            &clock,
            &mut health,
        )
        .await;
        assert!(
            matches!(filed, Filed::Stop(BatchStop::RateLimited)),
            "a 201 with a rate-limit verdict stops the batch"
        );
        assert_eq!(
            health.error.as_deref(),
            Some("a rate-limited answer with status 201")
        );
    }

    #[tokio::test]
    async fn an_unreadable_link_check_skips_the_row_without_a_create() {
        let db = TestDb::new().await.expect("a test database");
        db.connection()
            .execute_unprepared("ALTER TABLE issue_links RENAME TO issue_links_hidden")
            .await
            .expect("the table is hidden");
        let request = FileRequest::new(
            EntityKind::Test,
            1,
            "acme/app".to_owned(),
            "title".to_owned(),
            "body".to_owned(),
        );
        let clock = system_clock();
        let mut health = Health::default();
        let filed = file_one(
            db.connection(),
            &request,
            &CreatedRefusal::new(Verdict::Unreachable),
            "flakeradar",
            &clock,
            &mut health,
        )
        .await;
        assert!(
            matches!(filed, Filed::Next),
            "a failed link check skips the row instead of creating an issue"
        );
        assert!(health.error.is_none(), "the Tracker was not called");
        assert!(!health.accepted);
    }

    #[tokio::test]
    async fn a_create_error_with_an_accepted_verdict_costs_only_its_row() {
        let db = TestDb::new().await.expect("a test database");
        let request = FileRequest::new(
            EntityKind::Test,
            1,
            "acme/app".to_owned(),
            "title".to_owned(),
            "body".to_owned(),
        );
        let clock = system_clock();
        let mut health = Health::default();
        let filed = file_one(
            db.connection(),
            &request,
            &CreatedRefusal::new(Verdict::Accepted),
            "flakeradar",
            &clock,
            &mut health,
        )
        .await;
        assert!(
            matches!(filed, Filed::Next),
            "an error the policy would use still costs only its row"
        );
        assert_eq!(
            health.error.as_deref(),
            Some("a rate-limited answer with status 201")
        );
    }

    #[tokio::test]
    async fn a_stopped_batch_does_not_hand_back_a_skipped_repo() {
        let db = TestDb::new().await.expect("a test database");
        let tracker_id = make_tracker().create(&db).await.id;
        let project_a = make_project()
            .repo("acme/a")
            .project("default")
            .create(&db)
            .await;
        let project_b = make_project()
            .repo("acme/b")
            .project("default")
            .create(&db)
            .await;
        let a1 = make_test_case(&project_a).name("a1").create(&db).await.id;
        let a2 = make_test_case(&project_a).name("a2").create(&db).await.id;
        let b1 = make_test_case(&project_b).name("b1").create(&db).await.id;
        let clock = system_clock();
        let stop = CancellationToken::new();
        let stub = CreatedRefusal {
            verdict: Verdict::RepoDenied,
            status: Some(403),
            requires_key: false,
            cancel: Some(stop.clone()),
        };
        let mut first = FileRequest::new(
            EntityKind::Test,
            a1,
            "acme/a".to_owned(),
            "t1".to_owned(),
            "b1".to_owned(),
        );
        first.tracker_id = tracker_id;
        let mut second = FileRequest::new(
            EntityKind::Test,
            a2,
            "acme/a".to_owned(),
            "t2".to_owned(),
            "b2".to_owned(),
        );
        second.tracker_id = tracker_id;
        let mut third = FileRequest::new(
            EntityKind::Test,
            b1,
            "acme/b".to_owned(),
            "t3".to_owned(),
            "b3".to_owned(),
        );
        third.tracker_id = tracker_id;
        let now = clock.now().with_timezone(&Utc);
        let mut health = Health::default();

        let report = file_batch(
            db.connection(),
            vec![first, second, third],
            &stub,
            "flakeradar",
            &clock,
            &stop,
            &mut health,
        )
        .await;
        assert_eq!(report.stopped, Some(BatchStop::Stopped));
        assert_eq!(report.skipped, BTreeSet::from(["acme/a".to_owned()]));
        assert!(report.linked.is_empty());
        assert!(health.error.is_some(), "the 403 was recorded");
        let pending = tracker_write_keys::pending_creates(db.connection(), now)
            .await
            .expect("pending creates read");
        assert_eq!(
            pending,
            vec![IssueTarget {
                entity: EntityKind::Test,
                entity_id: b1,
            }],
            "the skipped Repo is not handed back and the other Repo is"
        );
    }

    #[tokio::test]
    async fn a_permanent_refusal_whose_pending_create_clear_fails_logs_and_skips_the_row() {
        let db = TestDb::new().await.expect("a test database");
        db.connection()
            .execute_unprepared(
                "ALTER TABLE tracker_write_keys RENAME TO tracker_write_keys_hidden",
            )
            .await
            .expect("the table is hidden");
        let request = FileRequest::new(
            EntityKind::Test,
            1,
            "acme/app".to_owned(),
            "title".to_owned(),
            "body".to_owned(),
        );
        let clock = system_clock();
        let mut health = Health::default();
        let (filed, logged) = CapturedLog::during_call(async {
            file_one(
                db.connection(),
                &request,
                &CreatedRefusal::permanent(),
                "flakeradar",
                &clock,
                &mut health,
            )
            .await
        })
        .await;
        assert!(
            matches!(filed, Filed::Next),
            "a failed key clear still costs only this row"
        );
        assert!(
            logged.contains("Tracker write key could not be cleared after a permanent refusal"),
            "the failed clear is logged: {logged}"
        );
        assert!(
            health
                .error
                .as_deref()
                .is_some_and(|error| error.contains("permanent refusal")),
            "the refusal is recorded: {:?}",
            health.error
        );
        let mut again = Health::default();
        let second = file_one(
            db.connection(),
            &request,
            &CreatedRefusal::permanent(),
            "flakeradar",
            &clock,
            &mut again,
        )
        .await;
        assert!(
            matches!(second, Filed::Next),
            "a repeated clear failure still costs only its row"
        );
        assert!(again.error.is_some());
    }

    #[tokio::test]
    async fn a_failed_write_key_store_skips_the_row_and_logs() {
        let db = TestDb::new().await.expect("a test database");
        db.connection()
            .execute_unprepared(
                "ALTER TABLE tracker_write_keys RENAME TO tracker_write_keys_hidden",
            )
            .await
            .expect("the table is hidden");
        let request = FileRequest::new(
            EntityKind::Test,
            1,
            "acme/app".to_owned(),
            "title".to_owned(),
            "body".to_owned(),
        );
        let clock = system_clock();
        let stub = CreatedRefusal {
            verdict: Verdict::Other,
            status: Some(422),
            requires_key: true,
            cancel: None,
        };
        let mut health = Health::default();
        let log = CapturedLog::install();
        let filed = file_one(
            db.connection(),
            &request,
            &stub,
            "flakeradar",
            &clock,
            &mut health,
        )
        .await;
        let logged = log.lines();
        drop(log);
        assert!(
            matches!(filed, Filed::Next),
            "a failed key store skips the row instead of creating without a key"
        );
        assert!(
            logged.contains("Tracker issue filing could not store its write key"),
            "the failed key store is logged: {logged}"
        );
        assert!(
            health
                .error
                .as_deref()
                .is_some_and(|error| error.contains("could not store its write key")),
            "the tracker health carries the failure: {:?}",
            health.error
        );
        assert!(!health.accepted);
        let mut again = Health::default();
        let second = file_one(
            db.connection(),
            &request,
            &stub,
            "flakeradar",
            &clock,
            &mut again,
        )
        .await;
        assert!(
            matches!(second, Filed::Next),
            "a repeated key store failure still skips the row"
        );
        assert!(again.error.is_some());
    }

    #[tokio::test]
    async fn a_failed_create_key_clear_while_storing_a_reopened_link_rolls_back() {
        let db = TestDb::new().await.expect("a test database");
        let tracker_id = make_tracker().create(&db).await.id;
        let project = make_project()
            .repo("acme/app")
            .project("default")
            .create(&db)
            .await;
        let test = make_test_case(&project).name("reopen").create(&db).await.id;
        db.connection()
            .execute_unprepared(
                "ALTER TABLE tracker_write_keys RENAME TO tracker_write_keys_hidden",
            )
            .await
            .expect("the table is hidden");
        let mut request = FileRequest::new(
            EntityKind::Test,
            test,
            "acme/app".to_owned(),
            "title".to_owned(),
            "body".to_owned(),
        );
        request.tracker_id = tracker_id;
        let link = NewLink {
            tracker_id,
            destination: "acme/app".to_owned(),
            issue_id: "77".to_owned(),
            key: "77".to_owned(),
            url: "https://github.com/acme/app/issues/77".to_owned(),
        };
        let key = IdempotencyKey::from_wire("reopen-key").expect("a valid key");
        let outcome = commit_filed_link(
            db.connection(),
            &request,
            &link,
            Some((&key, tracker_write_keys::Operation::ReopenComment)),
            &system_clock(),
        )
        .await;
        assert!(
            matches!(&outcome, FiledLink::StoreFailed(_)),
            "a failed create-key clear fails the link store: {outcome:?}"
        );
        let row = db
            .connection()
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                format!("SELECT count(*) AS total FROM issue_links WHERE test_case_id = {test}"),
            ))
            .await
            .expect("the link count reads")
            .expect("one row");
        let total: i64 = row.try_get("", "total").expect("a count");
        assert_eq!(total, 0, "the rolled-back store leaves no link behind");
    }
}
