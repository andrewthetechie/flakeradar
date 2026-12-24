//! Shared issue-state batching at Tracker limits, failures and stop rules.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a fixture or assertion failure is the test failing loudly"
)]

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use flakeradar::settings::{Secret, Settings};
use flakeradar::trackers::gitlab::GitLabTracker;
use flakeradar::trackers::http::Http;
use flakeradar::trackers::policy::BatchStop;
use flakeradar::trackers::registry::{LoadedTracker, TrackerState};
use flakeradar::trackers::{
    CloseReason, CreatedIssue, FoundIssue, IssueOutcome, IssueRef, Tracker, TrackerError,
    TrackerLimits, sync_closed_issues_for_clients, sync_closed_issues_with_monotonic,
};
use flakeradar_core::model::EntityKind;
use flakeradar_core::tracker::{IssueState, TrackerKind};
use flakeradar_db::clock::SharedMonotonic;
use flakeradar_test_support::{
    CapturedLog, ScriptedMonotonic, TestDb, ensure_test_default_tracker, link_of, make_project,
    make_tracker, stamp, stamp_link, stamp_note, system_clock,
};
use sea_orm::{ConnectionTrait as _, DbBackend, Statement, Value};
use serde_json::{Value as Json, json};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use crate::support::{flaky_test_in, gh_settings, lines_with, unstopped};

type Reply = dyn Fn(&[IssueRef]) -> Result<Vec<IssueOutcome>, TrackerError> + Send + Sync;

/// One Tracker double whose state reads are scripted and recorded.
struct BatchStub {
    limit: usize,
    calls: Arc<Mutex<Vec<Vec<String>>>>,
    reply: Arc<Reply>,
    block: Option<Arc<Notify>>,
    plan_block: Option<Arc<Notify>>,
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
            plan_block: None,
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

    fn plan_blocked(mut self, started: Arc<Notify>) -> Self {
        self.plan_block = Some(started);
        self
    }
}

impl Tracker for BatchStub {
    fn name(&self) -> &'static str {
        "BatchStub"
    }

    fn kind(&self) -> TrackerKind {
        TrackerKind::Plugin
    }

    fn limits(&self) -> TrackerLimits {
        TrackerLimits {
            title_max_chars: 1000,
            body_max_chars: 1000,
            state_batch: self.limit,
        }
    }

    fn state_read_plan(
        &self,
    ) -> flakeradar::BoxFuture<'_, Result<flakeradar::trackers::StateReadPlan, TrackerError>> {
        Box::pin(async move {
            if let Some(started) = &self.plan_block {
                started.notify_one();
                std::future::pending::<()>().await;
            }
            Ok(flakeradar::trackers::StateReadPlan {
                batch_limit: self.limit.max(1),
                one_destination: false,
            })
        })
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

/// One GitLab client over the default Tracker row pointing at `server`.
async fn loaded_gitlab(db: &TestDb, server: &MockServer) -> LoadedTracker {
    let id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let mut row = flakeradar_db::trackers::tracker_row(db.connection(), id)
        .await
        .expect("the Tracker row reads")
        .expect("the Tracker exists");
    row.kind = TrackerKind::GitLab;
    row.address = server.uri();
    "wontfix".clone_into(&mut row.declined_label);
    let client = GitLabTracker::new(
        row.clone(),
        Secret::new("glpat_batch_token"),
        Http::new().expect("the HTTP client builds"),
    )
    .expect("the GitLab Tracker builds");
    LoadedTracker {
        tracker: row,
        client: Some(Arc::new(client)),
        state: TrackerState::Ready,
    }
}

/// Answers a GitLab list call with one opened issue for every requested iid.
#[derive(Clone)]
struct GitLabListResponder {
    skip: Option<i64>,
}

impl Respond for GitLabListResponder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut items = Vec::new();
        for (key, value) in form_urlencoded::parse(request.url.query().unwrap_or("").as_bytes()) {
            if key == "iids[]"
                && let Ok(iid) = value.parse::<i64>()
                && self.skip != Some(iid)
            {
                items.push(json!({
                    "iid": iid,
                    "state": "opened",
                    "references": {"short": format!("#{iid}")},
                }));
            }
        }
        ResponseTemplate::new(200).set_body_json(Json::Array(items))
    }
}

