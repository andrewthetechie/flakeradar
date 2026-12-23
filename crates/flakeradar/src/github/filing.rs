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
use flakeradar_db::trackers;
use flakeradar_db::{DbError, clock::SharedClock, reads::get_job};
use sea_orm::{ConnectionTrait, TransactionSession as _, TransactionTrait};
use tokio_util::sync::CancellationToken;

use super::bodies::{BODY_EXECUTIONS, job_issue_body, job_title, test_issue_body, test_title};
use super::client::{Answer, Api, Success};
use super::policy::{Action, BatchReport, BatchStop, Call, Operation, Verdict, batch_stop, step};
use super::sync::close_issues_after_removal;
use crate::settings::Settings;

/// The comment a reopen posts on the issue it reopens.
pub const REOPEN_COMMENT: &str =
    "FlakeRadar reopened this issue: the flaky test or CI job it tracks is flaky again.";

/// The issue-filing gate the configuration states.
#[must_use]
pub fn filing_gate(settings: &Settings) -> FilingGate {
    let github = settings.github();
    let fixed_streak = (github.fixed_streak > 0).then_some(github.fixed_streak);
    FilingGate::new(
        github.issue_min_score,
        github.issue_min_proven_flakes,
        github.issue_min_failures,
        fixed_streak,
    )
}

