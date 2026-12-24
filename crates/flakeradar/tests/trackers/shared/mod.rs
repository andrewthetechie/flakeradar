//! Shared Tracker suite: one set of scenarios over a stub per kind.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a stub, fixture or assertion failure is the test failing loudly"
)]

mod forgejo;
mod github;
mod gitlab;

use std::sync::Arc;

use flakeradar::settings::Settings;
use flakeradar::trackers::http::Http;
use flakeradar::trackers::registry::{self, LoadedTracker};
use flakeradar::trackers::{self, BatchReport};
use flakeradar_core::helpers::issue_display_key;
use flakeradar_core::model::EntityKind;
use flakeradar_core::tracker::TrackerKind;
use flakeradar_db::clock::SharedClock;
use flakeradar_db::issue_links::{self, IssueTarget, NewFiledLink};
use flakeradar_test_support::{
    FIXTURE_INSTANT, FixedClock, TestDb, make_execution, make_job, make_job_execution,
    make_pipeline, make_project, make_run, make_test_case, make_tracker,
};
use sea_orm::{ConnectionTrait as _, DbBackend, Statement, Value};
use wiremock::{MockServer, Request};

use crate::support::{TOKEN, fixed_settings, gh_settings, unstopped};

/// One Tracker kind the shared suite runs against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// GitHub.
    GitHub,
    /// GitLab.
    GitLab,
    /// Forgejo.
    Forgejo,
}

impl Kind {
    /// Every kind with a stub in this build.
    pub(super) const ALL: &'static [Self] = &[Self::GitHub, Self::GitLab, Self::Forgejo];

    /// The shared Tracker kind.
    pub(super) fn tracker_kind(self) -> TrackerKind {
        match self {
            Self::GitHub => TrackerKind::GitHub,
            Self::GitLab => TrackerKind::GitLab,
            Self::Forgejo => TrackerKind::Forgejo,
        }
    }

    /// The kind's display name, used in tracker names and messages.
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
            Self::Forgejo => "Forgejo",
        }
    }

    /// The display key this kind stores for an issue.
    pub(super) fn issue_key(self, issue_id: i32) -> String {
        issue_display_key(self.tracker_kind(), &issue_id.to_string())
    }
}

/// The semantic issue state a stub answers with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum IssueModel {
    /// Open.
    Open,
    /// Closed as completed.
    ClosedCompleted,
    /// Closed as declined (not planned on GitHub, label on GitLab).
    ClosedDeclined,
}

/// What a request was, in shared Tracker terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RequestKind {
    /// Create an issue.
    Create,
    /// Comment on an issue.
    Comment,
    /// Close an issue.
    Close,
    /// Reopen an issue.
    Reopen,
    /// Read one issue's state.
    IssueRead,
    /// Read the Destination's readability.
    DestinationRead,
    /// Check the credential.
    Connection,
    /// Another request.
    Other,
}

/// One shared Tracker stub over a mock HTTP server.
pub(super) struct Stub {
    kind: Kind,
    server: MockServer,
}

impl Stub {
    /// Starts a stub of `kind`.
    pub(super) async fn start(kind: Kind) -> Self {
        Self {
            kind,
            server: MockServer::start().await,
        }
    }

    /// The Tracker address to configure for this stub.
    pub(super) fn address(&self) -> String {
        self.server.uri()
    }

    /// Mounts a successful create for `destination`, answering `issue_id` and `url`.
    pub(super) async fn mount_create_ok(&self, destination: &str, issue_id: i32, url: &str) {
        match self.kind {
            Kind::GitHub => github::mount_create_ok(&self.server, destination, issue_id, url).await,
            Kind::GitLab => gitlab::mount_create_ok(&self.server, destination, issue_id, url).await,
            Kind::Forgejo => {
                forgejo::mount_create_ok(&self.server, destination, issue_id, url).await;
            }
        }
    }

    /// Mounts a create refusal for `destination`.
    pub(super) async fn mount_create_fails(
        &self,
        destination: &str,
        status: u16,
        headers: &[(&str, &str)],
    ) {
        match self.kind {
            Kind::GitHub => {
                github::mount_create_fails(&self.server, destination, status, headers).await;
            }
            Kind::GitLab => {
                gitlab::mount_create_fails(&self.server, destination, status, headers).await;
            }
            Kind::Forgejo => {
                forgejo::mount_create_fails(&self.server, destination, status, headers).await;
            }
        }
    }

    /// Mounts a successful comment on an issue.
    pub(super) async fn mount_comment_ok(&self, destination: &str, issue_id: &str) {
        match self.kind {
            Kind::GitHub => github::mount_comment_ok(&self.server, destination, issue_id).await,
            Kind::GitLab => gitlab::mount_comment_ok(&self.server, destination, issue_id).await,
            Kind::Forgejo => forgejo::mount_comment_ok(&self.server, destination, issue_id).await,
        }
    }

    /// Mounts a successful close of an issue.
    pub(super) async fn mount_close_ok(&self, destination: &str, issue_id: &str) {
        match self.kind {
            Kind::GitHub => github::mount_close_ok(&self.server, destination, issue_id).await,
            Kind::GitLab => gitlab::mount_close_ok(&self.server, destination, issue_id).await,
            Kind::Forgejo => {
                forgejo::mount_close_ok(&self.server, destination, issue_id).await;
            }
        }
    }

    /// Mounts a successful reopen of an issue.
    pub(super) async fn mount_reopen_ok(&self, destination: &str, issue_id: &str) {
        match self.kind {
            Kind::GitHub => github::mount_reopen_ok(&self.server, destination, issue_id).await,
            Kind::GitLab => gitlab::mount_reopen_ok(&self.server, destination, issue_id).await,
            Kind::Forgejo => {
                forgejo::mount_reopen_ok(&self.server, destination, issue_id).await;
            }
        }
    }