/// Seeds `count` linked Tests under `destinations`.
async fn seed_bulk_links(db: &TestDb, tracker_id: i32, count: i32, destinations: &[&str]) {
    let project = make_project()
        .repo("acme/app")
        .project("bulk")
        .create(db)
        .await;
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO test_cases (project_id, fingerprint, name, last_seen_at, first_seen_at) \
             SELECT {}, md5('batch-' || g), 't' || g, now(), now() FROM generate_series(1, {count}) g",
            project.id
        ))
        .await
        .expect("the test rows seed");
    let destination = if let [only] = destinations {
        format!("'{only}'")
    } else {
        let list: Vec<String> = destinations.iter().map(|d| format!("'{d}'")).collect();
        format!(
            "(ARRAY[{}])[1 + (tc.id % {})]",
            list.join(","),
            destinations.len()
        )
    };
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO issue_links (test_case_id, tracker_id, destination, issue_id, key, url, \
             state, filed) \
             SELECT tc.id, {tracker_id}, {destination}, (2000 + tc.id)::text, \
             '#' || (2000 + tc.id)::text, \
             'https://kept.example/acme/app/-/issues/' || (2000 + tc.id)::text, 'open', true \
             FROM test_cases tc WHERE tc.project_id = {}",
            project.id
        ))
        .await
        .expect("the link rows seed");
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
    let project = make_project()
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

#[tokio::test]
async fn a_hundred_links_in_one_project_need_one_request_and_in_three_projects_three() {
    for destinations in [&["acme/app"][..], &["acme/a", "acme/b", "acme/c"][..]] {
        let db = TestDb::new().await.expect("a test database");
        let tracker_id = ensure_test_default_tracker(db.connection())
            .await
            .expect("the default Tracker exists");
        seed_bulk_links(&db, tracker_id, 100, destinations).await;
        let server = MockServer::start().await;
        for destination in destinations {
            let encoded = destination.replace('/', "%2F");
            Mock::given(method("GET"))
                .and(path(format!("/api/v4/projects/{encoded}/issues")))
                .respond_with(GitLabListResponder { skip: None })
                .mount(&server)
                .await;
        }
        let loaded = loaded_gitlab(&db, &server).await;
        let report = sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;
        assert_eq!(report.stopped, None);
        let requests = server.received_requests().await.expect("record");
        assert_eq!(
            requests.len(),
            destinations.len(),
            "{destinations:?}: one list request per Destination"
        );
        for destination in destinations {
            let encoded = destination.replace('/', "%2F");
            let expected = format!("/api/v4/projects/{encoded}/issues");
            assert_eq!(
                requests
                    .iter()
                    .filter(|request| request.url.path() == expected)
                    .count(),
                1,
                "{destinations:?}: {expected}"
            );
        }
        let row = db
            .connection()
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                "SELECT count(*) AS value FROM issue_links WHERE checked_at IS NOT NULL".to_owned(),
            ))
            .await
            .expect("the count reads")
            .expect("a count row");
        let checked: i64 = row.try_get("", "value").expect("a count");
        assert_eq!(checked, 100, "{destinations:?}: every link is stamped");
    }
}

#[tokio::test]
async fn a_project_list_error_skips_only_its_destination() {
    let db = TestDb::new().await.expect("a test database");
    let tracker_id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let destinations = ["acme/a", "acme/b", "acme/c"];
    seed_bulk_links(&db, tracker_id, 6, &destinations).await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fa/issues"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({"message": "issues off"})))
        .mount(&server)
        .await;
    for encoded in ["acme%2Fb", "acme%2Fc"] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v4/projects/{encoded}/issues")))
            .respond_with(GitLabListResponder { skip: None })
            .mount(&server)
            .await;
    }
    let loaded = loaded_gitlab(&db, &server).await;
    let report = sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;
    assert_eq!(report.stopped, None);
    assert_eq!(
        report.skipped,
        std::collections::BTreeSet::from(["acme/a".to_owned()]),
        "only the denied Destination is skipped"
    );
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 3, "each Destination gets its own list call");
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT count(*) AS value FROM issue_links WHERE checked_at IS NOT NULL".to_owned(),
        ))
        .await
        .expect("the count reads")
        .expect("a count row");
    let checked: i64 = row.try_get("", "value").expect("a count");
    assert_eq!(checked, 6, "every Destination stamps its rows");
}

