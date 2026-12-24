//! Shared issue-state batching at Tracker limits, failures and stop rules.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a fixture or assertion failure is the test failing loudly"
)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use flakeradar::settings::Settings;
use flakeradar::trackers::policy::BatchStop;
use flakeradar::trackers::registry::{LoadedTracker, TrackerState};
use flakeradar::trackers::{
    CloseReason, CreatedIssue, FoundIssue, IssueOutcome, IssueRef, Tracker, TrackerError,
    TrackerLimits, sync_closed_issues_for_clients, sync_closed_issues_with_monotonic,
};
use flakeradar_core::model::EntityKind;
use flakeradar_core::tracker::IssueState;
use flakeradar_db::clock::SharedMonotonic;
use flakeradar_test_support::{
    CapturedLog, ScriptedMonotonic, TestDb, ensure_test_default_tracker, link_of, stamp,
    stamp_link, stamp_note, system_clock,
};
use sea_orm::{ConnectionTrait as _, DbBackend, Statement, Value};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::support::{flaky_test_in, gh_settings, lines_with, unstopped};

type Reply = dyn Fn(&[IssueRef]) -> Result<Vec<IssueOutcome>, TrackerError> + Send + Sync;

/// One Tracker double whose state reads are scripted and recorded.
struct BatchStub {
    limit: usize,
    calls: Arc<Mutex<Vec<Vec<String>>>>,
    reply: Arc<Reply>,
    block: Option<Arc<Notify>>,
}

impl BatchStub {
    fn new(
        limit: usize,
        calls: Arc<Mutex<Vec<Vec<String>>>>,
        reply: impl Fn(&[IssueRef]) -> Result<Vec<IssueOutcome>, TrackerError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            limit,
            calls,
            reply: Arc::new(reply),
            block: None,
        }
    }

    fn open(limit: usize, calls: Arc<Mutex<Vec<Vec<String>>>>) -> Self {
        Self::new(limit, calls, |issues| {
            Ok(issues.iter().map(open_outcome).collect())
        })
    }

    fn blocked(mut self, started: Arc<Notify>) -> Self {
        self.block = Some(started);
        self
    }
}

impl Tracker for BatchStub {
    fn name(&self) -> &'static str {
        "BatchStub"
    }

    fn kind(&self) -> flakeradar_core::tracker::TrackerKind {
        flakeradar_core::tracker::TrackerKind::Plugin
    }

    fn limits(&self) -> TrackerLimits {
        TrackerLimits {
            title_max_chars: 1000,
            body_max_chars: 1000,
            state_batch: self.limit,
        }
    }

    fn check_connection(&self) -> flakeradar::BoxFuture<'_, Result<String, TrackerError>> {
        Box::pin(async { Ok("connected".to_owned()) })
    }

    fn create_issue<'a>(
        &'a self,
        _req: flakeradar::trackers::CreateIssue<'a>,
    ) -> flakeradar::BoxFuture<'a, Result<CreatedIssue, TrackerError>> {
        Box::pin(async { Err(not_used()) })
    }

    fn comment<'a>(
        &'a self,
        _issue: &'a IssueRef,
        _body: &'a str,
    ) -> flakeradar::BoxFuture<'a, Result<(), TrackerError>> {
        Box::pin(async { Err(not_used()) })
    }

    fn close<'a>(
        &'a self,
        _issue: &'a IssueRef,
        _reason: CloseReason,
    ) -> flakeradar::BoxFuture<'a, Result<(), TrackerError>> {
        Box::pin(async { Err(not_used()) })
    }

    fn reopen<'a>(
        &'a self,
        _issue: &'a IssueRef,
    ) -> flakeradar::BoxFuture<'a, Result<(), TrackerError>> {
        Box::pin(async { Err(not_used()) })
    }

    fn read_states<'a>(
        &'a self,
        issues: &'a [IssueRef],
    ) -> flakeradar::BoxFuture<'a, Result<Vec<IssueOutcome>, TrackerError>> {
        Box::pin(async move {
            self.calls
                .lock()
                .expect("calls lock")
                .push(issues.iter().map(|issue| issue.issue_id.clone()).collect());
            if let Some(started) = &self.block {
                started.notify_one();
                std::future::pending::<()>().await;
            }
            (self.reply)(issues)
        })
    }

    fn find_issue<'a>(
        &'a self,
        _destination: &'a str,
        _key: Option<&'a str>,
        _url: Option<&'a str>,
    ) -> flakeradar::BoxFuture<'a, Result<FoundIssue, TrackerError>> {
        Box::pin(async { Err(not_used()) })
    }
}

