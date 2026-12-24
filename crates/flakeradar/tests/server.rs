//! The server on a real socket, over a database that has no schema yet.
//!
//! This is the start-up a deployment takes: [`flakeradar::server::Server::start`]
//! connects, migrates, builds the app and binds a port, and nothing answers
//! until it has done all three. The port is 0, so the kernel picks one and the
//! test asks the server which it got; the database is [`TestDb::empty`], so the
//! migration has to run for any route that reads a table to answer.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails loudly when the server does not answer as it must, and one \
              processor panics on purpose to prove a dead worker loop makes serve fail"
)]

use flakeradar::{
    BoxFuture,
    cli::{admin_create, admin_reset_password},
    server::Server,
    settings::PublicUrl,
    settings::Settings,
};
use flakeradar_core::auth::AccessLevel;
use flakeradar_db::{DbError, processing::ProcessOutcome, processing::ProcessingSettings};
use flakeradar_test_support::{
    CapturedLog, TestDb, make_project, make_test_case, settings, sign_in, wait_until,
};

use sea_orm::{ConnectionTrait as _, EntityTrait as _, PaginatorTrait as _, TransactionTrait as _};
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Notify, oneshot};

/// Settings for a server on `db`, on the kernel's choice of port.
fn settings_for(db: &TestDb) -> Settings {
    settings(&[
        ("FLAKERADAR_DATABASE_URL", db.url()),
        ("FLAKERADAR_HOST", "127.0.0.1"),
        ("FLAKERADAR_PORT", "0"),
    ])
}

