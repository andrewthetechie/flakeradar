//! The fixtures the GitHub tests share: settings, a client, a stub and its answers.

// Rust guideline compliant 2026-07-21

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use flakeradar::settings::Settings;
use flakeradar::trackers::BatchReport;
use flakeradar::trackers::credential::{self, TrackerToken};
use flakeradar::trackers::filing::file_for_clients;
use flakeradar::trackers::hook::on_report_processed_with;
use flakeradar::trackers::http::Http;
use flakeradar::trackers::notes::note_fixed_for_clients;
use flakeradar::trackers::registry::{self, LoadedTracker};
use flakeradar::trackers::sync::{
    close_issues_for_client, sync_closed_issues_for_clients,
    sync_closed_issues_with_monotonic as sync_closed_issues_with_monotonic_for_clients,
};
use flakeradar::trackers::{IssueRef, RemovalReport};
use flakeradar_core::{model::EntityKind, model::ReportStatus};
use flakeradar_db::clock::{SharedClock, SharedMonotonic};
use flakeradar_db::processing::ProcessOutcome;
pub(crate) use flakeradar_test_support::{
    CapturedLog, IssueLink as Link, clear_note, link_of, link_table, stamp, stamp_link, stamp_note,
};
use flakeradar_test_support::{
    TestDb, block_on_db, make_execution, make_job, make_job_execution, make_pipeline, make_project,
    make_run, make_test_case, system_clock,
};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement, Value};
use serde_json::Value as Json;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

/// The GitHub token every request presents, which no log line may carry.
pub(crate) const TOKEN: &str = "ghs_testtoken";

/// The settings a filing test runs with.
pub(crate) fn gh_settings(pairs: &[(&str, &str)]) -> Settings {
    let mut values = vec![
        (
            "FLAKERADAR_ENCRYPTION_KEY",
            flakeradar_test_support::TEST_KEY,
        ),
        ("FLAKERADAR_ISSUE_MIN_SCORE", "0.3"),
    ];
    values.extend_from_slice(pairs);
    let map = values
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
    Settings::from_map(&map).expect("the test's settings are valid")
}

/// A stop signal that never fires, so a batch runs to its end.
pub(crate) fn unstopped() -> CancellationToken {
    CancellationToken::new()
}

/// The base URL of the stub server.
pub(crate) fn api(server: &MockServer) -> String {
    server.uri()
}

/// One full, documented GitHub answer body from `tests/fixtures/github`.
pub(crate) fn github_fixture(name: &str) -> String {
    match name {
        "create_issue.json" => include_str!("../fixtures/github/create_issue.json").to_owned(),
        "get_issue.json" => include_str!("../fixtures/github/get_issue.json").to_owned(),
        "get_repo.json" => include_str!("../fixtures/github/get_repo.json").to_owned(),
        "get_authenticated_user.json" => {
            include_str!("../fixtures/github/get_authenticated_user.json").to_owned()
        }
        other => panic!("unknown GitHub fixture {other}"),
    }
}

/// Points the default Tracker at `base`, stores `token`, and loads the registry.
pub(crate) async fn trackers_for_with_token(
    db: &impl ConnectionTrait,
    settings: &Settings,
    base: &str,
    token: Option<&str>,
) -> Vec<LoadedTracker> {
    let id = flakeradar_test_support::ensure_test_default_tracker(db)
        .await
        .expect("the default Tracker exists");
    let _ = flakeradar_db::trackers::update_tracker(
        db,
        id,
        &flakeradar_db::trackers::TrackerPatch {
            address: Some(base.trim_end_matches('/').to_owned()),
            ..flakeradar_db::trackers::TrackerPatch::default()
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the Tracker updates")
    .expect("the Tracker exists");
    match token {
        None | Some("") => {
            db.execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE trackers SET credential_key_id = NULL, credential_nonce = NULL, \
                 credential_ciphertext = NULL WHERE id = $1",
                [Value::from(id)],
            ))
            .await
            .expect("the credential clears");
        }
        Some(token) => {
            let key = settings
                .totp_keys
                .current
                .as_ref()
                .expect("the test settings have an encryption key");
            let sealed =
                credential::seal(key, id, &TrackerToken::new(token)).expect("the token seals");
            flakeradar_db::trackers::replace_tracker_credential(
                db,
                id,
                &sealed,
                flakeradar_test_support::FIXTURE_INSTANT,
            )
            .await
            .expect("the credential stores");
        }
    }
    let http = Http::new().expect("the HTTP client builds");
    registry::load(db, &settings.totp_keys, &http)
        .await
        .expect("the registry loads")
}