    /// Mounts an issue-state answer.
    pub(super) async fn mount_issue(
        &self,
        destination: &str,
        issue_id: &str,
        model: IssueModel,
        url: &str,
    ) {
        match self.kind {
            Kind::GitHub => {
                github::mount_issue(&self.server, destination, issue_id, model, url).await;
            }
            Kind::GitLab => {
                gitlab::mount_issue(&self.server, destination, issue_id, model, url).await;
            }
            Kind::Forgejo => {
                forgejo::mount_issue(&self.server, destination, issue_id, model, url).await;
            }
        }
    }

    /// Mounts a moved issue whose new place cannot be read.
    pub(super) async fn mount_issue_moved_unreadable(&self, destination: &str, issue_id: &str) {
        match self.kind {
            Kind::GitHub => {
                github::mount_issue_moved_unreadable(&self.server, destination, issue_id).await;
            }
            Kind::GitLab => {
                gitlab::mount_issue_moved_unreadable(&self.server, destination, issue_id).await;
            }
            Kind::Forgejo => {
                forgejo::mount_issue_moved_unreadable(&self.server, destination, issue_id).await;
            }
        }
    }

    /// Mounts an issue read that redirects to another origin without the credential.
    pub(super) async fn mount_issue_cross_origin_redirect(
        &self,
        destination: &str,
        issue_id: &str,
    ) {
        match self.kind {
            Kind::GitHub => {
                github::mount_issue_cross_origin_redirect(&self.server, destination, issue_id)
                    .await;
            }
            Kind::GitLab => {
                gitlab::mount_issue_cross_origin_redirect(&self.server, destination, issue_id)
                    .await;
            }
            Kind::Forgejo => {
                forgejo::mount_issue_cross_origin_redirect(&self.server, destination, issue_id)
                    .await;
            }
        }
    }

    /// Mounts a same-origin issue redirect that answers `status` at its target.
    pub(super) async fn mount_issue_redirect_fails(
        &self,
        destination: &str,
        issue_id: &str,
        status: u16,
    ) {
        match self.kind {
            Kind::GitHub => {
                github::mount_issue_redirect_fails(&self.server, destination, issue_id, status)
                    .await;
            }
            Kind::GitLab => {
                gitlab::mount_issue_redirect_fails(&self.server, destination, issue_id, status)
                    .await;
            }
            Kind::Forgejo => {
                forgejo::mount_issue_redirect_fails(&self.server, destination, issue_id, status)
                    .await;
            }
        }
    }

    /// Mounts an issue create that redirects to another origin.
    pub(super) async fn mount_create_cross_origin_redirect(&self, destination: &str) {
        match self.kind {
            Kind::GitHub => {
                github::mount_create_cross_origin_redirect(&self.server, destination).await;
            }
            Kind::GitLab => {
                gitlab::mount_create_cross_origin_redirect(&self.server, destination).await;
            }
            Kind::Forgejo => {
                forgejo::mount_create_cross_origin_redirect(&self.server, destination).await;
            }
        }
    }

    /// Mounts a missing issue answer.
    pub(super) async fn mount_issue_missing(&self, destination: &str, issue_id: &str) {
        match self.kind {
            Kind::GitHub => github::mount_issue_missing(&self.server, destination, issue_id).await,
            Kind::GitLab => gitlab::mount_issue_missing(&self.server, destination, issue_id).await,
            Kind::Forgejo => {
                forgejo::mount_issue_missing(&self.server, destination, issue_id).await;
            }
        }
    }

    /// Mounts an issue-read refusal.
    pub(super) async fn mount_issue_fails(
        &self,
        destination: &str,
        issue_id: &str,
        status: u16,
        headers: &[(&str, &str)],
    ) {
        match self.kind {
            Kind::GitHub => {
                github::mount_issue_fails(&self.server, destination, issue_id, status, headers)
                    .await;
            }
            Kind::GitLab => {
                gitlab::mount_issue_fails(&self.server, destination, issue_id, status, headers)
                    .await;
            }
            Kind::Forgejo => {
                forgejo::mount_issue_fails(&self.server, destination, issue_id, status, headers)
                    .await;
            }
        }
    }

    /// Mounts the Destination readability probe.
    pub(super) async fn mount_destination(&self, destination: &str, readable: bool) {
        match self.kind {
            Kind::GitHub => github::mount_destination(&self.server, destination, readable).await,
            Kind::GitLab => gitlab::mount_destination(&self.server, destination, readable).await,
            Kind::Forgejo => {
                forgejo::mount_destination(&self.server, destination, readable).await;
            }
        }
    }

    /// Mounts a successful connection check that names `login`.
    pub(super) async fn mount_connection_ok(&self, login: &str) {
        match self.kind {
            Kind::GitHub => github::mount_connection_ok(&self.server, login).await,
            Kind::GitLab => gitlab::mount_connection_ok(&self.server, login).await,
            Kind::Forgejo => forgejo::mount_connection_ok(&self.server, login).await,
        }
    }

    /// Mounts a connection check refusal.
    pub(super) async fn mount_connection_fails(&self, status: u16) {
        match self.kind {
            Kind::GitHub => github::mount_connection_fails(&self.server, status).await,
            Kind::GitLab => gitlab::mount_connection_fails(&self.server, status).await,
            Kind::Forgejo => forgejo::mount_connection_fails(&self.server, status).await,
        }
    }

    /// Every request the stub received, in order.
    pub(super) async fn requests(&self) -> Vec<Request> {
        self.server
            .received_requests()
            .await
            .expect("the stub records requests")
    }

    /// The title, body and first label of a create request.
    pub(super) fn created_parts(&self, request: &Request) -> (String, String, String) {
        match self.kind {
            Kind::GitHub => github::created_parts(request),
            Kind::GitLab => gitlab::created_parts(request),
            Kind::Forgejo => forgejo::created_parts(request),
        }
    }

    /// The body of a comment or reopen request.
    pub(super) fn note_body(&self, request: &Request) -> String {
        match self.kind {
            Kind::GitHub => github::note_body(request),
            Kind::GitLab => gitlab::note_body(request),
            Kind::Forgejo => forgejo::note_body(request),
        }
    }

    /// Whether the request carries `token` as its credential.
    pub(super) fn credential_ok(&self, request: &Request, token: &str) -> bool {
        match self.kind {
            Kind::GitHub => github::credential_ok(request, token),
            Kind::GitLab => gitlab::credential_ok(request, token),
            Kind::Forgejo => forgejo::credential_ok(request, token),
        }
    }