#[tokio::test]
async fn a_fresh_database_is_migrated_and_the_shell_answers() {
    let db = TestDb::empty().await.expect("a test database is available");
    let server = Server::start(settings_for(&db))
        .await
        .expect("the server starts");
    let address = server.local_addr();
    assert_ne!(address.port(), 0, "port 0 is resolved before it is served");
    let (stop, stopped) = oneshot::channel();
    let serving = tokio::spawn(server.serve(async move {
        let _ = stopped.await;
    }));

    let base = format!("http://{address}");
    let client = reqwest::Client::new();

    let reply = client
        .get(format!("{base}/api/health"))
        .send()
        .await
        .expect("the socket answers");
    assert_eq!(reply.status(), 200);
    assert_eq!(reply.text().await.expect("a body"), r#"{"status":"ok"}"#);

    // The readiness probe queries `reports`, which only exists once the baseline
    // migration has run, so a 200 with `database: true` proves the fresh database
    // was migrated by start-up.
    let reply = client
        .get(format!("{base}/api/health/ready"))
        .send()
        .await
        .expect("the socket answers");
    assert_eq!(reply.status(), 200);
    let body: serde_json::Value = reply.json().await.expect("a JSON body");
    assert_eq!(body["database"], json!(true), "{body}");
    assert_eq!(body["pending_reports"], json!(0), "{body}");

    let reply = client
        .get(format!("{base}/docs"))
        .send()
        .await
        .expect("the socket answers");
    assert_eq!(reply.status(), 200);
    assert_eq!(
        reply
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("text/html; charset=utf-8")
    );
    let html = reply.text().await.expect("a body");
    assert!(html.contains("/docs/redoc.standalone.js"), "{html}");

    let reply = client
        .get(format!("{base}/openapi.json"))
        .send()
        .await
        .expect("the socket answers");
    assert_eq!(reply.status(), 200);
    let document: serde_json::Value = reply.json().await.expect("a JSON body");
    assert_eq!(document["info"]["title"], json!("FlakeRadar"));
    assert!(document["paths"].get("/api/health").is_some(), "{document}");

    let _ = stop.send(());
    serving
        .await
        .expect("the serving task ends")
        .expect("the server stops cleanly");
}

#[tokio::test]
async fn start_up_warns_when_no_user_or_no_trusted_proxy_exists() {
    let db = TestDb::empty().await.expect("a test database is available");
    let mut settings = settings_for(&db);
    settings.public_url = PublicUrl::parse("https://flake.example.com");
    let logged = CapturedLog::during(async {
        let server = Box::pin(Server::start(settings))
            .await
            .expect("the server starts");
        drop(server);
    })
    .await;
    assert!(
        logged.contains("flakeradar admin create"),
        "no User warns how to create the first admin: {logged}"
    );
    assert!(
        logged.contains("TRUSTED_PROXIES is empty"),
        "https without a trusted proxy warns about the shared login address: {logged}"
    );
    let db = TestDb::empty().await.expect("a test database is available");
    let mut settings = settings_for(&db);
    settings.public_url = PublicUrl::parse("https://flake.example.com");
    settings.trusted_proxies = "127.0.0.1".to_owned();
    settings.trusted_proxy_ranges = vec!["127.0.0.1/32".parse().expect("a trusted proxy")];
    let logged = CapturedLog::during(async {
        let server = Box::pin(Server::start(settings))
            .await
            .expect("the server starts");
        drop(server);
    })
    .await;
    assert!(
        !logged.contains("TRUSTED_PROXIES is empty"),
        "a configured trusted proxy silences the shared-address warning: {logged}"
    );
}

#[tokio::test]
async fn a_database_flakeradar_did_not_create_stops_the_start_up() {
    // The database is refused and not changed, and the refusal happens before the
    // socket is bound.
    let db = TestDb::foreign()
        .await
        .expect("a test database is available");
    let error = Server::start(settings_for(&db))
        .await
        .expect_err("a foreign database is an error");
    let message = format!("{error:#}");
    assert!(message.contains("migrating the database"), "{message}");
    assert!(message.contains("it holds a repos table"), "{message}");
}

#[tokio::test]
async fn a_newer_migration_stops_serve_and_admin_commands_with_a_backup_path() {
    let db = TestDb::new().await.expect("a test database is available");
    db.connection()
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "INSERT INTO seaql_migrations (version, applied_at) VALUES ($1, 0)",
            ["0017_from_a_newer_flakeradar".into()],
        ))
        .await
        .expect("the newer migration is recorded");

    let settings = settings_for(&db);
    let error = Server::start(settings.clone())
        .await
        .expect_err("serve refuses a database migrated by a newer FlakeRadar");
    let message = format!("{error:#}");
    for expected in ["newer FlakeRadar", "0017_from_a_newer_flakeradar", "backup"] {
        assert!(
            message.contains(expected),
            "serve names {expected}: {message}"
        );
    }

    let error = admin_create(&settings, "admin", "Long-Pass-1!")
        .await
        .expect_err("admin create refuses a newer database");
    let message = format!("{error:#}");
    for expected in ["newer FlakeRadar", "0017_from_a_newer_flakeradar", "backup"] {
        assert!(
            message.contains(expected),
            "admin create names {expected}: {message}"
        );
    }

    let error = admin_reset_password(&settings, "admin", "Long-Pass-1!", false)
        .await
        .expect_err("admin reset-password refuses a newer database");
    let message = format!("{error:#}");
    for expected in ["newer FlakeRadar", "0017_from_a_newer_flakeradar", "backup"] {
        assert!(
            message.contains(expected),
            "admin reset-password names {expected}: {message}"
        );
    }
}

#[tokio::test]
async fn a_port_already_in_use_stops_the_start_up() {
    let db = TestDb::empty().await.expect("a test database is available");
    let taken = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a socket to hold");
    let port = taken.local_addr().expect("its address").port();
    let mut settings = settings_for(&db);
    settings.port = port;
    let error = Server::start(settings)
        .await
        .expect_err("a taken port is an error");
    let message = format!("{error:#}");
    assert!(
        message.contains(&format!("binding 127.0.0.1:{port}")),
        "{message}"
    );
    taken
        .local_addr()
        .expect("the holding socket is still open");
}

/// Whether another session can take the Report processor lock right now.
async fn processor_lock_is_free(db: &TestDb) -> bool {
    use flakeradar_db::{DbSettings, WORKER_LOCK_KEY, connect};
    use sea_orm::Statement;

    let pool = connect(db.url(), DbSettings::default())
        .await
        .expect("the probe's pool");
    let statement = Statement::from_sql_and_values(
        sea_orm::DbBackend::Postgres,
        "SELECT pg_try_advisory_lock($1) AS locked",
        [WORKER_LOCK_KEY.into()],
    );
    let row = pool
        .query_one_raw(statement)
        .await
        .expect("the probe query runs")
        .expect("the probe query answers");
    let free: bool = sea_orm::TryGetable::try_get(&row, "", "locked").expect("a flag");
    if free {
        let statement = Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "SELECT pg_advisory_unlock($1)",
            [WORKER_LOCK_KEY.into()],
        );
        pool.execute_raw(statement)
            .await
            .expect("the probe releases the lock");
    }
    pool.close().await.expect("the probe's pool closes");
    free
}