fn not_used() -> TrackerError {
    TrackerError {
        verdict: flakeradar::trackers::Verdict::Other,
        retry_after: None,
        detail: "not used by the sync".to_owned(),
        remaining: None,
        status: None,
        unstamped: false,
    }
}

fn tracker_error(
    verdict: flakeradar::trackers::Verdict,
    status: Option<u16>,
    unstamped: bool,
) -> TrackerError {
    TrackerError {
        verdict,
        retry_after: (verdict == flakeradar::trackers::Verdict::RateLimited)
            .then(|| std::time::Duration::from_secs(30)),
        detail: format!("stub answered {verdict:?}"),
        remaining: None,
        status,
        unstamped,
    }
}

fn found(
    destination: &str,
    issue_id: &str,
    key: &str,
    url: &str,
    state: IssueState,
    close_reason: CloseReason,
) -> FoundIssue {
    FoundIssue {
        issue_id: issue_id.to_owned(),
        key: key.to_owned(),
        url: url.to_owned(),
        destination: destination.to_owned(),
        state,
        close_reason,
    }
}

fn open_outcome(issue: &IssueRef) -> IssueOutcome {
    IssueOutcome::Open(found(
        &issue.destination,
        &issue.issue_id,
        &issue.issue_id,
        &format!(
            "https://tracker.example/{}/{}",
            issue.destination, issue.issue_id
        ),
        IssueState::Open,
        CloseReason::NoReason,
    ))
}

async fn loaded_stub(db: &TestDb, stub: BatchStub) -> LoadedTracker {
    let id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let tracker = flakeradar_db::trackers::tracker_row(db.connection(), id)
        .await
        .expect("the row reads")
        .expect("the Tracker exists");
    LoadedTracker {
        tracker,
        client: Some(Arc::new(stub)),
        state: TrackerState::Ready,
    }
}

async fn seed_link(db: &TestDb, number: i32) -> i32 {
    let test = flaky_test_in(db, "acme/app", &format!("p{number}"), &format!("t{number}")).await;
    stamp_link(db, EntityKind::Test, test, stamp().number(number)).await;
    test
}

async fn row_of(db: &TestDb, test: i32) -> (String, String, String) {
    let row = db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT destination, issue_id, state FROM issue_links WHERE test_case_id = $1",
            [Value::from(test)],
        ))
        .await
        .expect("the link reads")
        .expect("the link exists");
    (
        row.try_get("", "destination").expect("destination"),
        row.try_get("", "issue_id").expect("issue_id"),
        row.try_get("", "state").expect("state"),
    )
}

async fn sync_with(
    db: &TestDb,
    settings: &Settings,
    loaded: &[LoadedTracker],
    stop: &CancellationToken,
) -> flakeradar::trackers::BatchReport {
    sync_closed_issues_for_clients(db.connection(), settings, loaded, &system_clock(), stop).await
}

#[tokio::test]
async fn a_full_batch_of_due_links_is_one_read_states_call() {
    let db = TestDb::new().await.expect("a test database");
    let mut tests = Vec::new();
    for number in [11, 12, 13] {
        tests.push(seed_link(&db, number).await);
    }
    let calls = Arc::new(Mutex::new(Vec::new()));
    let loaded = loaded_stub(&db, BatchStub::open(10, Arc::clone(&calls))).await;

    let report = sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;

    assert_eq!(
        *calls.lock().expect("calls lock"),
        vec![vec!["11".to_owned(), "12".to_owned(), "13".to_owned()]],
        "one call carries the whole due batch in row order"
    );
    assert_eq!(report.stopped, None);
    for test in tests {
        assert!(
            link_of(&db, EntityKind::Test, test).await.checked(),
            "every row of the batch is stamped"
        );
    }
}