    /// What shared operation the request is.
    pub(super) fn request_kind(&self, request: &Request) -> RequestKind {
        match self.kind {
            Kind::GitHub => github::request_kind(request),
            Kind::GitLab => gitlab::request_kind(request),
            Kind::Forgejo => forgejo::request_kind(request),
        }
    }

    /// The canonical issue URL of this stub's kind.
    pub(super) fn issue_url(&self, destination: &str, issue_id: i32) -> String {
        match self.kind {
            Kind::GitHub | Kind::Forgejo => {
                format!("{}/{destination}/issues/{issue_id}", self.address())
            }
            Kind::GitLab => {
                format!("{}/{destination}/-/work_items/{issue_id}", self.address())
            }
        }
    }

    /// The display key of this stub's kind.
    pub(super) fn issue_key(&self, issue_id: i32) -> String {
        self.kind.issue_key(issue_id)
    }

    /// Creates this stub's Tracker as the default Tracker and returns its id.
    pub(super) async fn default_tracker(&self, db: &TestDb) -> i32 {
        make_tracker()
            .name(self.kind.label())
            .kind(self.kind.tracker_kind().as_str())
            .address(&self.address())
            .credential(TOKEN)
            .create(db)
            .await
            .id
    }
}

/// The clock every shared scenario runs with.
fn clock() -> SharedClock {
    Arc::new(FixedClock::new(FIXTURE_INSTANT.fixed_offset()))
}

/// Loads every Tracker for `settings`.
async fn loaded(db: &TestDb, settings: &Settings) -> Vec<LoadedTracker> {
    let http = Http::new().expect("the HTTP client builds");
    registry::load(db.connection(), &settings.totp_keys, &http)
        .await
        .expect("the Tracker registry loads")
}

/// Files one batch through the real registry and shared path.
async fn file(db: &TestDb, entity: EntityKind, ids: &[i32]) -> BatchReport {
    let settings = gh_settings(&[]);
    let trackers = loaded(db, &settings).await;
    trackers::filing::file_for_clients(
        db.connection(),
        entity,
        ids,
        &settings,
        &trackers,
        &clock(),
        &unstopped(),
    )
    .await
}

/// Runs one sync pass through the real registry and shared path.
async fn sync(db: &TestDb) -> BatchReport {
    let settings = gh_settings(&[]);
    let trackers = loaded(db, &settings).await;
    trackers::sync_closed_issues_for_clients(
        db.connection(),
        &settings,
        &trackers,
        &clock(),
        &unstopped(),
    )
    .await
}

/// Runs one fixed-note pass through the real registry and shared path.
async fn note_fixed(db: &TestDb, entity: EntityKind, ids: &[i32], close: bool) -> BatchReport {
    let settings = fixed_settings(&[(
        "FLAKERADAR_CLOSE_FIXED",
        if close { "true" } else { "false" },
    )]);
    let trackers = loaded(db, &settings).await;
    trackers::notes::note_fixed_for_clients(
        db.connection(),
        entity,
        ids,
        &settings,
        &trackers,
        &clock(),
        &unstopped(),
    )
    .await
}

/// The stored Issue link fields the shared scenarios assert on.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LinkRow {
    state: String,
    key: String,
    url: String,
    issue_id: String,
    destination: String,
    checked: bool,
    closed: bool,
}

fn column(entity: EntityKind) -> &'static str {
    match entity {
        EntityKind::Test => "test_case_id",
        EntityKind::Job => "job_id",
    }
}

/// Reads the stored link of a Test or Job.
async fn stored_link(db: &TestDb, entity: EntityKind, id: i32) -> Option<LinkRow> {
    let sql = format!(
        "SELECT state, key, url, issue_id, destination, checked_at IS NOT NULL AS checked, \
         closed_at IS NOT NULL AS closed FROM issue_links WHERE {} = $1",
        column(entity)
    );
    let row = db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [Value::from(id)],
        ))
        .await
        .expect("the link row reads")?;
    Some(LinkRow {
        state: row.try_get("", "state").expect("state"),
        key: row.try_get("", "key").expect("key"),
        url: row.try_get("", "url").expect("url"),
        issue_id: row.try_get("", "issue_id").expect("issue_id"),
        destination: row.try_get("", "destination").expect("destination"),
        checked: row.try_get("", "checked").expect("checked"),
        closed: row.try_get("", "closed").expect("closed"),
    })
}

/// The link fields a shared scenario seeds.
struct SeedLink<'a> {
    destination: &'a str,
    issue_id: &'a str,
    key: &'a str,
    url: &'a str,
}

/// Seeds one open link row as FlakeRadar would have stored it.
async fn seed_link(db: &TestDb, tracker_id: i32, entity: EntityKind, id: i32, link: SeedLink<'_>) {
    issue_links::store_filed_link(
        db.connection(),
        IssueTarget {
            entity,
            entity_id: id,
        },
        NewFiledLink {
            tracker_id: Some(tracker_id),
            destination: Some(link.destination.to_owned()),
            issue_id: link.issue_id.to_owned(),
            key: link.key.to_owned(),
            url: link.url.to_owned(),
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the link stores");
}

/// Seeds one remembered completed close row for `entity` and `id`.
async fn seed_remembered_close(
    db: &TestDb,
    tracker_id: i32,
    entity: EntityKind,
    id: i32,
    link: SeedLink<'_>,
) {
    seed_link(db, tracker_id, entity, id, link).await;
    let sql = format!(
        "UPDATE issue_links SET state = 'closed', closed_at = $2, checked_at = $2 WHERE {} = $1",
        column(entity)
    );
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [Value::from(id), Value::from(FIXTURE_INSTANT)],
        ))
        .await
        .expect("the remembered close writes");
}

/// Sets a Test's or Job's Clean streak.
async fn set_clean_streak(db: &TestDb, entity: EntityKind, id: i32, streak: i32) {
    let table = match entity {
        EntityKind::Test => "test_cases",
        EntityKind::Job => "jobs",
    };
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!("UPDATE {table} SET clean_streak = $2 WHERE id = $1"),
            [Value::from(id), Value::from(streak)],
        ))
        .await
        .expect("the clean streak writes");
}