/// Files one batch through the real Tracker registry and shared filing path.
#[expect(
    clippy::too_many_arguments,
    reason = "the test scenarios pass the token, clock and stop signal explicitly"
)]
pub(crate) async fn file_for_with_token(
    db: &DatabaseConnection,
    kind: EntityKind,
    ids: &[i32],
    settings: &Settings,
    base: &str,
    token: Option<&str>,
    clock: &SharedClock,
    stop: &CancellationToken,
) -> BatchReport {
    let loaded = trackers_for_with_token(db, settings, base, token).await;
    file_for_clients(db, kind, ids, settings, &loaded, clock, stop).await
}

/// Files one batch through the real Tracker registry and shared filing path.
pub(crate) async fn file_for(
    db: &DatabaseConnection,
    kind: EntityKind,
    ids: &[i32],
    settings: &Settings,
    base: &str,
    clock: &SharedClock,
    stop: &CancellationToken,
) -> BatchReport {
    file_for_with_token(db, kind, ids, settings, base, Some(TOKEN), clock, stop).await
}

/// Records fixed notes through the real Tracker registry and shared path.
#[expect(
    clippy::too_many_arguments,
    reason = "the test scenarios pass the token, clock and stop signal explicitly"
)]
pub(crate) async fn note_fixed_for_with_token(
    db: &DatabaseConnection,
    kind: EntityKind,
    ids: &[i32],
    settings: &Settings,
    base: &str,
    token: Option<&str>,
    clock: &SharedClock,
    stop: &CancellationToken,
) -> BatchReport {
    let loaded = trackers_for_with_token(db, settings, base, token).await;
    note_fixed_for_clients(db, kind, ids, settings, &loaded, clock, stop).await
}

/// Records fixed notes through the real Tracker registry and shared path.
pub(crate) async fn note_fixed_for(
    db: &DatabaseConnection,
    kind: EntityKind,
    ids: &[i32],
    settings: &Settings,
    base: &str,
    clock: &SharedClock,
    stop: &CancellationToken,
) -> BatchReport {
    note_fixed_for_with_token(db, kind, ids, settings, base, Some(TOKEN), clock, stop).await
}

/// Syncs closed issues through the real Tracker registry and shared path.
pub(crate) async fn sync_closed_issues_with_token(
    db: &DatabaseConnection,
    settings: &Settings,
    base: &str,
    token: Option<&str>,
    clock: &SharedClock,
    stop: &CancellationToken,
) -> BatchReport {
    let loaded = trackers_for_with_token(db, settings, base, token).await;
    sync_closed_issues_for_clients(db, settings, &loaded, clock, stop).await
}

/// Syncs closed issues through the real Tracker registry and shared path.
pub(crate) async fn sync_closed_issues(
    db: &DatabaseConnection,
    settings: &Settings,
    base: &str,
    clock: &SharedClock,
    stop: &CancellationToken,
) -> BatchReport {
    sync_closed_issues_with_token(db, settings, base, Some(TOKEN), clock, stop).await
}

/// Syncs closed issues with the budget read from `monotonic`.
pub(crate) async fn sync_closed_issues_with_monotonic(
    db: &DatabaseConnection,
    settings: &Settings,
    base: &str,
    clock: &SharedClock,
    monotonic: &SharedMonotonic,
    stop: &CancellationToken,
) -> BatchReport {
    let loaded = trackers_for_with_token(db, settings, base, Some(TOKEN)).await;
    sync_closed_issues_with_monotonic_for_clients(db, settings, &loaded, clock, monotonic, stop)
        .await
}