#[tokio::test]
async fn a_server_with_webhook_urls_starts_and_stops_the_notification_task() {
    let db = TestDb::new().await.expect("a test database");
    let settings = settings(&[
        ("FLAKERADAR_DATABASE_URL", db.url()),
        ("FLAKERADAR_HOST", "127.0.0.1"),
        ("FLAKERADAR_PORT", "0"),
        ("FLAKERADAR_WEBHOOK_URLS", "http://127.0.0.1:1/hook"),
    ]);
    let server = Server::start(settings).await.expect("the server starts");
    let address = server.local_addr();
    let (stop, stopped) = oneshot::channel();
    let serving = tokio::spawn(server.serve(async move {
        let _ = stopped.await;
    }));

    let reply = reqwest::Client::new()
        .get(format!("http://{address}/api/health"))
        .send()
        .await
        .expect("the socket answers");
    assert_eq!(reply.status(), 200);

    let _ = stop.send(());
    serving
        .await
        .expect("the serving task ends")
        .expect("the server stops cleanly with the Notification task running");
}

#[tokio::test]
async fn a_server_with_a_digest_schedule_and_urls_starts_and_stops_the_digest_task() {
    let db = TestDb::new().await.expect("a test database");
    let settings = settings(&[
        ("FLAKERADAR_DATABASE_URL", db.url()),
        ("FLAKERADAR_HOST", "127.0.0.1"),
        ("FLAKERADAR_PORT", "0"),
        ("FLAKERADAR_DIGEST", "mon@09"),
        ("FLAKERADAR_WEBHOOK_URLS", "http://127.0.0.1:1/hook"),
    ]);
    let server = Server::start(settings).await.expect("the server starts");
    let address = server.local_addr();
    let (stop, stopped) = oneshot::channel();
    let serving = tokio::spawn(server.serve(async move {
        let _ = stopped.await;
    }));

    let reply = reqwest::Client::new()
        .get(format!("http://{address}/api/health"))
        .send()
        .await
        .expect("the socket answers");
    assert_eq!(reply.status(), 200);

    let _ = stop.send(());
    serving
        .await
        .expect("the serving task ends")
        .expect("the server stops cleanly with the Digest task running");
}

#[tokio::test]
async fn the_readiness_probe_reports_the_worker_leading_and_releases_it_on_shutdown() {
    let db = TestDb::new().await.expect("a test database");
    let server = Server::start(settings_for(&db))
        .await
        .expect("the server starts");
    let address = server.local_addr();
    let (stop, stopped) = oneshot::channel();
    let serving = tokio::spawn(server.serve(async move {
        let _ = stopped.await;
    }));

    // The worker elects itself on its first poll, so the probe reports the leader
    // once that has happened; the wait bounds a failure, not a duration.
    let client = reqwest::Client::new();
    let answers = Arc::new(std::sync::Mutex::new(Vec::new()));
    wait_until("the worker leads the running server", || {
        let client = &client;
        let answers = Arc::clone(&answers);
        async move {
            let body: serde_json::Value = client
                .get(format!("http://{address}/api/health/ready"))
                .send()
                .await
                .expect("the socket answers")
                .json()
                .await
                .expect("a JSON body");
            let leading = body["processor_leader"] == json!(true);
            answers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(body);
            leading
        }
    })
    .await;
    let body = {
        let answers = answers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        answers.last().cloned().expect("the probe answered")
    };
    assert_eq!(body["database"], json!(true), "{body}");

    let _ = stop.send(());
    serving
        .await
        .expect("the serving task ends")
        .expect("the server stops cleanly");

    // After the shutdown the lock is free again, so the next readiness probe any
    // process answers says no leader.
    assert!(
        processor_lock_is_free(&db).await,
        "the worker released its lock"
    );
}