/// One flaky Test in `acme/app`'s `backend` Project.
async fn flaky_test(db: &TestDb) -> i32 {
    let project = make_project()
        .repo("acme/app")
        .project("backend")
        .create(db)
        .await;
    let test = make_test_case(&project)
        .name("test_total")
        .classname("tests.test_cart")
        .suite("unit")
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

/// One flaky GitHub-provider Job in `acme/app`.
async fn flaky_job(db: &TestDb) -> i32 {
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

/// One Tracker, one Test, filed once: the core happy path.
#[tokio::test]
async fn filing_a_flaky_test_stores_the_link_for_every_kind() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let stub = Stub::start(kind).await;
        let tracker_id = stub.default_tracker(&db).await;
        let test = flaky_test(&db).await;
        let url = stub.issue_url("acme/app", 7);
        stub.mount_create_ok("acme/app", 7, &url).await;

        let report = file(&db, EntityKind::Test, &[test]).await;

        assert_eq!(
            report.linked.into_iter().collect::<Vec<_>>(),
            vec![test],
            "{kind:?}"
        );
        let requests = stub.requests().await;
        let creates: Vec<&Request> = requests
            .iter()
            .filter(|request| stub.request_kind(request) == RequestKind::Create)
            .collect();
        assert_eq!(creates.len(), 1, "{kind:?}: one create request");
        let request = creates[0];
        assert!(
            stub.credential_ok(request, TOKEN),
            "{kind:?}: the request carries the Tracker credential"
        );
        let (title, body, label) = stub.created_parts(request);
        assert_eq!(
            title, "[FlakeRadar] Flaky test: tests.test_cart::test_total",
            "{kind:?}"
        );
        assert!(
            body.contains("FlakeRadar detected a flaky test"),
            "{kind:?}"
        );
        assert!(
            body.contains("Traceback (most recent call last)"),
            "{kind:?}"
        );
        assert_eq!(label, "flakeradar", "{kind:?}");
        let link = stored_link(&db, EntityKind::Test, test)
            .await
            .expect("the link stores");
        assert_eq!(link.key, stub.issue_key(7), "{kind:?}");
        assert_eq!(link.url, url, "{kind:?}");
        assert_eq!(link.destination, "acme/app", "{kind:?}");
        assert_eq!(link.state, "open", "{kind:?}");
        let tracker = flakeradar_db::trackers::tracker_row(db.connection(), tracker_id)
            .await
            .expect("reads")
            .expect("exists");
        assert_eq!(tracker.kind, kind.tracker_kind(), "{kind:?}");
        assert!(tracker.last_success_at.is_some(), "{kind:?}");
    }
}

/// A Job files the same way as a Test, whatever its provider.
#[tokio::test]
async fn filing_a_flaky_job_stores_the_link_for_every_kind() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let stub = Stub::start(kind).await;
        stub.default_tracker(&db).await;
        let job = flaky_job(&db).await;
        let url = stub.issue_url("acme/app", 8);
        stub.mount_create_ok("acme/app", 8, &url).await;

        let report = file(&db, EntityKind::Job, &[job]).await;

        assert_eq!(
            report.linked.into_iter().collect::<Vec<_>>(),
            vec![job],
            "{kind:?}"
        );
        let requests = stub.requests().await;
        let creates: Vec<&Request> = requests
            .iter()
            .filter(|request| stub.request_kind(request) == RequestKind::Create)
            .collect();
        assert_eq!(creates.len(), 1, "{kind:?}");
        let (title, body, _) = stub.created_parts(creates[0]);
        assert!(
            title.contains("Flaky CI job: .github/workflows/ci.yml / unit"),
            "{kind:?}: {title}"
        );
        assert!(
            body.contains("FlakeRadar detected a flaky CI job"),
            "{kind:?}"
        );
        let link = stored_link(&db, EntityKind::Job, job)
            .await
            .expect("the link stores");
        assert_eq!(link.key, stub.issue_key(8), "{kind:?}");
    }
}

/// A very long Test name is shortened to each kind's title limit.
#[tokio::test]
async fn a_long_title_is_shortened_to_the_tracker_limit_for_every_kind() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let stub = Stub::start(kind).await;
        stub.default_tracker(&db).await;
        let project = make_project()
            .repo("acme/app")
            .project("backend")
            .create(&db)
            .await;
        let test = make_test_case(&project)
            .classname("tests.test_cart")
            .name(&"n".repeat(600))
            .flakiness_score(0.5)
            .confirmed_flake_count(2)
            .create(&db)
            .await;
        let run = make_run(&project)
            .commit_sha("abcdef1234567890")
            .branch("main")
            .create(&db)
            .await;
        make_execution(&test, &run)
            .status("failed")
            .create(&db)
            .await;
        let url = stub.issue_url("acme/app", 8);
        stub.mount_create_ok("acme/app", 8, &url).await;

        let report = file(&db, EntityKind::Test, &[test.id]).await;

        assert_eq!(report.linked.len(), 1, "{kind:?}");
        let requests = stub.requests().await;
        let create = requests
            .iter()
            .find(|request| stub.request_kind(request) == RequestKind::Create)
            .expect("a create request");
        let (title, _, _) = stub.created_parts(create);
        let limit = match kind {
            Kind::GitHub => 256,
            Kind::GitLab | Kind::Forgejo => 255,
        };
        assert_eq!(title.chars().count(), limit, "{kind:?}: {title}");
    }
}