#[tokio::test]
async fn a_failed_readability_probe_leaves_only_its_missing_row_due() {
    let db = TestDb::new().await.expect("a test database");
    let tracker_id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    seed_bulk_links(&db, tracker_id, 100, &["acme/app"]).await;
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT min(issue_id::bigint) AS value FROM issue_links".to_owned(),
        ))
        .await
        .expect("the minimum reads")
        .expect("a row");
    let missing: i64 = row
        .try_get::<Option<i64>>("", "value")
        .expect("an issue id")
        .expect("at least one link");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(GitLabListResponder {
            skip: Some(missing),
        })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/api/v4/projects/acme%2Fapp/issues/{missing}"
        )))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "404"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({"message": "broken"})))
        .mount(&server)
        .await;
    let loaded = loaded_gitlab(&db, &server).await;
    let report = sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;
    assert_eq!(report.stopped, None);
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT count(*) AS value FROM issue_links WHERE checked_at IS NOT NULL".to_owned(),
        ))
        .await
        .expect("the count reads")
        .expect("a count row");
    let checked: i64 = row.try_get("", "value").expect("a count");
    assert_eq!(checked, 99, "only the missing row's proof failed");
    let row = db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT checked_at IS NULL AS value FROM issue_links WHERE issue_id = $1",
            [Value::from(missing.to_string())],
        ))
        .await
        .expect("the row reads")
        .expect("the link exists");
    let due: bool = row.try_get("", "value").expect("checked flag");
    assert!(due, "the failed probe leaves its row due");
    assert_eq!(
        server.received_requests().await.expect("record").len(),
        3,
        "list, single proof and probe only"
    );
}

#[tokio::test]
async fn the_budget_is_checked_between_missing_issue_single_reads() {
    let db = TestDb::new().await.expect("a test database");
    let first = seed_link(&db, 11).await;
    let second = seed_link(&db, 12).await;
    let third = seed_link(&db, 13).await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"iid": 11, "state": "opened", "references": {"short": "#11"}},
        ])))
        .mount(&server)
        .await;
    for missing in [12, 13] {
        Mock::given(method("GET"))
            .and(path(format!(
                "/api/v4/projects/acme%2Fapp/issues/{missing}"
            )))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "404"})))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "path_with_namespace": "acme/app",
            "issues_enabled": true,
        })))
        .mount(&server)
        .await;
    let loaded = loaded_gitlab(&db, &server).await;
    let monotonic: SharedMonotonic = Arc::new(ScriptedMonotonic::new([0.0, 20.0]));
    let report = sync_closed_issues_with_monotonic(
        db.connection(),
        &gh_settings(&[("FLAKERADAR_SYNC_BUDGET_SECONDS", "20")]),
        &[loaded],
        &system_clock(),
        &monotonic,
        &unstopped(),
    )
    .await;
    assert_eq!(report.stopped, None);
    let requests = server.received_requests().await.expect("record");
    let paths: Vec<String> = requests
        .iter()
        .map(|request| {
            if request.url.path() == "/api/v4/projects/acme%2Fapp/issues" {
                "list".to_owned()
            } else {
                request.url.path().to_owned()
            }
        })
        .collect();
    assert_eq!(
        paths,
        vec![
            "list".to_owned(),
            "/api/v4/projects/acme%2Fapp/issues/12".to_owned(),
            "/api/v4/projects/acme%2Fapp".to_owned(),
            "/api/v4/projects/acme%2Fapp/issues/13".to_owned(),
            "/api/v4/projects/acme%2Fapp".to_owned(),
        ],
        "the spent budget leaves the second missing row due for the next slice"
    );
    assert!(
        link_of(&db, EntityKind::Test, first).await.checked(),
        "the answered row is stamped"
    );
    assert_eq!(link_of(&db, EntityKind::Test, second).await.number, None);
    assert_eq!(link_of(&db, EntityKind::Test, third).await.number, None);
}