#[tokio::test]
async fn a_shutdown_finishes_an_in_flight_request_and_stops_the_worker() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let db = TestDb::new().await.expect("a test database");
    let token = sign_in(&db, AccessLevel::Write, None).token;
    // The seam fires when the app takes a request, so the test knows the handler
    // holds an unfinished body rather than guessing it from yields.
    let arrived = Arc::new(Notify::new());
    let server = Server::start_with_request_signal(settings_for(&db), Some(Arc::clone(&arrived)))
        .await
        .expect("the server starts");
    let address = server.local_addr();
    let (stop, stopped) = oneshot::channel();
    let serving = tokio::spawn(server.serve(async move {
        let _ = stopped.await;
    }));

    let body = flakeradar_test_support::make_junit(&[("t", "passed")]);
    // Half the body is sent first, so the upload is still being read when the
    // shutdown starts: the handler finishes and answers.
    let head = format!(
        "POST /api/ingest?repo=o/r&commit_sha=a1 HTTP/1.1\r\nHost: {address}\r\n\
         X-API-Key: {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("the socket connects");
    stream
        .write_all(head.as_bytes())
        .await
        .expect("the request head is written");
    let (sent, rest) = body.split_at(body.len() / 2);
    stream.write_all(sent).await.expect("half the body is sent");
    // The signal is a permit the moment the app takes the request, so this waits
    // for the fact and not for a share of the CPU: the drain that follows starts
    // with the handler sitting on the second half of the upload.
    arrived.notified().await;

    let _ = stop.send(());
    stream
        .write_all(rest)
        .await
        .expect("the rest of the body is sent");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .expect("the response is read");
    let text = String::from_utf8_lossy(&response);
    assert!(text.starts_with("HTTP/1.1 202 Accepted"), "{text}");

    serving
        .await
        .expect("the serving task ends")
        .expect("the server stops cleanly");
    let reports: u64 = flakeradar_db::entities::reports::Entity::find()
        .count(db.connection())
        .await
        .expect("the Reports count");
    assert_eq!(reports, 1, "the in-flight upload was queued");
    assert!(
        processor_lock_is_free(&db).await,
        "the worker released its lock"
    );
}

/// A processor that dies on its first claim, so the worker loop ends without a stop.
#[derive(Debug)]
struct PanickingProcessor;

impl flakeradar::worker::ReportProcessor for PanickingProcessor {
    fn process_next(
        &self,
        _pool: sea_orm::DatabaseConnection,
        _settings: ProcessingSettings,
    ) -> BoxFuture<'static, Result<Option<ProcessOutcome>, DbError>> {
        Box::pin(async { panic!("the test's processor panics on its first claim") })
    }
}