/// A fixed note comments once and closes when the setting says so.
#[tokio::test]
async fn a_fixed_note_comments_and_closes_for_every_kind() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let stub = Stub::start(kind).await;
        let tracker_id = stub.default_tracker(&db).await;
        let test = flaky_test(&db).await;
        seed_link(
            &db,
            tracker_id,
            EntityKind::Test,
            test,
            SeedLink {
                destination: "acme/app",
                issue_id: "12",
                key: &stub.issue_key(12),
                url: &stub.issue_url("acme/app", 12),
            },
        )
        .await;
        set_clean_streak(&db, EntityKind::Test, test, 5).await;
        stub.mount_comment_ok("acme/app", "12").await;
        stub.mount_close_ok("acme/app", "12").await;

        let report = note_fixed(&db, EntityKind::Test, &[test], true).await;

        assert_eq!(report.stopped, None, "{kind:?}");
        let requests = stub.requests().await;
        assert_eq!(requests.len(), 2, "{kind:?}: {} requests", requests.len());
        assert_eq!(
            stub.request_kind(&requests[0]),
            RequestKind::Comment,
            "{kind:?}"
        );
        let body = stub.note_body(&requests[0]);
        assert!(
            body.contains("FlakeRadar: 5 passing runs since the last failure"),
            "{kind:?}: {body}"
        );
        assert_eq!(
            stub.request_kind(&requests[1]),
            RequestKind::Close,
            "{kind:?}"
        );
    }
}

/// A recent completed close reopens the same issue instead of filing a new one.
#[tokio::test]
async fn a_recently_closed_issue_is_reopened_for_every_kind() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let stub = Stub::start(kind).await;
        let tracker_id = stub.default_tracker(&db).await;
        let test = flaky_test(&db).await;
        seed_remembered_close(
            &db,
            tracker_id,
            EntityKind::Test,
            test,
            SeedLink {
                destination: "acme/app",
                issue_id: "12",
                key: &stub.issue_key(12),
                url: &stub.issue_url("acme/app", 12),
            },
        )
        .await;
        stub.mount_reopen_ok("acme/app", "12").await;
        stub.mount_comment_ok("acme/app", "12").await;

        let report = file(&db, EntityKind::Test, &[test]).await;

        assert_eq!(
            report.linked.into_iter().collect::<Vec<_>>(),
            vec![test],
            "{kind:?}: the reopen is stored as FlakeRadar's own link"
        );
        let requests = stub.requests().await;
        assert_eq!(requests.len(), 2, "{kind:?}: {} requests", requests.len());
        assert_eq!(
            stub.request_kind(&requests[0]),
            RequestKind::Reopen,
            "{kind:?}"
        );
        assert_eq!(
            stub.request_kind(&requests[1]),
            RequestKind::Comment,
            "{kind:?}"
        );
        assert!(
            stub.note_body(&requests[1]).contains("reopened this issue"),
            "{kind:?}"
        );
        let link = stored_link(&db, EntityKind::Test, test)
            .await
            .expect("the link stays");
        assert_eq!(link.state, "open", "{kind:?}");
        assert_eq!(link.key, stub.issue_key(12), "{kind:?}");
    }
}

/// A completed close clears the link and remembers the close.
#[tokio::test]
async fn a_completed_close_rearms_the_link_for_every_kind() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let stub = Stub::start(kind).await;
        let tracker_id = stub.default_tracker(&db).await;
        let test = flaky_test(&db).await;
        let url = stub.issue_url("acme/app", 12);
        seed_link(
            &db,
            tracker_id,
            EntityKind::Test,
            test,
            SeedLink {
                destination: "acme/app",
                issue_id: "12",
                key: &kind.issue_key(12),
                url: &url,
            },
        )
        .await;
        stub.mount_issue("acme/app", "12", IssueModel::ClosedCompleted, &url)
            .await;

        let report = sync(&db).await;

        assert_eq!(report.stopped, None, "{kind:?}");
        let link = stored_link(&db, EntityKind::Test, test)
            .await
            .expect("the remembered close stays");
        assert_eq!(link.state, "closed", "{kind:?}");
        assert!(link.closed, "{kind:?}: closed_at is set");
        assert!(link.checked, "{kind:?}");
    }
}

/// A declined close keeps the link; reopening it makes the link open again.
#[tokio::test]
async fn a_declined_issue_is_kept_and_reopening_it_marks_the_link_open_for_every_kind() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let stub = Stub::start(kind).await;
        let tracker_id = stub.default_tracker(&db).await;
        let test = flaky_test(&db).await;
        let url = stub.issue_url("acme/app", 12);
        seed_link(
            &db,
            tracker_id,
            EntityKind::Test,
            test,
            SeedLink {
                destination: "acme/app",
                issue_id: "12",
                key: &kind.issue_key(12),
                url: &url,
            },
        )
        .await;
        stub.mount_issue("acme/app", "12", IssueModel::ClosedDeclined, &url)
            .await;

        sync(&db).await;
        let link = stored_link(&db, EntityKind::Test, test)
            .await
            .expect("a declined link stays");
        assert_eq!(link.state, "declined", "{kind:?}");
        assert!(!link.closed, "{kind:?}: declined is a live link");

        let filed = file(&db, EntityKind::Test, &[test]).await;
        assert!(filed.linked.is_empty(), "{kind:?}");
        assert_eq!(stub.requests().await.len(), 1, "{kind:?}: no new request");

        let reopened = Stub::start(kind).await;
        let open_url = reopened.issue_url("acme/app", 12);
        reopened
            .mount_issue("acme/app", "12", IssueModel::Open, &open_url)
            .await;
        db.connection()
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE trackers SET address = $2 WHERE id = $1",
                [Value::from(tracker_id), Value::from(reopened.address())],
            ))
            .await
            .expect("the Tracker address updates");
        sync(&db).await;
        let link = stored_link(&db, EntityKind::Test, test)
            .await
            .expect("the reopened link stays");
        assert_eq!(link.state, "open", "{kind:?}");
    }
}