/// Runs the post-Report hook through the real Tracker registry.
pub(crate) async fn on_report_processed(
    db: &DatabaseConnection,
    outcome: &ProcessOutcome,
    settings: &Settings,
    base: &str,
    clock: &SharedClock,
    stop: &CancellationToken,
) {
    let loaded = trackers_for_with_token(db, settings, base, Some(TOKEN)).await;
    on_report_processed_with(db, outcome, settings, &loaded, clock, stop).await;
}

/// Closes issues after an admin delete through a Tracker loaded from the database.
pub(crate) async fn close_issues_after_removal_with_token(
    db: &DatabaseConnection,
    settings: &Settings,
    base: &str,
    token: Option<&str>,
    repo: &str,
    numbers: &[i32],
) -> RemovalReport {
    let loaded = trackers_for_with_token(db, settings, base, token).await;
    let Some(client) = loaded.iter().find_map(LoadedTracker::ready) else {
        return RemovalReport::default();
    };
    let issues: Vec<IssueRef> = numbers
        .iter()
        .map(|number| IssueRef {
            tracker_id: 0,
            destination: repo.to_owned(),
            issue_id: number.to_string(),
            key: number.to_string(),
            url: String::new(),
        })
        .collect();
    close_issues_for_client(client, repo, &issues).await
}

/// Closes issues after an admin delete through a Tracker loaded from the database.
pub(crate) async fn close_issues_after_removal(
    db: &DatabaseConnection,
    settings: &Settings,
    base: &str,
    repo: &str,
    numbers: &[i32],
) -> RemovalReport {
    close_issues_after_removal_with_token(db, settings, base, Some(TOKEN), repo, numbers).await
}

/// The settings a fixed-note test runs with.
pub(crate) fn fixed_settings(pairs: &[(&str, &str)]) -> Settings {
    let mut values = vec![
        (
            "FLAKERADAR_ENCRYPTION_KEY",
            flakeradar_test_support::TEST_KEY,
        ),
        ("FLAKERADAR_FIXED_STREAK", "3"),
    ];
    values.extend_from_slice(pairs);
    let map = values
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
    Settings::from_map(&map).expect("the test's settings are valid")
}

/// The identity of one seeded flaky Test.
///
/// The filing body carries every part of it — the `root` as the Location's
/// directory, and the `suite`, `classname` and `name` as the Test and the
/// fingerprint line a reader copies — so a fixture that changes one changes what
/// an issue body says. The fingerprint is never part of the fixture: it is the
/// digest of the identity, which is what the builder stores and the read layer
/// serves.
#[derive(Debug)]
pub(crate) struct FlakyTest<'a> {
    /// The Repo name, such as `owner/name` or `group/subgroup/name`, the Test belongs to.
    pub repo: &'a str,
    /// The Project the Test lives in.
    pub project: &'a str,
    /// The Project's directory, or `None` for the Repo root.
    pub root: Option<&'a str>,
    /// The suite half of the Test's identity.
    pub suite: &'a str,
    /// The classname half of the Test's identity.
    pub classname: &'a str,
    /// The Test's name.
    pub name: &'a str,
}

/// One flaky Test with `identity`, and one failing Execution it can show.
async fn seed_flaky_test(db: &TestDb, identity: FlakyTest<'_>) -> i32 {
    let _ = flakeradar_test_support::ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let mut project = make_project()
        .repo(identity.repo)
        .project(identity.project)
        .forge("github", "https://github.com");
    if let Some(root) = identity.root {
        project = project.root(root);
    }
    let project = project.create(db).await;
    let test = make_test_case(&project)
        .name(identity.name)
        .classname(identity.classname)
        .suite(identity.suite)
        .flakiness_score(0.5)
        .confirmed_flake_count(2)
        .file("tests/test_cart.py")
        .line(12)
        .create(db)
        .await;
    let run = make_run(&project)
        .commit_sha("abcdef1234567890")
        .branch("main")
        .create(db)
        .await;
    make_execution(&test, &run)
        .status("failed")
        .message("AssertionError: expected 3")
        .details("Traceback (most recent call last):\n  ...")
        .create(db)
        .await;
    test.id
}