#[tokio::test]
async fn a_batch_larger_than_the_limit_splits_into_ordered_calls() {
    let db = TestDb::new().await.expect("a test database");
    let mut tests = Vec::new();
    for number in [21, 22, 23, 24, 25] {
        tests.push(seed_link(&db, number).await);
    }
    let calls = Arc::new(Mutex::new(Vec::new()));
    let loaded = loaded_stub(&db, BatchStub::open(2, Arc::clone(&calls))).await;

    let report = sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;

    assert_eq!(
        *calls.lock().expect("calls lock"),
        vec![
            vec!["21".to_owned(), "22".to_owned()],
            vec!["23".to_owned(), "24".to_owned()],
            vec!["25".to_owned()],
        ]
    );
    assert_eq!(report.stopped, None);
    for test in tests {
        assert!(link_of(&db, EntityKind::Test, test).await.checked());
    }
}

#[tokio::test]
async fn a_limit_of_one_keeps_the_call_per_row() {
    let db = TestDb::new().await.expect("a test database");
    let first = seed_link(&db, 31).await;
    let second = seed_link(&db, 32).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let loaded = loaded_stub(&db, BatchStub::open(1, Arc::clone(&calls))).await;

    sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;

    assert_eq!(
        *calls.lock().expect("calls lock"),
        vec![vec!["31".to_owned()], vec!["32".to_owned()]]
    );
    assert!(link_of(&db, EntityKind::Test, first).await.checked());
    assert!(link_of(&db, EntityKind::Test, second).await.checked());
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one batch covers every per-row outcome in the sync contract"
)]
async fn mixed_outcomes_in_one_batch_apply_to_their_own_rows() {
    let db = TestDb::new().await.expect("a test database");
    let mut tests = Vec::new();
    for number in [41, 42, 43, 44, 45, 46, 47, 48] {
        tests.push(seed_link(&db, number).await);
    }
    let open = tests[0];
    let completed = tests[1];
    let declined = tests[2];
    let moved = tests[3];
    let moved_unreadable = tests[4];
    let gone = tests[5];
    let unreadable = tests[6];
    let unusable = tests[7];
    stamp_note(&db, EntityKind::Test, completed).await;
    stamp_note(&db, EntityKind::Test, declined).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let loaded = loaded_stub(
        &db,
        BatchStub::new(10, Arc::clone(&calls), |issues| {
            Ok(issues
                .iter()
                .map(|issue| match issue.issue_id.as_str() {
                    "41" => open_outcome(issue),
                    "42" => IssueOutcome::Closed {
                        issue: found(
                            &issue.destination,
                            "42",
                            "42",
                            &issue.url,
                            IssueState::Open,
                            CloseReason::Completed,
                        ),
                        reason: CloseReason::Completed,
                    },
                    "43" => IssueOutcome::Closed {
                        issue: found(
                            &issue.destination,
                            "43",
                            "43",
                            &issue.url,
                            IssueState::Declined,
                            CloseReason::Declined,
                        ),
                        reason: CloseReason::Declined,
                    },
                    "44" => IssueOutcome::Moved {
                        to: "acme/moved".to_owned(),
                        readable: Some(found(
                            "acme/moved",
                            "440",
                            "440",
                            "https://tracker.example/acme/moved/440",
                            IssueState::Open,
                            CloseReason::NoReason,
                        )),
                    },
                    "45" => IssueOutcome::Moved {
                        to: "acme/moved".to_owned(),
                        readable: None,
                    },
                    "46" => IssueOutcome::NotFound {
                        destination_readable: true,
                    },
                    "47" => IssueOutcome::NotFound {
                        destination_readable: false,
                    },
                    "48" => IssueOutcome::Unchanged(found(
                        &issue.destination,
                        "48",
                        "48",
                        &issue.url,
                        IssueState::Open,
                        CloseReason::NoReason,
                    )),
                    other => panic!("unexpected issue {other}"),
                })
                .collect())
        }),
    )
    .await;

    let report = sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;

    assert_eq!(
        *calls.lock().expect("calls lock"),
        vec![vec![
            "41".to_owned(),
            "42".to_owned(),
            "43".to_owned(),
            "44".to_owned(),
            "45".to_owned(),
            "46".to_owned(),
            "47".to_owned(),
            "48".to_owned(),
        ]],
        "one batch made one call"
    );
    assert_eq!(report.stopped, None);
    let link = link_of(&db, EntityKind::Test, open).await;
    assert_eq!(link.number, Some(41));
    assert!(link.checked() && !link.closed);

    let link = link_of(&db, EntityKind::Test, completed).await;
    assert_eq!(link.number, None, "a completed close re-arms the link");
    assert_eq!(link.last_closed_number, Some(42));
    assert_eq!(
        link.noted_at, None,
        "the re-arm clears the fixed note stamp"
    );
    assert_eq!(link.checked_at, Some(link.last_closed_at.expect("stamped")));

    let link = link_of(&db, EntityKind::Test, declined).await;
    assert_eq!(link.number, Some(43));
    assert!(link.closed, "a declined close keeps the link");
    assert!(link.noted(), "a declined close keeps the note stamp");
    assert!(link.checked());

    let (destination, issue_id, state) = row_of(&db, moved).await;
    assert_eq!(
        (destination.as_str(), issue_id.as_str(), state.as_str()),
        ("acme/moved", "440", "open"),
        "a readable move rewrites the link"
    );
    assert!(link_of(&db, EntityKind::Test, moved).await.checked());

    let (destination, issue_id, state) = row_of(&db, moved_unreadable).await;
    assert_eq!(
        (destination.as_str(), issue_id.as_str(), state.as_str()),
        ("acme/app", "45", "moved"),
        "an unreadable move stamps the link moved and keeps its place"
    );
    assert!(
        link_of(&db, EntityKind::Test, moved_unreadable)
            .await
            .checked()
    );

    let link = link_of(&db, EntityKind::Test, gone).await;
    assert_eq!(link.number, None, "a per-issue not-found re-arms the link");

    let link = link_of(&db, EntityKind::Test, unreadable).await;
    assert_eq!(link.number, Some(47));
    assert!(link.checked(), "an unreadable Destination keeps and stamps");

    let link = link_of(&db, EntityKind::Test, unusable).await;
    assert_eq!(link.number, Some(48));
    assert!(link.checked(), "an unusable answer keeps and stamps");
}