/// A moved issue whose new place cannot be read stays linked and files nothing.
#[tokio::test]
async fn a_moved_issue_is_kept_moved_and_files_nothing_for_every_kind() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let stub = Stub::start(kind).await;
        let tracker_id = stub.default_tracker(&db).await;
        let test = flaky_test(&db).await;
        let url = stub.issue_url("acme/app", 12);
        seed_link(
            &db,
            tracker_id,
            EntityKind::Test,
            test,
            SeedLink {
                destination: "acme/app",
                issue_id: "12",
                key: &kind.issue_key(12),
                url: &url,
            },
        )
        .await;
        stub.mount_issue_moved_unreadable("acme/app", "12").await;

        sync(&db).await;

        let link = stored_link(&db, EntityKind::Test, test)
            .await
            .expect("a moved link stays");
        assert_eq!(link.state, "moved", "{kind:?}");
        let filed = file(&db, EntityKind::Test, &[test]).await;
        assert!(filed.linked.is_empty(), "{kind:?}");
        let expected_requests = match kind {
            Kind::GitLab => 1,
            Kind::GitHub | Kind::Forgejo => 2,
        };
        assert_eq!(
            stub.requests().await.len(),
            expected_requests,
            "{kind:?}: no new request"
        );
    }
}

/// A cross-origin redirect on an issue read keeps the link and reports an error.
#[tokio::test]
async fn a_cross_origin_issue_redirect_keeps_the_link_and_reports_an_error_for_every_kind() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let stub = Stub::start(kind).await;
        let tracker_id = stub.default_tracker(&db).await;
        let test = flaky_test(&db).await;
        let url = stub.issue_url("acme/app", 12);
        seed_link(
            &db,
            tracker_id,
            EntityKind::Test,
            test,
            SeedLink {
                destination: "acme/app",
                issue_id: "12",
                key: &kind.issue_key(12),
                url: &url,
            },
        )
        .await;
        stub.mount_issue_cross_origin_redirect("acme/app", "12")
            .await;

        sync(&db).await;

        let link = stored_link(&db, EntityKind::Test, test)
            .await
            .expect("the link stays");
        assert_eq!(link.state, "open", "{kind:?}");
        assert!(link.checked, "{kind:?}: the kept row is stamped");
        let tracker = flakeradar_db::trackers::tracker_row(db.connection(), tracker_id)
            .await
            .expect("reads")
            .expect("exists");
        assert_eq!(
            tracker.last_error.as_deref(),
            Some(
                "Redirected to another origin without the credential. Set the address to the final URL."
            ),
            "{kind:?}"
        );
        assert_eq!(stub.requests().await.len(), 1, "{kind:?}");
    }
}

/// A same-origin redirect that ends 401 or 403 reports a Tracker error.
#[tokio::test]
async fn a_same_origin_redirect_then_401_or_403_reports_a_tracker_error_for_every_kind() {
    for &kind in Kind::ALL {
        for status in [401, 403] {
            let db = TestDb::new().await.expect("a test database");
            let stub = Stub::start(kind).await;
            let tracker_id = stub.default_tracker(&db).await;
            stub.mount_issue_redirect_fails("acme/app", "12", status)
                .await;
            let settings = gh_settings(&[]);
            let trackers = loaded(&db, &settings).await;
            let client = trackers[0].ready().expect("the Tracker is ready");
            let issue = trackers::IssueRef {
                tracker_id,
                destination: "acme/app".to_owned(),
                issue_id: "12".to_owned(),
                key: kind.issue_key(12),
                url: String::new(),
            };
            let error = client
                .read_states(std::slice::from_ref(&issue))
                .await
                .expect_err("a redirected refusal is an error");
            let expected = if status == 401 {
                trackers::Verdict::Unauthorized
            } else {
                trackers::Verdict::RepoDenied
            };
            assert_eq!(
                error.verdict, expected,
                "{kind:?} {status}: {}",
                error.detail
            );
            assert_eq!(error.status, Some(status), "{kind:?}");
        }
    }
}

/// A cross-origin redirect on a create reports the redirect error.
#[tokio::test]
async fn a_cross_origin_redirect_on_a_create_is_an_error_for_every_kind() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let stub = Stub::start(kind).await;
        stub.default_tracker(&db).await;
        stub.mount_create_cross_origin_redirect("acme/app").await;
        let settings = gh_settings(&[]);
        let trackers = loaded(&db, &settings).await;
        let client = trackers[0].ready().expect("the Tracker is ready");
        let error = client
            .create_issue(trackers::CreateIssue {
                destination: "acme/app",
                title: "title",
                body: "body",
                label: "flakeradar",
            })
            .await
            .expect_err("a cross-origin write redirect is an error");
        assert_eq!(
            error.verdict,
            trackers::Verdict::Other,
            "{kind:?}: {}",
            error.detail
        );
        assert!(
            error
                .detail
                .contains("Redirected to another origin without the credential"),
            "{kind:?}: {}",
            error.detail
        );
    }
}

/// A missing issue clears the link only when the Destination can be read.
#[tokio::test]
async fn a_missing_issue_clears_the_link_when_the_destination_is_readable() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let stub = Stub::start(kind).await;
        let tracker_id = stub.default_tracker(&db).await;
        let test = flaky_test(&db).await;
        let url = stub.issue_url("acme/app", 12);
        seed_link(
            &db,
            tracker_id,
            EntityKind::Test,
            test,
            SeedLink {
                destination: "acme/app",
                issue_id: "12",
                key: &kind.issue_key(12),
                url: &url,
            },
        )
        .await;
        stub.mount_issue_missing("acme/app", "12").await;
        stub.mount_destination("acme/app", true).await;

        sync(&db).await;

        assert!(
            stored_link(&db, EntityKind::Test, test).await.is_none(),
            "{kind:?}: the gone issue re-arms filing"
        );
        let kinds: Vec<RequestKind> = stub
            .requests()
            .await
            .iter()
            .map(|request| stub.request_kind(request))
            .collect();
        assert_eq!(
            kinds,
            vec![RequestKind::IssueRead, RequestKind::DestinationRead],
            "{kind:?}"
        );
    }
}