/// One flaky Test in `acme/app`'s `backend` Project, with one failing Execution.
pub(crate) async fn flaky_test(db: &TestDb) -> i32 {
    seed_flaky_test(
        db,
        FlakyTest {
            repo: "acme/app",
            project: "backend",
            root: Some("backend"),
            suite: "unit",
            classname: "tests.test_cart",
            name: "test_total",
        },
    )
    .await
}

/// One flaky Test named `name` in `repo`/`project`, with one failing Execution.
pub(crate) async fn flaky_test_in(db: &TestDb, repo: &str, project: &str, name: &str) -> i32 {
    seed_flaky_test(
        db,
        FlakyTest {
            repo,
            project,
            root: None,
            suite: "unit",
            classname: &format!("tests.test_{name}"),
            name,
        },
    )
    .await
}

/// One flaky github-provider Job in `acme/app`.
pub(crate) async fn flaky_job(db: &TestDb) -> i32 {
    let _ = flakeradar_test_support::ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let pipeline = make_pipeline()
        .repo("acme/app")
        .provider("github")
        .create(db)
        .await;
    let job = make_job(&pipeline)
        .name("unit")
        .flakiness_score(0.5)
        .confirmed_flake_count(1)
        .create(db)
        .await;
    make_job_execution(&job).status("failed").create(db).await;
    job.id
}

/// Mounts the create-issue endpoint with `answer`.
pub(crate) async fn mount_create(server: &MockServer, answer: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues"))
        .respond_with(answer)
        .mount(server)
        .await;
}

/// A processed Report outcome for `tests` and `jobs`.
pub(crate) fn processed(tests: &[i32], jobs: &[i32]) -> ProcessOutcome {
    ProcessOutcome {
        report_id: 1,
        status: ReportStatus::Processed,
        run_id: Some(1),
        counts: None,
        touched_test_ids: tests.to_vec(),
        error: None,
        touched_job_ids: jobs.to_vec(),
        tier_changes: Vec::new(),
        retry_count: 0,
        trace: None,
        repo: None,
        project: None,
    }
}

/// Mounts the issue-state read of `acme/app` issue 12 with `answer`.
pub(crate) async fn mount_state(server: &MockServer, answer: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path("/repos/acme/app/issues/12"))
        .respond_with(answer)
        .mount(server)
        .await;
}

/// The issue body the fixture input must produce, line for line.
///
/// The input is a `<failure message="boom older">` with details, then a bare
/// `<failure/>` on the next commit, then a pass on that same commit. The newest
/// failing row carries no text, so the sample comes from the older one.
pub(crate) const RECORDED_BODY: &str = "FlakeRadar detected a flaky test: `tests.test_cart::test_total`

- **Repo / project:** `acme/app` / `backend`
- **Location:** `backend/tests/test_cart.py` line 12
- **Permalink (last failing commit):** <https://github.com/acme/app/blob/s2/backend/tests/test_cart.py#L12>
- **Flakiness score:** 0.50 (filed at ≥ 0.30)
- **Proven flakes (same commit failed *and* passed):** 2
- **Suite / classname:** `unit` / `tests.test_cart`
- **Last failing commit:** `s2` on branch `main`

FlakeRadar flags this test because it reports nondeterministic results (a failure gives way to a
pass on identical code). To reproduce it locally:

```
pytest backend/tests/test_cart.py::test_total
```

Then look in the traceback below for a shared resource the test depends on: timing, execution
order, shared/global state, or the network. Re-run the test several times to confirm.

### Last 10 executions

| Status | Commit | Branch | When (UTC) |
|---|---|---|---|
| passed | `s2` | main | 2026-03-04 05:23 |
| failed | `s2` | main | 2026-03-04 05:22 |
| failed | `s1` | main | 2026-03-04 05:11 |

### Sample failure

```
older details
```

_Fingerprint: `25cdd150e8f4335ddfb17485d80e2defa6b56643`_";