#[tokio::test]
async fn failed_scoped_outcomes_apply_to_their_own_rows() {
    let db = TestDb::new().await.expect("a test database");
    let mut tests = Vec::new();
    for number in [141, 142, 143, 144, 145] {
        tests.push(seed_link(&db, number).await);
    }
    let calls = Arc::new(Mutex::new(Vec::new()));
    let loaded = loaded_stub(
        &db,
        BatchStub::new(10, Arc::clone(&calls), |issues| {
            Ok(issues
                .iter()
                .map(|issue| match issue.issue_id.as_str() {
                    "141" => open_outcome(issue),
                    "142" => IssueOutcome::Failed(tracker_error(
                        flakeradar::trackers::Verdict::RepoDenied,
                        Some(403),
                        false,
                    )),
                    "143" => IssueOutcome::Failed(tracker_error(
                        flakeradar::trackers::Verdict::Other,
                        Some(500),
                        false,
                    )),
                    "145" => IssueOutcome::Failed(tracker_error(
                        flakeradar::trackers::Verdict::Gone,
                        Some(410),
                        false,
                    )),
                    _ => IssueOutcome::Failed(tracker_error(
                        flakeradar::trackers::Verdict::Other,
                        Some(500),
                        true,
                    )),
                })
                .collect())
        }),
    )
    .await;
    let report = sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;
    assert_eq!(report.stopped, None);
    assert_eq!(
        report.skipped,
        std::collections::BTreeSet::from(["acme/app".to_owned()])
    );
    for (index, test) in tests.into_iter().enumerate() {
        let link = link_of(&db, EntityKind::Test, test).await;
        if index == 3 {
            assert!(!link.checked(), "an unstamped failure leaves its row due");
        } else {
            assert!(link.checked(), "row {index} is stamped");
            assert!(link.number.is_some(), "row {index} keeps its link");
        }
    }
}

#[tokio::test]
async fn a_failed_outcome_carrying_a_rate_limit_stops_without_stamping() {
    let db = TestDb::new().await.expect("a test database");
    let test = seed_link(&db, 151).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let loaded = loaded_stub(
        &db,
        BatchStub::new(10, Arc::clone(&calls), |_issues| {
            Ok(vec![IssueOutcome::Failed(tracker_error(
                flakeradar::trackers::Verdict::RateLimited,
                Some(429),
                false,
            ))])
        }),
    )
    .await;
    let report = sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;
    assert_eq!(report.stopped, Some(BatchStop::RateLimited));
    assert!(!link_of(&db, EntityKind::Test, test).await.checked());
}

#[tokio::test]
async fn a_limit_of_one_empty_answer_keeps_and_stamps_without_a_warning() {
    let db = TestDb::new().await.expect("a test database");
    let test = seed_link(&db, 161).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let loaded = loaded_stub(
        &db,
        BatchStub::new(1, Arc::clone(&calls), |_issues| Ok(Vec::new())),
    )
    .await;
    let (report, logged) =
        CapturedLog::during_call(sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped())).await;
    assert_eq!(report.stopped, None);
    let link = link_of(&db, EntityKind::Test, test).await;
    assert!(link.checked(), "the old single-row path stamps the link");
    assert_eq!(link.number, Some(161));
    assert!(
        lines_with(&logged, "invalid_batch_answer").is_empty(),
        "limit 1 keeps the old silent answer: {logged}"
    );
}

#[tokio::test]
async fn more_than_one_hundred_links_in_one_project_need_two_requests() {
    let db = TestDb::new().await.expect("a test database");
    let tracker_id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    seed_bulk_links(&db, tracker_id, 150, &["acme/app"]).await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(GitLabListResponder { skip: None })
        .mount(&server)
        .await;
    let loaded = loaded_gitlab(&db, &server).await;
    let report = sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;
    assert_eq!(report.stopped, None);
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 2, "100 then 50 links need two list calls");
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT count(*) AS value FROM issue_links WHERE checked_at IS NOT NULL".to_owned(),
        ))
        .await
        .expect("the count reads")
        .expect("a count row");
    let checked: i64 = row.try_get("", "value").expect("a count");
    assert_eq!(checked, 150);
}