/// A missing issue keeps its link when the token cannot read the Destination.
#[tokio::test]
async fn a_missing_issue_keeps_the_link_when_the_destination_is_unreadable() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let stub = Stub::start(kind).await;
        let tracker_id = stub.default_tracker(&db).await;
        let test = flaky_test(&db).await;
        let url = stub.issue_url("acme/app", 12);
        seed_link(
            &db,
            tracker_id,
            EntityKind::Test,
            test,
            SeedLink {
                destination: "acme/app",
                issue_id: "12",
                key: &kind.issue_key(12),
                url: &url,
            },
        )
        .await;
        stub.mount_issue_missing("acme/app", "12").await;
        stub.mount_destination("acme/app", false).await;

        sync(&db).await;

        let link = stored_link(&db, EntityKind::Test, test)
            .await
            .expect("the link stays when the Destination is unreadable");
        assert_eq!(link.state, "open", "{kind:?}");
        assert!(link.checked, "{kind:?}");
        let tracker = flakeradar_db::trackers::tracker_row(db.connection(), tracker_id)
            .await
            .expect("reads")
            .expect("exists");
        assert!(
            tracker.last_error.is_some(),
            "{kind:?}: the Tracker reports the lost access"
        );
    }
}

/// A lost credential on sync keeps the link and stamps the check.
#[tokio::test]
async fn a_lost_credential_keeps_the_link_on_sync_for_every_kind() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let stub = Stub::start(kind).await;
        let tracker_id = stub.default_tracker(&db).await;
        let test = flaky_test(&db).await;
        let url = stub.issue_url("acme/app", 12);
        seed_link(
            &db,
            tracker_id,
            EntityKind::Test,
            test,
            SeedLink {
                destination: "acme/app",
                issue_id: "12",
                key: &kind.issue_key(12),
                url: &url,
            },
        )
        .await;
        stub.mount_issue_fails("acme/app", "12", 401, &[]).await;

        sync(&db).await;

        let link = stored_link(&db, EntityKind::Test, test)
            .await
            .expect("the link stays");
        assert_eq!(link.state, "open", "{kind:?}");
        assert!(link.checked, "{kind:?}");
    }
}

/// A 403 on create skips the Repo, stores no link and reports the Tracker error.
#[tokio::test]
async fn a_permission_denied_create_keeps_no_link_and_reports_the_tracker_error_for_every_kind() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let stub = Stub::start(kind).await;
        let tracker_id = stub.default_tracker(&db).await;
        let test = flaky_test(&db).await;
        stub.mount_create_fails("acme/app", 403, &[]).await;

        let report = file(&db, EntityKind::Test, &[test]).await;

        assert!(report.linked.is_empty(), "{kind:?}");
        assert!(report.skipped.contains("acme/app"), "{kind:?}");
        assert_eq!(stub.requests().await.len(), 1, "{kind:?}");
        assert!(
            stored_link(&db, EntityKind::Test, test).await.is_none(),
            "{kind:?}"
        );
        let tracker = flakeradar_db::trackers::tracker_row(db.connection(), tracker_id)
            .await
            .expect("reads")
            .expect("exists");
        assert!(tracker.last_error.is_some(), "{kind:?}");
    }
}

/// A 403 on sync keeps the link, stamps the check and reports the Tracker error.
#[tokio::test]
async fn a_permission_denied_sync_keeps_the_link_and_reports_the_tracker_error_for_every_kind() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let stub = Stub::start(kind).await;
        let tracker_id = stub.default_tracker(&db).await;
        let test = flaky_test(&db).await;
        let url = stub.issue_url("acme/app", 12);
        seed_link(
            &db,
            tracker_id,
            EntityKind::Test,
            test,
            SeedLink {
                destination: "acme/app",
                issue_id: "12",
                key: &kind.issue_key(12),
                url: &url,
            },
        )
        .await;
        stub.mount_issue_fails("acme/app", "12", 403, &[]).await;

        let report = sync(&db).await;

        assert!(report.skipped.contains("acme/app"), "{kind:?}");
        let link = stored_link(&db, EntityKind::Test, test)
            .await
            .expect("the link stays");
        assert_eq!(link.state, "open", "{kind:?}");
        assert!(link.checked, "{kind:?}");
        let tracker = flakeradar_db::trackers::tracker_row(db.connection(), tracker_id)
            .await
            .expect("reads")
            .expect("exists");
        assert!(tracker.last_error.is_some(), "{kind:?}");
    }
}

/// A rate-limited create stops the batch and files nothing.
#[tokio::test]
async fn a_rate_limit_stops_filing_for_every_kind() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let stub = Stub::start(kind).await;
        stub.default_tracker(&db).await;
        let test = flaky_test(&db).await;
        stub.mount_create_fails("acme/app", 429, &[("retry-after", "60")])
            .await;

        let report = file(&db, EntityKind::Test, &[test]).await;

        assert_eq!(
            report.stopped,
            Some(trackers::BatchStop::RateLimited),
            "{kind:?}"
        );
        assert!(report.linked.is_empty(), "{kind:?}");
        assert_eq!(stub.requests().await.len(), 1, "{kind:?}");
        assert!(
            stored_link(&db, EntityKind::Test, test).await.is_none(),
            "{kind:?}"
        );
    }
}

/// A rate limit during sync stops the pass and stamps nothing.
#[tokio::test]
async fn a_rate_limit_stops_sync_for_every_kind() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let stub = Stub::start(kind).await;
        let tracker_id = stub.default_tracker(&db).await;
        let test = flaky_test(&db).await;
        let url = stub.issue_url("acme/app", 12);
        seed_link(
            &db,
            tracker_id,
            EntityKind::Test,
            test,
            SeedLink {
                destination: "acme/app",
                issue_id: "12",
                key: &kind.issue_key(12),
                url: &url,
            },
        )
        .await;
        stub.mount_issue_fails("acme/app", "12", 429, &[("retry-after", "60")])
            .await;

        let report = sync(&db).await;

        assert_eq!(
            report.stopped,
            Some(trackers::BatchStop::RateLimited),
            "{kind:?}"
        );
        let link = stored_link(&db, EntityKind::Test, test)
            .await
            .expect("the link stays");
        assert!(!link.checked, "{kind:?}: a rate-limited row is not stamped");
    }
}