/// One flaky github-provider Job named `name` in `repo`, under `pipeline`.
pub(crate) async fn flaky_job_in(db: &TestDb, repo: &str, pipeline: &str, name: &str) -> i32 {
    let _ = flakeradar_test_support::ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let pipeline = make_pipeline()
        .repo(repo)
        .provider("github")
        .name(pipeline)
        .create(db)
        .await;
    let job = make_job(&pipeline)
        .name(name)
        .flakiness_score(0.5)
        .confirmed_flake_count(1)
        .create(db)
        .await;
    make_job_execution(&job)
        .status("failed")
        .ci_job_id(name)
        .create(db)
        .await;
    job.id
}

/// The lines of `logged` that carry `needle`.
pub(crate) fn lines_with<'a>(logged: &'a str, needle: &str) -> Vec<&'a str> {
    logged
        .lines()
        .filter(|line| line.contains(needle))
        .collect()
}

/// The paths a stub server was asked for, in order.
pub(crate) async fn requested_paths(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("the stub records requests")
        .iter()
        .map(|request| request.url.path().to_owned())
        .collect()
}

/// A failing Test uploaded by the same job attempt, so the Job's failure is explained.
pub(crate) async fn explain_job_execution(db: &TestDb, ci_job_id: &str) {
    let project = make_project()
        .repo("acme/app")
        .project(&format!("explained-{ci_job_id}"))
        .create(db)
        .await;
    let test = make_test_case(&project)
        .name(&format!("t-{ci_job_id}"))
        .flakiness_score(0.0)
        .confirmed_flake_count(0)
        .create(db)
        .await;
    let run = make_run(&project)
        .commit_sha("s")
        .ci_job_id(ci_job_id)
        .create(db)
        .await;
    make_execution(&test, &run)
        .status("failed")
        .create(db)
        .await;
}

/// Stamps one Job's link columns, as an earlier pass would have.
/// Whether one Job's link carries a check stamp.
/// Mounts `GET /repos/{repo}/issues/{number}` answering `answer`.
pub(crate) async fn mount_issue(
    server: &MockServer,
    repo: &str,
    number: i32,
    answer: ResponseTemplate,
) {
    Mock::given(method("GET"))
        .and(path(format!("/repos/{repo}/issues/{number}")))
        .respond_with(answer)
        .mount(server)
        .await;
}