#[tokio::test]
async fn the_budget_spent_before_a_list_404_still_proves_the_first_issue() {
    let db = TestDb::new().await.expect("a test database");
    let first = seed_link(&db, 21).await;
    let second = seed_link(&db, 22).await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "missing"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/21"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "404"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "path_with_namespace": "acme/app",
            "issues_enabled": false,
        })))
        .mount(&server)
        .await;
    let loaded = loaded_gitlab(&db, &server).await;
    let monotonic: SharedMonotonic = Arc::new(ScriptedMonotonic::new([0.0, 20.0]));
    let report = sync_closed_issues_with_monotonic(
        db.connection(),
        &gh_settings(&[("FLAKERADAR_SYNC_BUDGET_SECONDS", "20")]),
        &[loaded],
        &system_clock(),
        &monotonic,
        &unstopped(),
    )
    .await;
    assert_eq!(report.stopped, None);
    let paths: Vec<String> = server
        .received_requests()
        .await
        .expect("record")
        .iter()
        .map(|request| request.url.path().to_owned())
        .collect();
    assert_eq!(
        paths,
        vec![
            "/api/v4/projects/acme%2Fapp/issues".to_owned(),
            "/api/v4/projects/acme%2Fapp/issues/21".to_owned(),
            "/api/v4/projects/acme%2Fapp".to_owned(),
        ],
        "the first single read and the unreadable project decide all rows"
    );
    assert!(link_of(&db, EntityKind::Test, first).await.checked());
    assert!(link_of(&db, EntityKind::Test, second).await.checked());
}

#[tokio::test]
async fn a_spent_budget_still_reads_and_probes_the_first_missing_issue() {
    let db = TestDb::new().await.expect("a test database");
    let first = seed_link(&db, 31).await;
    let second = seed_link(&db, 32).await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"iid": 31, "state": "opened", "references": {"short": "#31"}},
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/32"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "404"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "path_with_namespace": "acme/app",
            "issues_enabled": true,
        })))
        .mount(&server)
        .await;
    let loaded = loaded_gitlab(&db, &server).await;
    let monotonic: SharedMonotonic = Arc::new(ScriptedMonotonic::new([0.0, 20.0]));
    let report = sync_closed_issues_with_monotonic(
        db.connection(),
        &gh_settings(&[("FLAKERADAR_SYNC_BUDGET_SECONDS", "20")]),
        &[loaded],
        &system_clock(),
        &monotonic,
        &unstopped(),
    )
    .await;
    assert_eq!(report.stopped, None);
    let paths: Vec<String> = server
        .received_requests()
        .await
        .expect("record")
        .iter()
        .map(|request| request.url.path().to_owned())
        .collect();
    assert_eq!(
        paths,
        vec![
            "/api/v4/projects/acme%2Fapp/issues".to_owned(),
            "/api/v4/projects/acme%2Fapp/issues/32".to_owned(),
            "/api/v4/projects/acme%2Fapp".to_owned(),
        ],
        "the spent budget cannot skip the first single read or its probe"
    );
    assert!(link_of(&db, EntityKind::Test, first).await.checked());
    assert_eq!(link_of(&db, EntityKind::Test, second).await.number, None);
}

#[tokio::test]
async fn a_cancel_during_the_read_plan_stops_before_any_row() {
    let db = TestDb::new().await.expect("a test database");
    let test = seed_link(&db, 171).await;
    let started = Arc::new(Notify::new());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let loaded = loaded_stub(
        &db,
        BatchStub::open(10, Arc::clone(&calls)).plan_blocked(Arc::clone(&started)),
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
    assert!(calls.lock().expect("calls lock").is_empty());
    assert!(!link_of(&db, EntityKind::Test, test).await.checked());
}

#[derive(Debug)]
struct TickingMonotonic(AtomicU32);

impl flakeradar_db::clock::MonotonicClock for TickingMonotonic {
    fn now(&self) -> f64 {
        f64::from(self.0.fetch_add(1, Ordering::SeqCst))
    }
}

#[derive(Clone)]
struct LimitedResponder {
    count: Arc<AtomicUsize>,
    limit: usize,
    response: ResponseTemplate,
}

impl Respond for LimitedResponder {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        let seen = self.count.fetch_add(1, Ordering::SeqCst) + 1;
        if seen > self.limit {
            ResponseTemplate::new(500)
                .set_body_json(json!({"message": "test request limit reached"}))
        } else {
            self.response.clone()
        }
    }
}