#[tokio::test]
async fn a_stalled_upload_does_not_stop_serve_from_returning() {
    use tokio::io::AsyncWriteExt as _;

    let db = TestDb::new().await.expect("a test database");
    let token = sign_in(&db, AccessLevel::Write, None).token;
    // The seam fires when the app takes a request, so the test knows the upload
    // is in flight before it stops the server rather than guessing it from
    // yields: a stop that raced the request's arrival would find nothing to
    // drain and pass for the wrong reason.
    let arrived = Arc::new(Notify::new());
    let server = Server::start_with_request_signal(settings_for(&db), Some(Arc::clone(&arrived)))
        .await
        .expect("the server starts");
    let address = server.local_addr();
    let (stop, stopped) = oneshot::channel();
    let serving = tokio::spawn(server.serve(async move {
        let _ = stopped.await;
    }));

    let body = flakeradar_test_support::make_junit(&[("t", "passed")]);
    // Only the head and half the body are sent; the client never finishes the
    // upload, so the graceful drain ends only because of its own bound.
    let head = format!(
        "POST /api/ingest?repo=o/r&commit_sha=a1 HTTP/1.1\r\nHost: {address}\r\n\
         X-API-Key: {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("the socket connects");
    stream
        .write_all(head.as_bytes())
        .await
        .expect("the request head is written");
    let (sent, _rest) = body.split_at(body.len() / 2);
    stream.write_all(sent).await.expect("half the body is sent");
    arrived.notified().await;

    let _ = stop.send(());
    // The drain is bounded at the server's own `DRAIN_TIMEOUT`, so a client that
    // never finishes its upload cannot hold the process open. The clock is
    // paused so that bound costs no real time, and advanced once per poll until
    // the serving task ends: a timer the task registers after the first advance
    // — the drain's own, or the worker stop's — still crosses its deadline,
    // which a fixed number of yields did not guarantee under an instrumented
    // build. The real deadline is a hang guard rather than the outcome: without
    // it, a drain with no bound would park this test instead of failing it.
    tokio::time::pause();
    let hang_guard = Instant::now() + Duration::from_secs(10);
    while !serving.is_finished() {
        assert!(
            Instant::now() < hang_guard,
            "serve never returned past the drain bound: the stalled upload held it open"
        );
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
    }

    // Resume so the lock probe's fresh connection can acquire in real time.
    tokio::time::resume();
    serving
        .await
        .expect("the serving task ended")
        .expect("serve returns cleanly after abandoning the stalled drain");
    assert!(
        processor_lock_is_free(&db).await,
        "the worker released its lock despite the abandoned drain"
    );
}

#[tokio::test]
async fn an_idle_server_keeps_serving_past_the_drain_bound() {
    let db = TestDb::new().await.expect("a test database");
    let server = Server::start(settings_for(&db))
        .await
        .expect("the server starts");
    // The stop channel is never fired: the drain bound belongs to the shutdown,
    // so no amount of idle time may end `serve`.
    let (stop, stopped) = oneshot::channel::<()>();
    let serving = tokio::spawn(server.serve(async move {
        let _ = stopped.await;
    }));

    tokio::time::pause();
    for _ in 0..40 {
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
    }
    let ended_idle = serving.is_finished();
    tokio::time::resume();

    assert!(
        !ended_idle,
        "serve returned with no shutdown signal: the drain bound ran from start"
    );
    let _ = stop.send(());
    serving
        .await
        .expect("the serving task ends")
        .expect("the server stops cleanly");
}

#[tokio::test]
async fn a_worker_loop_that_died_makes_serve_return_an_error_and_release_the_lock() {
    use chrono::DateTime;
    use flakeradar::app::{AppState, build_app};
    use flakeradar::worker::{AdvisoryLock, ReportWorker, WorkerSettings};
    use flakeradar_db::{DbSettings, processing::ProcessingSettings};
    use flakeradar_test_support::FixedClock;
    use std::sync::Arc;
    use tokio::net::TcpListener;

    let db = TestDb::new().await.expect("a test database");
    let settings = settings_for(&db);
    let pool = db.connection().clone();
    let lock = Arc::new(AdvisoryLock::new(db.url(), DbSettings::default()));
    let worker = Arc::new(
        ReportWorker::new(
            pool.clone(),
            lock,
            ProcessingSettings {
                clock: Arc::new(FixedClock::new(
                    DateTime::parse_from_rfc3339("2026-10-20T09:00:00+00:00")
                        .expect("a fixed instant"),
                )),
                ..ProcessingSettings::default()
            },
            WorkerSettings {
                poll: Duration::from_millis(1),
                standby: Duration::from_millis(1),
                prune_interval: Duration::from_secs(3600),
                max_backoff: Duration::from_secs(30),
            },
        )
        .with_processor(Arc::new(PanickingProcessor)),
    );
    Arc::clone(&worker).start().await;
    let state = AppState::new(pool.clone(), Arc::new(settings)).expect("the state builds");
    let app = build_app(state.with_assets(flakeradar::assets::embedded()));
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("the socket binds");
    let server = Server::from_parts(listener, app, pool, worker).expect("the server assembles");

    // The processor panics on its first claim, so the worker loop ends without a
    // stop; serve must select on that and turn it into a process exit.
    let answer = server.serve(std::future::pending()).await;
    assert!(
        answer.is_err(),
        "a worker loop that died makes serve fail: {answer:?}"
    );
    wait_until("the lock is free after the dead worker", || async {
        processor_lock_is_free(&db).await
    })
    .await;
}

#[tokio::test]
async fn start_up_warns_when_listening_beyond_loopback_without_https_public_url() {
    let db = TestDb::empty().await.expect("a test database is available");
    let mut settings = settings_for(&db);
    settings.host = "0.0.0.0".to_owned();
    let logged = CapturedLog::during(async {
        let server = Box::pin(Server::start(settings))
            .await
            .expect("the server starts");
        drop(server);
    })
    .await;
    assert!(
        logged.contains("PUBLIC_URL is not https"),
        "a non-loopback listen with no https public URL warns: {logged}"
    );
    assert!(logged.contains("0.0.0.0"), "{logged}");

    let mut settings = settings_for(&db);
    settings.host = "0.0.0.0".to_owned();
    settings.public_url = PublicUrl::parse("http://flake.example.com");
    let logged = CapturedLog::during(async {
        let server = Box::pin(Server::start(settings))
            .await
            .expect("the server starts");
        drop(server);
    })
    .await;
    assert!(
        logged.contains("PUBLIC_URL is not https"),
        "plain http on a non-loopback listen warns: {logged}"
    );

    let mut settings = settings_for(&db);
    settings.host = "0.0.0.0".to_owned();
    settings.public_url = PublicUrl::parse("https://flake.example.com");
    let logged = CapturedLog::during(async {
        let server = Box::pin(Server::start(settings))
            .await
            .expect("the server starts");
        drop(server);
    })
    .await;
    assert!(
        !logged.contains("PUBLIC_URL is not https"),
        "https on a non-loopback listen does not warn: {logged}"
    );

    for url in [
        "HTTPS://Flake.Example.com",
        "https://flake.example.com:443",
        "HTTPS://Flake.Example.com:443",
    ] {
        let mut settings = settings_for(&db);
        settings.host = "0.0.0.0".to_owned();
        settings.public_url = PublicUrl::parse(url);
        let logged = CapturedLog::during(async {
            let server = Box::pin(Server::start(settings))
                .await
                .expect("the server starts");
            drop(server);
        })
        .await;
        assert!(
            !logged.contains("PUBLIC_URL is not https"),
            "{url} is https and does not warn: {logged}"
        );
        assert!(
            logged.contains("TRUSTED_PROXIES is empty"),
            "{url} is https and warns about the shared address: {logged}"
        );
    }

    let mut settings = settings_for(&db);
    settings.host = "127.0.0.1".to_owned();
    let logged = CapturedLog::during(async {
        let server = Box::pin(Server::start(settings))
            .await
            .expect("the server starts");
        drop(server);
    })
    .await;
    assert!(
        !logged.contains("PUBLIC_URL is not https"),
        "a loopback listen does not warn: {logged}"
    );
}

#[tokio::test]
async fn a_shutdown_writes_pending_refusal_counts_before_closing_the_pool() {
    let db = TestDb::new().await.expect("a test database");
    let settings = settings(&[
        ("FLAKERADAR_DATABASE_URL", db.url()),
        ("FLAKERADAR_HOST", "127.0.0.1"),
        ("FLAKERADAR_PORT", "0"),
        ("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1"),
    ]);
    let server = Server::start(settings).await.expect("the server starts");
    let address = server.local_addr();
    let (stop, stopped) = oneshot::channel();
    let serving = tokio::spawn(server.serve(async move {
        let _ = stopped.await;
    }));

    let client = reqwest::Client::new();
    for _ in 0..2 {
        let reply = client
            .get(format!("http://{address}/api/repos"))
            .header("x-api-key", "flkr_unknown")
            .header("x-forwarded-for", "192.0.2.90")
            .send()
            .await
            .expect("the socket answers");
        assert_eq!(reply.status(), 401);
    }
    let _ = stop.send(());
    serving
        .await
        .expect("the serving task ends")
        .expect("the server stops cleanly");

    let row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT count(*) AS total FROM audit_events \
             WHERE action = 'auth.refused' AND outcome = 'denied' \
             AND ip = '192.0.2.90' AND detail->>'suppressed' = '1'"
                .to_owned(),
        ))
        .await
        .expect("the count runs")
        .expect("one row");
    let total: i64 = sea_orm::TryGetable::try_get(&row, "", "total").expect("a total");
    assert_eq!(total, 1, "the shutdown flushed the pending count");
}