/// Mounts `GET /repos/{repo}` with `body`.
pub(crate) async fn mount_repo(server: &MockServer, repo: &str, body: Json) {
    Mock::given(method("GET"))
        .and(path(format!("/repos/{repo}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

/// Mounts a comment `POST` and a close `PATCH` for one issue.
pub(crate) async fn mount_close(server: &MockServer, number: i32, status: u16, is_patch: bool) {
    let matcher = if is_patch {
        method("PATCH")
    } else {
        method("POST")
    };
    let route = if is_patch {
        format!("/repos/acme/app/issues/{number}")
    } else {
        format!("/repos/acme/app/issues/{number}/comments")
    };
    Mock::given(matcher)
        .and(path(route))
        .respond_with(ResponseTemplate::new(status))
        .mount(server)
        .await;
}

/// A complete `201 Created` answer with a nine-byte JSON body.
pub(crate) const CREATED: &str = "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\n\
                      Content-Length: 9\r\nConnection: close\r\n\r\n{\"id\": 1}";

/// The same answer whose body dies after three of the nine bytes it promised.
pub(crate) const TRUNCATED: &str = "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\n\
                         Content-Length: 9\r\nConnection: close\r\n\r\n{\"i";

/// A loopback endpoint that answers its first request and hangs up on the rest.
///
/// `wiremock` always finishes a response, so the two transport failures that
/// follow a status line — a body that dies mid-flight, and a connection that
/// dies between two calls — need a real socket.
pub(crate) struct Loopback {
    /// The base URL to hand [`Api::new`].
    pub(crate) base: String,
    /// How many connections the endpoint accepted.
    connections: Arc<AtomicUsize>,
    /// The task serving the socket, aborted when the test ends.
    task: tokio::task::JoinHandle<()>,
}

impl Loopback {
    /// Starts an endpoint that answers its first request with `first`.
    ///
    /// Every later connection is accepted and closed without an answer at all.
    pub(crate) async fn answering(first: String) -> Self {
        Self::start(Some(first)).await
    }

    /// Starts an endpoint that hangs up on every connection it accepts.
    pub(crate) async fn dropping() -> Self {
        Self::start(None).await
    }

    /// Starts an endpoint that answers its first request with `first`, if there is
    /// one, and hangs up on every later connection.
    pub(crate) async fn start(first: Option<String>) -> Self {
        use tokio::io::AsyncWriteExt as _;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port");
        let base = format!(
            "http://{}",
            listener.local_addr().expect("the bound address")
        );
        let connections = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&connections);
        let task = tokio::spawn(async move {
            let mut first = first;
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                counter.fetch_add(1, Ordering::SeqCst);
                read_request(&mut socket).await;
                if let Some(answer) = first.take() {
                    let _ = socket.write_all(answer.as_bytes()).await;
                }
                let _ = socket.shutdown().await;
            }
        });
        Self {
            base,
            connections,
            task,
        }
    }

    /// How many connections the endpoint accepted.
    pub(crate) fn accepted(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Reads one request off `socket`, head and body, so the answer cannot race it.
pub(crate) async fn read_request(socket: &mut tokio::net::TcpStream) {
    use tokio::io::AsyncReadExt as _;

    let mut buffer = [0_u8; 4096];
    let mut received = Vec::new();
    loop {
        let read = match socket.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        if let Some(chunk) = buffer.get(..read) {
            received.extend_from_slice(chunk);
        }
        let text = String::from_utf8_lossy(&received).to_lowercase();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let expected = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if body.len() >= expected {
                return;
            }
        }
    }
}

/// A stub answer that reports its request as arrived and waits to be released.
///
/// Holding a GitHub call open this way keeps "while a call is in flight"
/// deterministic: no part of the test waits on elapsed time.
pub(crate) struct Held {
    arrived: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    released: std::sync::atomic::AtomicBool,
    answer: Json,
}

impl Held {
    /// A gate whose first request is reported on `arrived` and held until released.
    pub(crate) fn new(
        arrived: tokio::sync::oneshot::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
        answer: Json,
    ) -> Self {
        Self {
            arrived: std::sync::Mutex::new(Some(arrived)),
            release: std::sync::Mutex::new(release),
            released: std::sync::atomic::AtomicBool::new(false),
            answer,
        }
    }
}

impl wiremock::Respond for Held {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        let arrived = self
            .arrived
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(arrived) = arrived {
            let _ = arrived.send(());
        }
        if !self.released.load(Ordering::SeqCst) {
            let _ = self
                .release
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .recv_timeout(std::time::Duration::from_secs(30));
            self.released.store(true, Ordering::SeqCst);
        }
        ResponseTemplate::new(200).set_body_json(self.answer.clone())
    }
}

/// Sets one Test's or Job's Clean streak.
pub(crate) async fn set_clean_streak(db: &TestDb, table: &str, id: i32, streak: i32) {
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!("UPDATE {table} SET clean_streak = $2 WHERE id = $1"),
            [Value::from(id), Value::from(streak)],
        ))
        .await
        .expect("the streak writes");
}

/// Whether one Test or Job carries the fixed-note stamp.
pub(crate) async fn noted(db: &TestDb, table: &str, id: i32) -> bool {
    let column = if table == "test_cases" {
        "test_case_id"
    } else {
        "job_id"
    };
    let row = db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!(
                "SELECT EXISTS (SELECT 1 FROM issue_links WHERE {column} = $1                  AND fixed_noted_at IS NOT NULL) AS noted"
            ),
            [Value::from(id)],
        ))
        .await
        .expect("the row reads")
        .expect("the row exists");
    row.try_get("", "noted").expect("noted")
}