#[tokio::test]
async fn a_rate_limit_in_the_middle_of_a_batch_stamps_earlier_batches_only() {
    let db = TestDb::new().await.expect("a test database");
    let mut tests = Vec::new();
    for number in [51, 52, 53, 54, 55] {
        tests.push(seed_link(&db, number).await);
    }
    let call = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let loaded = loaded_stub(
        &db,
        BatchStub::new(2, Arc::clone(&calls), {
            let call = Arc::clone(&call);
            move |issues| {
                if call.fetch_add(1, Ordering::SeqCst) == 1 {
                    Err(tracker_error(
                        flakeradar::trackers::Verdict::RateLimited,
                        Some(429),
                        false,
                    ))
                } else {
                    Ok(issues.iter().map(open_outcome).collect())
                }
            }
        }),
    )
    .await;

    let report = sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;

    assert_eq!(
        *calls.lock().expect("calls lock"),
        vec![
            vec!["51".to_owned(), "52".to_owned()],
            vec!["53".to_owned(), "54".to_owned()],
        ],
        "the batch that met the limit did not continue to the last row"
    );
    assert_eq!(report.stopped, Some(BatchStop::RateLimited));
    assert!(link_of(&db, EntityKind::Test, tests[0]).await.checked());
    assert!(link_of(&db, EntityKind::Test, tests[1]).await.checked());
    for test in &tests[2..] {
        assert!(
            !link_of(&db, EntityKind::Test, *test).await.checked(),
            "the unanswered rows stay due"
        );
    }

    let retry_calls = Arc::new(Mutex::new(Vec::new()));
    let retry = loaded_stub(&db, BatchStub::open(2, Arc::clone(&retry_calls))).await;
    sync_with(&db, &gh_settings(&[]), &[retry], &unstopped()).await;
    assert_eq!(
        *retry_calls.lock().expect("calls lock"),
        vec![
            vec!["53".to_owned(), "54".to_owned()],
            vec!["55".to_owned(), "51".to_owned()],
            vec!["52".to_owned()],
        ],
        "the next pass takes the unstamped rows first in row order"
    );
}