#[tokio::test]
async fn a_shutdown_drains_queued_denials_before_closing_the_pool() {
    let db = TestDb::new().await.expect("a test database");
    let one = make_project()
        .repo("acme/one")
        .project("default")
        .create(&db)
        .await;
    let two = make_project()
        .repo("acme/two")
        .project("default")
        .create(&db)
        .await;
    let _ = make_test_case(&one).name("one").create(&db).await;
    let test = make_test_case(&two).name("outside").create(&db).await;
    let token = sign_in(&db, AccessLevel::Read, Some(&["acme/one"])).token;
    let settings = settings(&[
        ("FLAKERADAR_DATABASE_URL", db.url()),
        ("FLAKERADAR_HOST", "127.0.0.1"),
        ("FLAKERADAR_PORT", "0"),
        ("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1"),
    ]);
    let server = Server::start(settings).await.expect("the server starts");
    let address = server.local_addr();
    let (stop, stopped) = oneshot::channel();
    let serving = tokio::spawn(server.serve(async move {
        let _ = stopped.await;
    }));

    let lock = db.connection().begin().await.expect("a transaction");
    let _ = lock
        .execute_unprepared("LOCK TABLE audit_events IN ACCESS EXCLUSIVE MODE")
        .await
        .expect("the lock");
    let client = reqwest::Client::new();
    for n in 0..3 {
        let reply = client
            .get(format!("http://{address}/api/tests/{}/history", test.id))
            .header("x-api-key", token.as_str())
            .header("x-forwarded-for", format!("192.0.2.{}", 110 + n))
            .send()
            .await
            .expect("the socket answers");
        assert_eq!(reply.status(), 404);
    }
    let db_ref = &db;
    wait_until(
        "the background worker waits on the Audit log",
        || async move {
            let row = db_ref
                .connection()
                .query_one_raw(sea_orm::Statement::from_string(
                    sea_orm::DbBackend::Postgres,
                    "SELECT count(*) AS total FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock'"
                        .to_owned(),
                ))
                .await
                .expect("the wait query runs")
                .expect("one row");
            let waiting: i64 = sea_orm::TryGetable::try_get(&row, "", "total").expect("a total");
            waiting > 0
        },
    )
    .await;

    let _ = stop.send(());
    lock.rollback().await.expect("unlocked");
    serving
        .await
        .expect("the serving task ends")
        .expect("the server stops cleanly");

    let row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "SELECT count(*) AS total FROM audit_events \
                 WHERE action = 'read.tests' AND outcome = 'denied' \
                 AND repo = 'acme/two' AND target = 'test:{}' AND ip LIKE '192.0.2.1%'",
                test.id
            ),
        ))
        .await
        .expect("the count runs")
        .expect("one row");
    let total: i64 = sea_orm::TryGetable::try_get(&row, "", "total").expect("a total");
    assert_eq!(total, 3, "the shutdown drained all queued denials");
}