/// Mounts the comment endpoint of issue `number`.
pub(crate) async fn mount_comment(
    server: &MockServer,
    repo: &str,
    number: i32,
    answer: ResponseTemplate,
) {
    Mock::given(method("POST"))
        .and(path(format!("/repos/{repo}/issues/{number}/comments")))
        .respond_with(answer)
        .mount(server)
        .await;
}

/// Mounts the close endpoint of issue `number`.
pub(crate) async fn mount_patch(
    server: &MockServer,
    repo: &str,
    number: i32,
    answer: ResponseTemplate,
) {
    Mock::given(method("PATCH"))
        .and(path(format!("/repos/{repo}/issues/{number}")))
        .respond_with(answer)
        .mount(server)
        .await;
}

/// Runs one statement on the test's database from inside a stub's synchronous answer.
///
/// The fixed-note step POSTs the comment and stamps the row afterwards, so the
/// only place a concurrent admin delete or rescore can commit is while the
/// request is in flight. `Respond::respond` runs on the stub's own runtime, so
/// the statement goes through [`block_on_db`] on a connection of its own rather
/// than through the test's pool, which may hold no idle connection by then.
pub(crate) fn stage_mid_request(url: &str, sql: String) {
    block_on_db(url, move |db| async move {
        db.execute_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await?;
        Ok(())
    })
    .expect("the staged statement commits");
}

/// Makes every write to `table` fail, the way a broken link store does.
///
/// A trigger that raises is a statement the server refuses, which no savepoint
/// can rescue: that is what separates a store failure from a row deleted between
/// the filing `POST` and its store.
pub(crate) async fn fail_link_stores(db: &TestDb, _table: &str) {
    for statement in [
        "CREATE FUNCTION fail_link() RETURNS trigger AS $$ BEGIN \
         RAISE EXCEPTION 'the link store is broken'; END; $$ LANGUAGE plpgsql"
            .to_owned(),
        "CREATE TRIGGER fail_link BEFORE INSERT OR UPDATE ON issue_links \
         FOR EACH ROW EXECUTE FUNCTION fail_link()"
            .to_owned(),
    ] {
        db.connection()
            .execute_raw(Statement::from_string(DbBackend::Postgres, statement))
            .await
            .expect("the failing trigger installs");
    }
}

/// A Test or Job named `name` in `repo`, linked to `number` when one is given,
/// and at `streak` passing runs.
pub(crate) async fn note_row(
    db: &TestDb,
    kind: EntityKind,
    repo: &str,
    name: &str,
    number: Option<i32>,
    streak: i32,
) -> i32 {
    let id = match kind {
        EntityKind::Test => flaky_test_in(db, repo, name, name).await,
        EntityKind::Job => {
            flaky_job_in(db, repo, &format!(".github/workflows/{name}.yml"), name).await
        }
    };
    if let Some(number) = number {
        stamp_link(db, kind, id, stamp().number(number)).await;
    }
    set_clean_streak(db, link_table(kind), id, streak).await;
    id
}

/// One flaky Test or Job in `repo` named `name`, with one failing Execution.
///
/// The filing scenarios need a row of one kind and nothing else about it, so the
/// kind is the only thing a per-entity test supplies.
pub(crate) async fn flaky_row(db: &TestDb, kind: EntityKind, repo: &str, name: &str) -> i32 {
    match kind {
        EntityKind::Test => flaky_test_in(db, repo, name, name).await,
        EntityKind::Job => {
            flaky_job_in(db, repo, &format!(".github/workflows/{name}.yml"), name).await
        }
    }
}

/// One filing batch for `kind`, over `ids`, against `server`.
///
/// One entry point takes the entity, so a scenario's only difference is `kind`.
pub(crate) async fn file_batch(
    kind: EntityKind,
    db: &TestDb,
    ids: &[i32],
    server: &MockServer,
) -> BatchReport {
    let settings = gh_settings(&[]);
    file_for(
        db.connection(),
        kind,
        ids,
        &settings,
        &api(server),
        &system_clock(),
        &unstopped(),
    )
    .await
}