#[tokio::test]
async fn a_cancel_during_a_batch_leaves_every_row_of_that_batch_unstamped() {
    let db = TestDb::new().await.expect("a test database");
    let mut tests = Vec::new();
    for number in [61, 62, 63] {
        tests.push(seed_link(&db, number).await);
    }
    let started = Arc::new(Notify::new());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let loaded = loaded_stub(
        &db,
        BatchStub::open(10, Arc::clone(&calls)).blocked(Arc::clone(&started)),
    )
    .await;
    let stop = CancellationToken::new();
    let connection = db.connection().clone();
    let settings = gh_settings(&[]);
    let stop_task = stop.clone();
    let handle = tokio::spawn(async move {
        sync_closed_issues_for_clients(
            &connection,
            &settings,
            &[loaded],
            &system_clock(),
            &stop_task,
        )
        .await
    });
    started.notified().await;
    stop.cancel();
    let report = handle.await.expect("the sync task finishes");

    assert_eq!(report.stopped, Some(BatchStop::Stopped));
    assert_eq!(
        *calls.lock().expect("calls lock"),
        vec![vec!["61".to_owned(), "62".to_owned(), "63".to_owned()]]
    );
    for test in tests {
        assert!(
            !link_of(&db, EntityKind::Test, test).await.checked(),
            "a cancelled batch stamps no row"
        );
    }
}

#[tokio::test]
async fn incomplete_and_extra_batch_answers_keep_and_stamp_every_row() {
    for delta in [-1_i64, 1_i64] {
        let db = TestDb::new().await.expect("a test database");
        let first = seed_link(&db, 71).await;
        let second = seed_link(&db, 72).await;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let loaded = loaded_stub(
            &db,
            BatchStub::new(10, Arc::clone(&calls), move |issues| {
                let mut outcomes: Vec<IssueOutcome> = issues.iter().map(open_outcome).collect();
                if delta < 0 {
                    outcomes.pop();
                } else {
                    outcomes.push(open_outcome(&issues[0]));
                }
                Ok(outcomes)
            }),
        )
        .await;

        let report = sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;

        assert_eq!(report.stopped, None, "delta {delta}");
        assert_eq!(
            *calls.lock().expect("calls lock"),
            vec![vec!["71".to_owned(), "72".to_owned()]],
            "delta {delta}"
        );
        for test in [first, second] {
            let link = link_of(&db, EntityKind::Test, test).await;
            assert!(
                link.checked(),
                "delta {delta}: an invalid answer stamps the row it could not match"
            );
        }
        assert_eq!(
            link_of(&db, EntityKind::Test, first).await.number,
            Some(71),
            "delta {delta}: no link is re-armed from a mismatched answer"
        );
        assert_eq!(
            link_of(&db, EntityKind::Test, second).await.number,
            Some(72),
            "delta {delta}"
        );
    }
}