/// The refusal shutdown runs before the Report worker's stop, so a stop that
/// waits on the database cannot push the pending counts past the budget.
#[tokio::test]
async fn a_shutdown_flushes_refusal_counts_before_the_report_worker_stops() {
    let db = TestDb::new().await.expect("a test database");
    let settings = settings(&[
        ("FLAKERADAR_DATABASE_URL", db.url()),
        ("FLAKERADAR_HOST", "127.0.0.1"),
        ("FLAKERADAR_PORT", "0"),
        ("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1"),
        ("FLAKERADAR_PRUNE_INTERVAL_SECONDS", "1"),
    ]);
    let server = Server::start(settings).await.expect("the server starts");
    let address = server.local_addr();
    let (stop, stopped) = oneshot::channel();
    let serving = tokio::spawn(server.serve(async move {
        let _ = stopped.await;
    }));

    let client = reqwest::Client::new();
    for _ in 0..2 {
        let reply = client
            .get(format!("http://{address}/api/repos"))
            .header("x-api-key", "flkr_unknown")
            .header("x-forwarded-for", "192.0.2.93")
            .send()
            .await
            .expect("the socket answers");
        assert_eq!(reply.status(), 401);
    }

    // The worker prunes every second now, and its next statement waits on this
    // lock, so its stop waits too.
    let lock = db.connection().begin().await.expect("a transaction");
    lock.execute_unprepared("LOCK TABLE reports IN ACCESS EXCLUSIVE MODE")
        .await
        .expect("the lock");
    let db_ref = &db;
    wait_until("the Report worker waits on the lock", || async move {
        let row = db_ref
            .connection()
            .query_one_raw(sea_orm::Statement::from_string(
                sea_orm::DbBackend::Postgres,
                "SELECT count(*) AS total FROM pg_stat_activity \
                     WHERE datname = current_database() AND wait_event_type = 'Lock'"
                    .to_owned(),
            ))
            .await
            .expect("the wait query runs")
            .expect("one row");
        let waiting: i64 = sea_orm::TryGetable::try_get(&row, "", "total").expect("a total");
        waiting > 0
    })
    .await;

    let _ = stop.send(());
    let flushed = "SELECT count(*) AS total FROM audit_events \
                   WHERE action = 'auth.refused' AND outcome = 'denied' \
                   AND ip = '192.0.2.93' AND detail->>'suppressed' = '1'";
    wait_until(
        "the refusal counts are flushed while the worker still stops",
        || async move {
            let row = db_ref
                .connection()
                .query_one_raw(sea_orm::Statement::from_string(
                    sea_orm::DbBackend::Postgres,
                    flushed.to_owned(),
                ))
                .await
                .expect("the count runs")
                .expect("one row");
            let total: i64 = sea_orm::TryGetable::try_get(&row, "", "total").expect("a total");
            total == 1
        },
    )
    .await;
    lock.rollback().await.expect("unlocked");
    serving
        .await
        .expect("the serving task ends")
        .expect("the server stops cleanly");
}