async fn seed_link_in(db: &TestDb, repo: &str, number: i32) -> i32 {
    let test = flaky_test_in(db, repo, &format!("p{number}"), &format!("t{number}")).await;
    stamp_link(db, EntityKind::Test, test, stamp().number(number)).await;
    test
}

#[tokio::test]
async fn an_all_unavailable_batch_is_not_sent_again_in_the_same_pass() {
    let db = TestDb::new().await.expect("a test database");
    let first = seed_link(&db, 181).await;
    let second = seed_link(&db, 182).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let attempts = Arc::new(AtomicUsize::new(0));
    let limit = Arc::clone(&attempts);
    let loaded = loaded_stub(
        &db,
        BatchStub::new(10, Arc::clone(&calls), move |issues| {
            let seen = limit.fetch_add(1, Ordering::SeqCst) + 1;
            if seen > 3 {
                return Err(tracker_error(
                    flakeradar::trackers::Verdict::Unreachable,
                    None,
                    false,
                ));
            }
            Ok(issues.iter().map(|_| IssueOutcome::Unavailable).collect())
        }),
    )
    .await;

    let report = sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;

    assert_eq!(report.stopped, None);
    assert_eq!(
        *calls.lock().expect("calls lock"),
        vec![vec!["181".to_owned(), "182".to_owned()]],
        "the same all-unavailable batch is sent once per pass"
    );
    assert!(!link_of(&db, EntityKind::Test, first).await.checked());
    assert!(!link_of(&db, EntityKind::Test, second).await.checked());
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test seeds two Trackers and runs the bounded convergence loop"
)]
async fn a_tiny_budget_with_all_missing_issues_is_bounded_and_converges() {
    let db = TestDb::new().await.expect("a test database");
    let tracker_id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    seed_bulk_links(&db, tracker_id, 100, &["acme/app"]).await;
    let other_tracker = make_tracker()
        .name("Other")
        .kind("gitlab")
        .address("https://other.example")
        .is_default(false)
        .create(&db)
        .await;
    let other_test = flaky_test_in(&db, "other/app", "other", "t").await;
    stamp_link(&db, EntityKind::Test, other_test, stamp().number(900)).await;
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE issue_links SET tracker_id = $1, destination = 'other/app', \
             issue_id = '900', key = '900' WHERE test_case_id = $2",
            [Value::from(other_tracker.id), Value::from(other_test)],
        ))
        .await
        .expect("the second Tracker link updates");
    let other_calls = Arc::new(Mutex::new(Vec::new()));
    let other_row = flakeradar_db::trackers::tracker_row(db.connection(), other_tracker.id)
        .await
        .expect("the row reads")
        .expect("the Tracker exists");
    let loaded_other = LoadedTracker {
        tracker: other_row,
        client: Some(Arc::new(BatchStub::open(10, Arc::clone(&other_calls)))),
        state: TrackerState::Ready,
    };
    let server = MockServer::start().await;
    let requests = Arc::new(AtomicUsize::new(0));
    let limit = 350;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(LimitedResponder {
            count: Arc::clone(&requests),
            limit,
            response: ResponseTemplate::new(200).set_body_json(json!([])),
        })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/api/v4/projects/acme%2Fapp/issues/[0-9]+$"))
        .respond_with(LimitedResponder {
            count: Arc::clone(&requests),
            limit,
            response: ResponseTemplate::new(404).set_body_json(json!({"message": "404"})),
        })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp"))
        .respond_with(LimitedResponder {
            count: Arc::clone(&requests),
            limit,
            response: ResponseTemplate::new(200).set_body_json(json!({
                "path_with_namespace": "acme/app",
                "issues_access_level": "enabled",
            })),
        })
        .mount(&server)
        .await;
    let loaded_gitlab = loaded_gitlab(&db, &server).await;
    let loaded = vec![loaded_gitlab, loaded_other];
    let monotonic: SharedMonotonic = Arc::new(TickingMonotonic(AtomicU32::new(0)));
    let settings = gh_settings(&[("FLAKERADAR_SYNC_BUDGET_SECONDS", "0.001")]);

    let report = sync_closed_issues_with_monotonic(
        db.connection(),
        &settings,
        &loaded,
        &system_clock(),
        &monotonic,
        &unstopped(),
    )
    .await;
    assert_eq!(report.stopped, None, "the first pass returns");
    assert_eq!(
        *other_calls.lock().expect("calls lock"),
        vec![vec!["900".to_owned()]],
        "the other Tracker gets its pass"
    );
    assert!(
        link_of(&db, EntityKind::Test, other_test).await.checked(),
        "the other Tracker link is checked"
    );
    for _ in 1..60 {
        let report = sync_closed_issues_with_monotonic(
            db.connection(),
            &settings,
            &loaded,
            &system_clock(),
            &monotonic,
            &unstopped(),
        )
        .await;
        assert_eq!(report.stopped, None);
    }
    let made = requests.load(Ordering::SeqCst);
    assert!(made <= limit, "{made} requests exceeded the {limit} bound");
    let row = db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT count(*) AS value FROM issue_links WHERE tracker_id = $1",
            [Value::from(tracker_id)],
        ))
        .await
        .expect("the count reads")
        .expect("a count row");
    let left: i64 = row.try_get("", "value").expect("a count");
    assert_eq!(
        left, 0,
        "all 100 missing issues are decided after enough passes"
    );
}