/// Files issues for the `kind` rows that now meet the filing gate. Never raises.
///
/// The two entities share the batch and differ in what an issue body reads: a Test
/// quotes its own Executions, a Job quotes its history, which the read settings
/// build from `clock`. Both gates read `clock` for the acknowledgement instant, so
/// an acknowledged row files nothing. One entry point states the gate, the emptiness
/// and the finished log once; `requests` states the batch once for both entities,
/// with its two `match` arms holding the candidate selection and what a body reads.
///
/// The report names the entity ids it linked, so the caller can keep the fixed-note
/// step off a link this same Report created.
pub async fn file_for(
    db: &(impl ConnectionTrait + TransactionTrait),
    kind: EntityKind,
    ids: &[i32],
    settings: &Settings,
    api: &Api,
    clock: &SharedClock,
    stop: &CancellationToken,
) -> BatchReport {
    if !api.configured() || ids.is_empty() {
        return BatchReport::default();
    }
    let now = clock.now().with_timezone(&Utc);
    match db.begin().await {
        Ok(tx) => match trackers::ensure_default_github_tracker(&tx, now).await {
            Ok(_) => {
                if let Err(error) = tx.commit().await {
                    tracing::warn!(
                        name: "github.filing.default_tracker_unwritable",
                        error = %error,
                        "GitHub issue filing could not commit the default Tracker",
                    );
                    return BatchReport::default();
                }
            }
            Err(error) => {
                let _ = tx.rollback().await;
                tracing::warn!(
                    name: "github.filing.default_tracker_unwritable",
                    error = %error,
                    "GitHub issue filing could not ensure the default Tracker",
                );
                return BatchReport::default();
            }
        },
        Err(error) => {
            tracing::warn!(
                name: "github.filing.default_tracker_unwritable",
                error = %error,
                "GitHub issue filing could not open a transaction for the default Tracker",
            );
            return BatchReport::default();
        }
    }
    let batch = requests(db, kind, ids, settings, clock).await;
    if batch.is_empty() {
        return BatchReport::default();
    }
    let report = file_batch(db, batch, settings, api, clock, stop).await;
    report.log(Operation::File);
    report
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

    /// The Repo's `owner/name` the candidate belongs to.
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
                    name: "github.filing.test_candidates_unreadable",
                    error = %error,
                    "GitHub issue filing could not read its Test candidates",
                );
                None
            }
        },
        EntityKind::Job => match filing::job_candidates(db, ids, gate, window, now).await {
            Ok(candidates) => Some(candidates.into_iter().map(Candidate::Job).collect()),
            Err(error) => {
                tracing::warn!(
                    name: "github.filing.job_candidates_unreadable",
                    error = %error,
                    "GitHub issue filing could not read its Job candidates",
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
    let mut batch = Vec::new();
    for candidate in candidates {
        let (title, body) = match &candidate {
            Candidate::Test(c) => {
                let read = filing::recent_executions(db, c.test.id, BODY_EXECUTIONS).await;
                let recent = match read {
                    Ok(recent) => recent,
                    Err(error) => {
                        tracing::warn!(
                            name: "github.filing.test_executions_unreadable",
                            error = %error,
                            "GitHub issue filing could not read a Test's Executions",
                        );
                        Vec::new()
                    }
                };
                (
                    test_title(&c.test.classname, &c.test.name),
                    test_issue_body(&c.test, &recent, &c.repo, &c.project, &c.root, settings),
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
                            name: "github.filing.job_executions_unreadable",
                            error = %error,
                            repo = %c.repo,
                            entity_id = c.job.id,
                            "GitHub issue filing could not read a Job's Executions"
                        );
                        None
                    }
                };
                (
                    job_title(&c.pipeline, &c.job.name),
                    job_issue_body(&c.job, &c.pipeline, &c.repo, history.as_ref(), settings),
                )
            }
        };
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

/// The issue numbers a reopen may revive, keyed by the entity id that remembers them.
///
/// A row whose completed close the issue-state sync stored within
/// `github_reopen_days` before `clock` now reopens that issue instead of filing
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
    match issue_links::reopenable(db, kind, targets, settings.github().reopen_days, now).await {
        Ok(reopen) => reopen,
        Err(error) => {
            tracing::warn!(
                name: "github.filing.last_closed_unreadable",
                error = %error,
                entity = kind.as_str(),
                "GitHub issue filing could not read the closes a re-arm remembered",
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

/// What one row of the filing batch came to.
///
/// The batch holds the state that spans rows — which Repos it stopped asking, and
/// why it ended — so a row answers what happened rather than writing into the
/// report behind its back.
enum Filed {
    /// The link to the issue GitHub just created is stored on this entity.
    Linked(i32),
    /// Nothing was filed for this row, and the batch carries on.
    Next,
    /// GitHub will not take this Repo's calls for the rest of the batch.
    SkipRepo,
    /// The batch is over, because of this.
    Stop(BatchStop),
}

/// Files one batch of rendered issues, whichever entity they describe.
///
/// A filing `POST` is never interrupted, because its issue would be stranded; the
/// batch stops before the next one once `stop` fires.
async fn file_batch(
    db: &(impl ConnectionTrait + TransactionTrait),
    batch: Vec<FileRequest>,
    settings: &Settings,
    api: &Api,
    clock: &SharedClock,
    stop: &CancellationToken,
) -> BatchReport {
    let mut report = BatchReport::default();
    for request in batch {
        if stop.is_cancelled() {
            tracing::info!(
                name: "github.filing.stopped",
                entity = request.target.as_str(),
                "stopping the issue-filing batch: leadership ended"
            );
            report.stopped = Some(BatchStop::Stopped);
            break;
        }
        if report.skipped.contains(&request.repo) {
            continue;
        }
        match file_one(db, &request, settings, api, clock).await {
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

/// Files one issue and stores its number, answering which way the batch goes.
async fn file_one(
    db: &(impl ConnectionTrait + TransactionTrait),
    request: &FileRequest,
    settings: &Settings,
    api: &Api,
    clock: &SharedClock,
) -> Filed {
    if let Some(close) = &request.reopen {
        match reopen_one(db, request, close, api, clock).await {
            Reopened::Decided(filed) => return filed,
            // The issue is gone; the create below files a fresh one.
            Reopened::Rearm => {}
        }
    }
    let call = step(
        Operation::File,
        Success::Created,
        // Boxed so the batch's frame holds a pointer rather than the request's own
        // future while `step` runs.
        Box::pin(api.create_issue(
            &request.destination,
            &request.title,
            &request.body,
            &settings.github().issue_label,
        )),
        |error| {
            tracing::warn!(
                name: "github.filing.unreachable",
                error = %error,
                entity = request.target.as_str(),
                "GitHub unreachable, skipping issue filing",
            );
        },
    )
    .await;
    let (answer, filing) = match call {
        Call::Answered { answer, action, .. } => (answer, action),
        // Filing never carries on without an answer, which is the table's own
        // `File`/`Unreachable` cell.
        Call::Unreachable { .. } => return Filed::Stop(call.stop()),
    };
    match filing {
        Action::Use => record_filed(db, request, &answer, api, clock).await,
        Action::Stop => {
            tracing::warn!(
                name: "github.filing.rate_limited",
                remaining = %answer.remaining_text(),
                "GitHub rate limit; stopping the filing batch"
            );
            Filed::Stop(batch_stop(answer.classify(Success::Created)))
        }
        Action::SkipRepo => {
            tracing::warn!(
                name: "github.filing.repo_skipped",
                repo = %request.repo,
                status = answer.status(),
                body = %answer.short_text(),
                "GitHub issue creation skipped for this Repo"
            );
            Filed::SkipRepo
        }
        Action::SkipRow | Action::Rearm => {
            tracing::warn!(
                name: "github.filing.create_failed",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                repo = %request.repo,
                status = answer.status(),
                body = %answer.short_text(),
                "GitHub issue creation failed"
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
///
/// The comment is best effort: a comment that fails leaves the reopen and the
/// link standing, because the issue is open again either way. On a vanished row
/// the freshly reopened issue stays open — closing it would blame a project
/// deletion that never happened.
async fn reopen_one(
    db: &(impl ConnectionTrait + TransactionTrait),
    request: &FileRequest,
    close: &issue_links::RememberedClose,
    api: &Api,
    clock: &SharedClock,
) -> Reopened {
    let Ok(number) = close.issue_id.parse::<i32>() else {
        tracing::warn!(
            name: "github.filing.reopen_issue_id_unusable",
            entity = request.target.as_str(),
            entity_id = request.entity_id,
            destination = %request.destination,
            "the remembered close has no GitHub issue number; filing a fresh issue"
        );
        return Reopened::Rearm;
    };
    let call = step(
        Operation::Reopen,
        Success::Fetched,
        // Boxed so the batch's frame holds a pointer rather than the request's own
        // future while `step` runs.
        Box::pin(api.reopen_issue(&request.destination, number)),
        |error| {
            tracing::warn!(
                name: "github.filing.reopen_unreachable",
                error = %error,
                entity = request.target.as_str(),
                "GitHub unreachable, skipping issue filing",
            );
        },
    )
    .await;
    let (answer, filing) = match call {
        Call::Answered { answer, action, .. } => (answer, action),
        // A reopen never carries on without an answer, which is the table's own
        // `Reopen`/`Unreachable` cell.
        Call::Unreachable { .. } => return Reopened::Decided(Filed::Stop(call.stop())),
    };
    match filing {
        Action::Use => {
            comment_on_reopen(request, number, api).await;
            store_reopened_link(db, request, number, clock).await
        }
        Action::Stop => {
            tracing::warn!(
                name: "github.filing.rate_limited",
                remaining = %answer.remaining_text(),
                "GitHub rate limit; stopping the filing batch"
            );
            Reopened::Decided(Filed::Stop(batch_stop(answer.classify(Success::Fetched))))
        }
        Action::SkipRepo => {
            tracing::warn!(
                name: "github.filing.repo_skipped",
                repo = %request.repo,
                status = answer.status(),
                body = %answer.short_text(),
                "GitHub issue reopen skipped for this Repo"
            );
            Reopened::Decided(Filed::SkipRepo)
        }
        Action::SkipRow => {
            tracing::warn!(
                name: "github.filing.reopen_failed",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                repo = %request.repo,
                status = answer.status(),
                body = %answer.short_text(),
                "GitHub issue reopen failed"
            );
            Reopened::Decided(Filed::Next)
        }
        Action::Rearm => {
            tracing::info!(
                name: "github.filing.reopen_gone",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                repo = %request.repo,
                number,
                status = answer.status(),
                "the issue to reopen is gone; filing a fresh issue"
            );
            Reopened::Rearm
        }
    }
}

/// Stores the reopened issue's link, logging what became of the row.
///
/// The log names and the answers mirror `record_filed`'s, except that a vanished
/// row does not close the issue: it was already open before this batch ran.
async fn store_reopened_link(
    db: &(impl ConnectionTrait + TransactionTrait),
    request: &FileRequest,
    number: i32,
    clock: &SharedClock,
) -> Reopened {
    match commit_filed_link(db, request, number, clock).await {
        FiledLink::Stored => {
            tracing::info!(
                name: "github.filing.reopened",
                repo = %request.repo,
                number,
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                "reopened a GitHub issue"
            );
            Reopened::Decided(Filed::Linked(request.entity_id))
        }
        FiledLink::AlreadyLinked => {
            tracing::warn!(
                name: "github.filing.reopen_already_linked",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                destination = %request.destination,
                number,
                "a live Issue link appeared while reopening; left the issue open"
            );
            Reopened::Decided(Filed::Next)
        }
        FiledLink::TrackerGone => {
            tracing::warn!(
                name: "github.filing.reopen_tracker_gone",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                destination = %request.destination,
                number,
                "the Tracker was deleted while reopening; left the issue open"
            );
            Reopened::Decided(Filed::Next)
        }
        FiledLink::RowGone => {
            tracing::warn!(
                name: "github.filing.reopen_row_gone",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                repo = %request.repo,
                number,
                "row deleted (admin delete) while reopening; left the issue open"
            );
            Reopened::Decided(Filed::Next)
        }
        FiledLink::StoreFailed(error) => {
            // A link this server cannot store ends the outcome here: the reopened
            // issue stays open, and no later batch runs.
            tracing::error!(
                name: "github.filing.store_failed",
                error = %error,
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                repo = %request.repo,
                number,
                "GitHub filing could not store its link; the reopened issue stays \
                 open and the batch stops"
            );
            Reopened::Decided(Filed::Stop(BatchStop::StoreFailed))
        }
    }
}

/// Posts the reopen comment, best effort: a failure is logged, nothing undone.
async fn comment_on_reopen(request: &FileRequest, number: i32, api: &Api) {
    match api
        .comment(&request.destination, number, REOPEN_COMMENT)
        .await
    {
        Ok(answer) if answer.classify(Success::Created) == Verdict::Accepted => {}
        Ok(answer) => {
            tracing::warn!(
                name: "github.filing.reopen_comment_failed",
                repo = %request.repo,
                number,
                status = answer.status(),
                body = %answer.short_text(),
                "the reopen comment failed; the reopen and its link stand"
            );
        }
        Err(error) => {
            tracing::warn!(
                name: "github.filing.reopen_comment_failed",
                error = %error,
                repo = %request.repo,
                number,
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

/// Records one filed issue's outcome, answering where the batch goes next.
///
/// A store that fails is not a deleted row: the issue stays open, and the batch
/// ends. Only a vanished row closes the issue just created.
async fn record_filed(
    db: &(impl ConnectionTrait + TransactionTrait),
    request: &FileRequest,
    answer: &Answer,
    api: &Api,
    clock: &SharedClock,
) -> Filed {
    let Some(number) = answer.issue_number() else {
        tracing::warn!(
            name: "github.filing.create_without_number",
            repo = %request.repo,
            body = %answer.short_text(),
            "GitHub issue creation returned 201 with no issue number"
        );
        return Filed::Next;
    };
    match commit_filed_link(db, request, number, clock).await {
        FiledLink::Stored => {
            tracing::info!(
                name: "github.filing.filed",
                repo = %request.repo,
                number,
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                "filed a GitHub issue"
            );
            Filed::Linked(request.entity_id)
        }
        FiledLink::RowGone => {
            // The row vanished mid-filing: the number is referenced nowhere, so
            // close the issue just created, best effort.
            let _ = close_issues_after_removal(&request.destination, &[number], api).await;
            tracing::warn!(
                name: "github.filing.row_gone",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                repo = %request.repo,
                number,
                "row deleted (admin delete) while filing; closed the new issue"
            );
            Filed::Next
        }
        FiledLink::AlreadyLinked => {
            tracing::warn!(
                name: "github.filing.already_linked",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                destination = %request.destination,
                number,
                "a live Issue link appeared before the filed issue could be stored; left the new issue open"
            );
            Filed::Next
        }
        FiledLink::TrackerGone => {
            let _ = close_issues_after_removal(&request.destination, &[number], api).await;
            tracing::warn!(
                name: "github.filing.tracker_gone",
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                destination = %request.destination,
                number,
                "the Tracker was deleted while filing; closed the new issue"
            );
            Filed::Next
        }
        FiledLink::StoreFailed(error) => {
            // A link this server cannot store ends the outcome here: the issue
            // just created stays open, and no later batch runs.
            tracing::error!(
                name: "github.filing.store_failed",
                error = %error,
                entity = request.target.as_str(),
                entity_id = request.entity_id,
                repo = %request.repo,
                number,
                "GitHub filing could not store its link; the issue stays open and the \
                 batch stops"
            );
            Filed::Stop(BatchStop::StoreFailed)
        }
    }
}

/// Stores the number GitHub just created, reporting what became of the row.
///
/// A savepoint, so a row deleted under us by an admin delete costs only this
/// filing rather than the rest of the batch; a vanished row is an `UPDATE` with
/// no affected row. A failed store is neither: the row may still exist, so the
/// caller must not treat it as gone.
async fn commit_filed_link(
    db: &(impl ConnectionTrait + TransactionTrait),
    request: &FileRequest,
    number: i32,
    clock: &SharedClock,
) -> FiledLink {
    let savepoint = match db.begin().await {
        Ok(savepoint) => savepoint,
        Err(error) => return FiledLink::StoreFailed(DbError::Database(error)),
    };
    let stored = issue_links::store_filed_link(
        &savepoint,
        issue_links::IssueTarget {
            entity: request.target,
            entity_id: request.entity_id,
        },
        issue_links::NewFiledLink {
            tracker_id: Some(request.tracker_id),
            destination: Some(request.destination.clone()),
            issue_id: number.to_string(),
            key: number.to_string(),
            url: String::new(),
        },
        clock.now().with_timezone(&Utc),
    )
    .await;
    let outcome = match stored {
        Ok(outcome) => outcome,
        Err(error) => {
            let _ = savepoint.rollback().await;
            return FiledLink::StoreFailed(error);
        }
    };
    match outcome {
        issue_links::StoreFiled::Stored => {
            if let Err(error) = savepoint.commit().await {
                return FiledLink::StoreFailed(DbError::Database(error));
            }
            FiledLink::Stored
        }
        issue_links::StoreFiled::AlreadyLinked => {
            let _ = savepoint.rollback().await;
            FiledLink::AlreadyLinked
        }
        issue_links::StoreFiled::EntityGone => {
            let _ = savepoint.rollback().await;
            FiledLink::RowGone
        }
        issue_links::StoreFiled::TrackerGone => {
            let _ = savepoint.rollback().await;
            FiledLink::TrackerGone
        }
    }
}