#[tokio::test]
async fn a_whole_request_not_found_keeps_a_batch_but_rearms_a_single_row() {
    let db = TestDb::new().await.expect("a test database");
    let first = seed_link(&db, 81).await;
    let second = seed_link(&db, 82).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let loaded = loaded_stub(
        &db,
        BatchStub::new(10, Arc::clone(&calls), |_issues| {
            Err(tracker_error(
                flakeradar::trackers::Verdict::NotFound,
                Some(404),
                false,
            ))
        }),
    )
    .await;

    let report = sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;

    assert_eq!(report.stopped, None);
    for (test, number) in [(first, 81), (second, 82)] {
        let link = link_of(&db, EntityKind::Test, test).await;
        assert_eq!(
            link.number,
            Some(number),
            "a whole-request 404 is not a per-issue gone answer"
        );
        assert!(link.checked(), "the batch error rotates the rows");
    }

    let single_db = TestDb::new().await.expect("a test database");
    let single = seed_link(&single_db, 83).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let loaded = loaded_stub(
        &single_db,
        BatchStub::new(1, Arc::clone(&calls), |_issues| {
            Err(tracker_error(
                flakeradar::trackers::Verdict::NotFound,
                Some(404),
                false,
            ))
        }),
    )
    .await;
    sync_with(&single_db, &gh_settings(&[]), &[loaded], &unstopped()).await;
    assert_eq!(
        link_of(&single_db, EntityKind::Test, single).await.number,
        None,
        "a one-row batch keeps the GitHub and Forgejo per-issue 404 rule"
    );
}

#[tokio::test]
async fn an_unstamped_batch_error_stamps_nothing_and_advances_to_the_next_batch() {
    let db = TestDb::new().await.expect("a test database");
    let first = seed_link(&db, 91).await;
    let second = seed_link(&db, 92).await;
    let third = seed_link(&db, 93).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let loaded = loaded_stub(
        &db,
        BatchStub::new(2, Arc::clone(&calls), |issues| {
            if issues.first().is_some_and(|issue| issue.issue_id == "91") {
                Err(tracker_error(
                    flakeradar::trackers::Verdict::Other,
                    Some(502),
                    true,
                ))
            } else {
                Ok(issues.iter().map(open_outcome).collect())
            }
        }),
    )
    .await;

    let report = sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;

    assert_eq!(report.stopped, None);
    assert!(
        !link_of(&db, EntityKind::Test, first).await.checked(),
        "an unstamped error leaves its batch due"
    );
    assert!(!link_of(&db, EntityKind::Test, second).await.checked());
    assert!(
        link_of(&db, EntityKind::Test, third).await.checked(),
        "the slice still advances past the failed batch"
    );
    assert_eq!(
        *calls.lock().expect("calls lock"),
        vec![
            vec!["91".to_owned(), "92".to_owned()],
            vec!["93".to_owned()],
        ]
    );
}

#[tokio::test]
async fn a_whole_batch_permission_error_stamps_its_rows_and_skips_later_batches() {
    let db = TestDb::new().await.expect("a test database");
    let mut tests = Vec::new();
    for number in [101, 102, 103, 104] {
        tests.push(seed_link(&db, number).await);
    }
    let calls = Arc::new(Mutex::new(Vec::new()));
    let loaded = loaded_stub(
        &db,
        BatchStub::new(2, Arc::clone(&calls), |_issues| {
            Err(tracker_error(
                flakeradar::trackers::Verdict::RepoDenied,
                Some(403),
                false,
            ))
        }),
    )
    .await;

    let report = sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;

    assert_eq!(
        *calls.lock().expect("calls lock"),
        vec![vec!["101".to_owned(), "102".to_owned()]],
        "the denied Destination skips the later rows without a call"
    );
    assert!(report.skipped.contains("acme/app"));
    assert_eq!(report.stopped, None);
    for test in tests {
        let link = link_of(&db, EntityKind::Test, test).await;
        assert!(
            link.checked(),
            "the denied and skipped rows rotate with their links kept"
        );
        assert!(link.number.is_some());
    }
}