/// [`file_batch`], with the lines it logged as well.
pub(crate) async fn file_batch_logged(
    kind: EntityKind,
    db: &TestDb,
    ids: &[i32],
    server: &MockServer,
) -> (BatchReport, String) {
    CapturedLog::during_call(file_batch(kind, db, ids, server)).await
}

/// Runs one filing scenario under a captured log and again without a capture.
///
/// A tracing macro's field and message lines are evaluated on the quiet global
/// log sink only when the thread-local capture is not installed, so the second
/// run puts them there. Each call to `scenario` builds fresh fixtures; `check`
/// asserts the rows, the batch report and the Tracker calls of both runs.
pub(crate) async fn captured_and_plain<T, Fut, F, C>(scenario: F, check: C) -> (T, String)
where
    F: Fn() -> Fut,
    Fut: Future<Output = T>,
    C: Fn(&T),
{
    let (captured, logged) = CapturedLog::during_call(scenario()).await;
    check(&captured);
    let plain = scenario().await;
    check(&plain);
    (captured, logged)
}

/// One fixed-note batch for `kind`, over `ids`, through `api`.
///
/// The entity is the scenario's only difference, so one call states the batch.
pub(crate) async fn note_batch(
    kind: EntityKind,
    db: &TestDb,
    ids: &[i32],
    api: &str,
) -> BatchReport {
    let settings = fixed_settings(&[]);
    note_fixed_for(
        db.connection(),
        kind,
        ids,
        &settings,
        api,
        &system_clock(),
        &unstopped(),
    )
    .await
}

/// One closed-issue sync over the rows `db` holds, against `server`.
///
/// Every sync scenario makes this call and reads the same report back; what
/// differs between them is the rows it seeded. A scenario that picks the batch
/// size says so with [`sync_with`], and one that picks the clock or the stop
/// signal calls `github::sync_closed_issues` itself, so those two arguments
/// stand out where they matter.
pub(crate) async fn sync(db: &TestDb, server: &MockServer) -> BatchReport {
    sync_with(db, &gh_settings(&[]), server).await
}

/// One closed-issue sync under `settings`, over the rows `db` holds.
pub(crate) async fn sync_with(
    db: &TestDb,
    settings: &Settings,
    server: &MockServer,
) -> BatchReport {
    sync_closed_issues(
        db.connection(),
        settings,
        &api(server),
        &system_clock(),
        &unstopped(),
    )
    .await
}

/// The method and path of every request a stub server was asked for, in order.
pub(crate) async fn requested_calls(server: &MockServer) -> Vec<(String, String)> {
    server
        .received_requests()
        .await
        .expect("the stub records requests")
        .iter()
        .map(|request| {
            (
                request.method.as_str().to_owned(),
                request.url.path().to_owned(),
            )
        })
        .collect()
}

/// The Report outcome that touches `ids` of `kind`, and nothing else.
pub(crate) fn processed_for(kind: EntityKind, ids: &[i32]) -> ProcessOutcome {
    match kind {
        EntityKind::Test => processed(ids, &[]),
        EntityKind::Job => processed(&[], ids),
    }
}

/// One Test's or Job's Clean streak.
pub(crate) async fn clean_streak_of(db: &TestDb, table: &str, id: i32) -> i32 {
    let row = db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!("SELECT clean_streak FROM {table} WHERE id = $1"),
            [Value::from(id)],
        ))
        .await
        .expect("the row reads")
        .expect("the row exists");
    row.try_get("", "clean_streak").expect("a streak")
}

/// One Test's or Job's stored issue number.
pub(crate) async fn number_of(db: &TestDb, table: &str, id: i32) -> Option<i32> {
    let column = if table == "test_cases" {
        "test_case_id"
    } else {
        "job_id"
    };
    let row = db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!("SELECT key FROM issue_links WHERE {column} = $1 AND state <> 'closed'"),
            [Value::from(id)],
        ))
        .await
        .expect("the row reads");
    row.and_then(|row| {
        row.try_get::<String>("", "key")
            .expect("a key")
            .parse::<i32>()
            .ok()
    })
}