/// A Tracker that cannot be reached stops the filing batch with no link stored.
#[tokio::test]
async fn an_outage_stops_filing_and_sync_for_every_kind() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let dead = "http://127.0.0.1:1";
        let tracker_id = make_tracker()
            .name(kind.label())
            .kind(kind.tracker_kind().as_str())
            .address(dead)
            .credential(TOKEN)
            .create(&db)
            .await
            .id;
        let test = flaky_test(&db).await;

        let report = file(&db, EntityKind::Test, &[test]).await;
        assert_eq!(
            report.stopped,
            Some(trackers::BatchStop::Unreachable),
            "{kind:?}: filing stops on an outage"
        );
        assert!(
            stored_link(&db, EntityKind::Test, test).await.is_none(),
            "{kind:?}"
        );

        let url = format!("{dead}/acme/app/issues/12");
        seed_link(
            &db,
            tracker_id,
            EntityKind::Test,
            test,
            SeedLink {
                destination: "acme/app",
                issue_id: "12",
                key: &kind.issue_key(12),
                url: &url,
            },
        )
        .await;
        let report = sync(&db).await;
        assert_eq!(
            report.stopped,
            Some(trackers::BatchStop::Unreachable),
            "{kind:?}: sync stops on an outage"
        );
        let link = stored_link(&db, EntityKind::Test, test)
            .await
            .expect("the link stays after an outage");
        assert!(!link.checked, "{kind:?}");
    }
}

/// The connection check names the signed-in account and refuses a bad token.
#[tokio::test]
async fn credential_checks_answer_for_every_kind() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let stub = Stub::start(kind).await;
        stub.default_tracker(&db).await;
        stub.mount_connection_ok("octocat").await;
        let settings = gh_settings(&[]);
        let trackers = loaded(&db, &settings).await;
        let client = trackers[0].ready().expect("the Tracker is ready");
        let detail = client
            .check_connection()
            .await
            .expect("the connection check passes");
        if kind == Kind::Forgejo {
            assert_eq!(detail, "Connected", "{kind:?}: {detail}");
        } else {
            assert!(detail.contains("octocat"), "{kind:?}: {detail}");
        }

        let bad = Stub::start(kind).await;
        bad.mount_connection_fails(401).await;
        db.connection()
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE trackers SET address = $1",
                [Value::from(bad.address())],
            ))
            .await
            .expect("the Tracker address updates");
        let trackers = loaded(&db, &settings).await;
        let client = trackers[0].ready().expect("the Tracker is ready");
        assert!(
            client.check_connection().await.is_err(),
            "{kind:?}: a 401 refuses the test"
        );
    }
}

/// Hostile Report text reaches titles, bodies and notes without running.
#[tokio::test]
async fn safe_text_reaches_the_final_request_harmless_for_every_kind() {
    for &kind in Kind::ALL {
        let db = TestDb::new().await.expect("a test database");
        let stub = Stub::start(kind).await;
        let tracker_id = stub.default_tracker(&db).await;
        let project = make_project()
            .repo("acme/app")
            .project("backend")
            .create(&db)
            .await;
        let test = make_test_case(&project)
            .suite("unit")
            .classname("tests.test_cart")
            .name("test_total @octocat\n/close ```")
            .flakiness_score(0.5)
            .confirmed_flake_count(2)
            .file("tests/test_cart.py")
            .line(12)
            .create(&db)
            .await;
        let run = make_run(&project)
            .commit_sha("abcdef1234567890")
            .branch("main")
            .create(&db)
            .await;
        make_execution(&test, &run)
            .status("failed")
            .message("boom")
            .details("Traceback:\n```\n/close @octocat\n```")
            .create(&db)
            .await;
        db.connection()
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE repos SET default_branch = $1 WHERE name = $2",
                [
                    Value::from("main\n/close @octocat"),
                    Value::from("acme/app"),
                ],
            ))
            .await
            .expect("the default branch writes");
        let url = stub.issue_url("acme/app", 7);
        stub.mount_create_ok("acme/app", 7, &url).await;

        file(&db, EntityKind::Test, &[test.id]).await;

        let requests = stub.requests().await;
        let create = requests
            .iter()
            .find(|request| stub.request_kind(request) == RequestKind::Create)
            .expect("a create request");
        let (title, body, _) = stub.created_parts(create);
        assert_harmless(kind.label(), "title", &title);
        assert_harmless(kind.label(), "body", &body);
        assert!(
            body.contains("````"),
            "{kind:?}: the fence outgrows the report's backticks"
        );

        let reopened = Stub::start(kind).await;
        reopened.mount_comment_ok("acme/app", "7").await;
        db.connection()
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE trackers SET address = $1 WHERE id = $2",
                [Value::from(reopened.address()), Value::from(tracker_id)],
            ))
            .await
            .expect("the Tracker address updates");
        set_clean_streak(&db, EntityKind::Test, test.id, 5).await;
        note_fixed(&db, EntityKind::Test, &[test.id], false).await;
        let requests = reopened.requests().await;
        assert_eq!(requests.len(), 1, "{kind:?}: one comment");
        let note = reopened.note_body(&requests[0]);
        assert_harmless(kind.label(), "note", &note);
    }
}

/// Asserts that no visible line starts a quick action or mentions raw `@octocat`.
pub(super) fn assert_harmless(kind: &str, what: &str, text: &str) {
    let visible = without_code(text);
    assert!(
        !visible.contains("@octocat"),
        "{kind}: {what} leaves a visible mention: {visible}"
    );
    for line in visible.lines() {
        assert!(
            !line.trim_start().starts_with("/close"),
            "{kind}: {what} leaves a quick action line: {line}"
        );
    }
}

/// Removes fenced blocks and inline code from Markdown, where text is inert.
fn without_code(text: &str) -> String {
    let mut visible = String::new();
    let mut fence: Option<usize> = None;
    for line in text.lines() {
        let trimmed = line.trim_start();
        let ticks = trimmed.chars().take_while(|ch| *ch == '`').count();
        if let Some(open) = fence {
            if ticks == open && trimmed.chars().skip(open).all(char::is_whitespace) {
                fence = None;
            }
            continue;
        }
        if ticks >= 3 {
            fence = Some(ticks);
            continue;
        }
        let mut in_inline = false;
        for ch in line.chars() {
            if ch == '`' {
                in_inline = !in_inline;
            } else if !in_inline {
                visible.push(ch);
            }
        }
        visible.push('\n');
    }
    visible
}