#[tokio::test]
async fn a_deleted_issue_in_a_renamed_project_rearms_via_the_same_origin_redirect() {
    let db = TestDb::new().await.expect("a test database");
    let first = seed_link_in(&db, "acme/old", 41).await;
    let second = seed_link_in(&db, "acme/old", 42).await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fold/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    for missing in [41, 42] {
        Mock::given(method("GET"))
            .and(path(format!(
                "/api/v4/projects/acme%2Fold/issues/{missing}"
            )))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "404"})))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fold"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", "/api/v4/projects/acme%2Fnew"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fnew"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 8,
            "path_with_namespace": "acme/new",
            "issues_access_level": "enabled",
        })))
        .mount(&server)
        .await;
    let loaded = loaded_gitlab(&db, &server).await;

    let report = sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;

    assert_eq!(report.stopped, None);
    assert_eq!(
        server.received_requests().await.expect("record").len(),
        5,
        "one list, two single reads and one two-hop project probe"
    );
    assert_eq!(link_of(&db, EntityKind::Test, first).await.number, None);
    assert_eq!(link_of(&db, EntityKind::Test, second).await.number, None);
}

#[tokio::test]
async fn a_project_identity_mismatch_keeps_the_rows_without_marking_the_destination() {
    let db = TestDb::new().await.expect("a test database");
    let tracker_id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    seed_bulk_links(&db, tracker_id, 150, &["acme/app"]).await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/api/v4/projects/acme%2Fapp/issues/[0-9]+$"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "404"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 9,
            "path_with_namespace": "other/app",
            "issues_access_level": "enabled",
        })))
        .mount(&server)
        .await;
    let loaded = loaded_gitlab(&db, &server).await;

    let report = sync_with(&db, &gh_settings(&[]), &[loaded], &unstopped()).await;

    assert_eq!(report.stopped, None);
    let requests = server.received_requests().await.expect("record");
    let lists = requests
        .iter()
        .filter(|request| request.url.path() == "/api/v4/projects/acme%2Fapp/issues")
        .count();
    let singles = requests
        .iter()
        .filter(|request| {
            request
                .url
                .path()
                .starts_with("/api/v4/projects/acme%2Fapp/issues/")
        })
        .count();
    let projects = requests
        .iter()
        .filter(|request| request.url.path() == "/api/v4/projects/acme%2Fapp")
        .count();
    assert_eq!(
        (lists, singles, projects),
        (2, 150, 2),
        "the mismatch does not mark the Destination unreadable and skips later reads"
    );
    let row = db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT count(*) AS value FROM issue_links \
             WHERE tracker_id = $1 AND checked_at IS NOT NULL AND state = 'open'",
            [Value::from(tracker_id)],
        ))
        .await
        .expect("the count reads")
        .expect("a count row");
    let checked: i64 = row.try_get("", "value").expect("a count");
    assert_eq!(checked, 150, "every row is kept and stamped");
    let tracker = flakeradar_db::trackers::tracker_row(db.connection(), tracker_id)
        .await
        .expect("the row reads")
        .expect("the Tracker exists");
    assert_eq!(
        tracker.last_error.as_deref(),
        Some("GitLab project answer does not identify acme/app")
    );
}