#[tokio::test]
async fn a_tiny_budget_runs_one_hundred_row_batch_then_waits_for_the_next_slice() {
    let db = TestDb::new().await.expect("a test database");
    let tracker_id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let project = flakeradar_test_support::make_project()
        .repo("acme/app")
        .project("bulk")
        .create(&db)
        .await;
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO test_cases (project_id, fingerprint, name, last_seen_at, first_seen_at) \
             SELECT {}, md5('batch-' || g), 't' || g, now(), now() FROM generate_series(1, 101) g",
            project.id
        ))
        .await
        .expect("the test rows seed");
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO issue_links (test_case_id, tracker_id, destination, issue_id, key, url, \
             state, filed) \
             SELECT tc.id, {tracker_id}, 'acme/app', (2000 + tc.id)::text, \
             (2000 + tc.id)::text, \
             'https://tracker.example/acme/app/' || (2000 + tc.id)::text, 'open', true \
             FROM test_cases tc WHERE tc.project_id = {}",
            project.id
        ))
        .await
        .expect("the link rows seed");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let loaded = loaded_stub(&db, BatchStub::open(100, Arc::clone(&calls))).await;
    let monotonic: SharedMonotonic = Arc::new(ScriptedMonotonic::new([0.0, 20.0]));
    let settings = gh_settings(&[
        ("FLAKERADAR_SYNC_BUDGET_SECONDS", "20"),
        ("FLAKERADAR_SYNC_BATCH", "200"),
    ]);

    let (report, logged) = CapturedLog::during_call(sync_closed_issues_with_monotonic(
        db.connection(),
        &settings,
        &[loaded],
        &system_clock(),
        &monotonic,
        &unstopped(),
    ))
    .await;

    assert_eq!(report.stopped, None);
    let batches = calls.lock().expect("calls lock").clone();
    assert_eq!(batches.len(), 2);
    assert_eq!(batches.first().map(Vec::len), Some(100));
    assert_eq!(batches.get(1).map(Vec::len), Some(1));
    let spent = lines_with(&logged, "budget");
    assert_eq!(spent.len(), 1, "one slice stopped on the budget: {logged}");
    assert!(
        spent[0].contains("checked=100") && spent[0].contains("left=1"),
        "{logged}"
    );
    let row = db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT count(*) AS value FROM issue_links WHERE checked_at IS NOT NULL",
            Vec::new(),
        ))
        .await
        .expect("the count reads")
        .expect("a count row");
    let checked: i64 = row.try_get("", "value").expect("a count");
    assert_eq!(checked, 101, "the next slice checks the remaining row");
}

#[tokio::test]
async fn a_zero_limit_cannot_stall_the_sync() {
    let db = TestDb::new().await.expect("a test database");
    let first = seed_link(&db, 111).await;
    let second = seed_link(&db, 112).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let loaded = loaded_stub(&db, BatchStub::open(0, Arc::clone(&calls))).await;

    sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;

    assert_eq!(
        *calls.lock().expect("calls lock"),
        vec![vec!["111".to_owned()], vec!["112".to_owned()]]
    );
    assert!(link_of(&db, EntityKind::Test, first).await.checked());
    assert!(link_of(&db, EntityKind::Test, second).await.checked());
}

#[tokio::test]
async fn a_whole_request_gone_keeps_a_batch_of_many_rows() {
    let db = TestDb::new().await.expect("a test database");
    let first = seed_link(&db, 121).await;
    let second = seed_link(&db, 122).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let loaded = loaded_stub(
        &db,
        BatchStub::new(10, Arc::clone(&calls), |_issues| {
            Err(tracker_error(
                flakeradar::trackers::Verdict::Gone,
                Some(410),
                false,
            ))
        }),
    )
    .await;

    sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;

    for (test, number) in [(first, 121), (second, 122)] {
        let link = link_of(&db, EntityKind::Test, test).await;
        assert_eq!(link.number, Some(number));
        assert!(link.checked());
    }
}