#[tokio::test]
async fn start_up_logs_when_a_provider_has_no_active_local_admin() {
    let db = TestDb::new().await.expect("a test database");
    db.connection()
        .execute_unprepared(
            "INSERT INTO users \
             (username, username_key, password_hash, access_level, all_repos, created_at, created_by_name) \
             VALUES ('fed-root', 'fed-root', NULL, 'admin', true, now(), 'test')",
        )
        .await
        .expect("a federated admin");
    let configured = settings(&[
        ("FLAKERADAR_DATABASE_URL", db.url()),
        ("FLAKERADAR_HOST", "127.0.0.1"),
        ("FLAKERADAR_PORT", "0"),
        ("FLAKERADAR_PUBLIC_URL", "https://flake.example.com"),
        ("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1"),
        ("FLAKERADAR_OIDC_ISSUER", "https://id.example.com"),
        ("FLAKERADAR_OIDC_CLIENT_ID", "flakeradar"),
        ("FLAKERADAR_OIDC_CLIENT_SECRET", "client-secret"),
    ]);
    let logged = CapturedLog::during(async {
        let server = Box::pin(Server::start(configured))
            .await
            .expect("the server starts with a provider and no local admin");
        drop(server);
    })
    .await;
    assert_eq!(
        logged
            .lines()
            .filter(|line| line.contains("no active local admin"))
            .count(),
        1,
        "a provider with no active local admin logs one error: {logged}"
    );

    db.connection()
        .execute_unprepared(
            "INSERT INTO users \
             (username, username_key, password_hash, access_level, all_repos, created_at, created_by_name) \
             VALUES ('local-root', 'local-root', 'stored-hash', 'admin', true, now(), 'test')",
        )
        .await
        .expect("a local admin");
    let configured = settings(&[
        ("FLAKERADAR_DATABASE_URL", db.url()),
        ("FLAKERADAR_HOST", "127.0.0.1"),
        ("FLAKERADAR_PORT", "0"),
        ("FLAKERADAR_PUBLIC_URL", "https://flake.example.com"),
        ("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1"),
        ("FLAKERADAR_OIDC_ISSUER", "https://id.example.com"),
        ("FLAKERADAR_OIDC_CLIENT_ID", "flakeradar"),
        ("FLAKERADAR_OIDC_CLIENT_SECRET", "client-secret"),
    ]);
    let logged = CapturedLog::during(async {
        let server = Box::pin(Server::start(configured))
            .await
            .expect("the server starts with a local admin");
        drop(server);
    })
    .await;
    assert!(
        !logged.contains("no active local admin"),
        "a local admin clears the start-up error: {logged}"
    );
}

#[tokio::test]
async fn an_unreadable_tracker_credential_fails_visibly_and_the_server_starts() {
    let db = TestDb::new().await.expect("a test database");
    let tracker = flakeradar_test_support::make_tracker()
        .name("Locked")
        .is_default(false)
        .credential("ghs_secret_token")
        .create(&db)
        .await;
    let logged = CapturedLog::during(async {
        let server = Box::pin(Server::start(settings_for(&db)))
            .await
            .expect("the server starts with an unreadable tracker credential");
        assert_ne!(server.local_addr().port(), 0);
        drop(server);
    })
    .await;
    let row = flakeradar_db::trackers::tracker_row(db.connection(), tracker.id)
        .await
        .expect("the Tracker reads")
        .expect("the Tracker exists");
    assert_eq!(
        row.last_error.as_deref(),
        Some("the stored credential cannot be decrypted")
    );
    assert!(
        logged.contains("stored Tracker credentials cannot be read"),
        "{logged}"
    );
}
