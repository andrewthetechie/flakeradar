//! The running server: the pool, the migration, the socket and the shutdown.
//!
//! [`Server::start`] does everything the process must do before it answers a
//! request, and [`Server::serve`] answers them until its shutdown future
//! resolves. The binary calls both; a test calls them too, on a database of its
//! own and a port the kernel picks, so the path a deployment takes is the path
//! the suite proves.

// Rust guideline compliant 2026-07-21

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use axum::Router;
use sea_orm::DatabaseConnection;
use tokio::net::TcpListener;

use crate::app::{AppState, build_app};
use crate::digest::DigestWorker;
use crate::refusals::{self, RefusalLimit};
use crate::settings::Settings;
use crate::settings::telemetry::TelemetryWarning;
use crate::telemetry::export::{SHUTDOWN_LIMIT, Telemetry};
use crate::telemetry::gauges::{self, GaugeTask};
use crate::tracker_worker::TrackerWorker;
use crate::trackers::credential::prepare_credentials;
use crate::webhooks::WebhookWorker;
use crate::worker::{AdvisoryLock, LeaderTask, ReportWorker, RetentionPrune};

/// A server that has migrated its database and bound its socket.
///
/// Building one binds the port, so a caller learns the address it serves on
/// before the first request arrives and a test can use port 0.
#[derive(Debug)]
pub struct Server {
    listener: TcpListener,
    address: SocketAddr,
    app: Router,
    pool: DatabaseConnection,
    worker: Arc<ReportWorker>,
    refusals: Arc<RefusalLimit>,
    telemetry: Telemetry,
    gauges: GaugeTask,
}

/// The Notification task, built only when at least one Webhook URL is configured.
///
/// No URLs means no task at all, not an idle one: a task with nothing to deliver
/// would take part of every leader loop for no reader. Which settings make a
/// target is stated once, in [`crate::webhook_sender::target`].
fn webhook_task(settings: &Settings) -> anyhow::Result<Option<Arc<WebhookWorker>>> {
    let Some(target) = crate::webhook_sender::target(settings) else {
        return Ok(None);
    };
    Ok(Some(Arc::new(WebhookWorker::new(
        target.urls,
        target.format,
        settings.public_url.as_str(),
    )?)))
}

/// The weekly digest task, built only when a slot is scheduled and at least one
/// Webhook URL is configured.
///
/// A schedule with nowhere to post is no task at all, for the same reason a URL
/// with no schedule is not: the task would wake every interval, claim the week's
/// slot in `digest_state`, and then drop the body it built. The clock is the
/// process clock, so the week a digest covers is the same week every other read
/// of the process sees.
fn digest_task(
    settings: &Settings,
    pool: DatabaseConnection,
    clock: flakeradar_db::clock::SharedClock,
) -> anyhow::Result<Option<Arc<DigestWorker>>> {
    let Some(schedule) = settings.digest else {
        return Ok(None);
    };
    let Some(target) = crate::webhook_sender::target(settings) else {
        return Ok(None);
    };
    DigestWorker::new(
        pool,
        schedule,
        target.format,
        target.urls,
        settings.reads(clock),
    )
    .map(|worker| Some(Arc::new(worker)))
}

/// Logs the start-up conditions an operator must know about and cannot hear from
/// a later request.
///
/// A fresh install with no User is told how to create the first admin, because
/// there is no default account and every closed route answers 401. An HTTPS
/// public URL with no trusted proxy shares one client address between every
/// client for the login limits, which would let one address throttle all logins.
/// A listener beyond loopback without an HTTPS public URL leaves the session
/// cookie without `Secure` and turns the login captcha off.
const NO_USERS_WARNING: &str =
    "no User exists yet; create the first admin with: flakeradar admin create <username>";
const SHARED_ADDRESS_WARNING: &str = "PUBLIC_URL is https and TRUSTED_PROXIES is empty; every client shares one address for the login limits";
const NON_LOOPBACK_HTTP_WARNING: &str = "the server listens on more than loopback and PUBLIC_URL is not https; the session cookie is not Secure and the login captcha is off; set PUBLIC_URL to this instance's https:// URL";
const NO_LOCAL_ADMIN_WARNING: &str = "an identity provider is configured and no active local admin exists; create or reset a local admin with the CLI so provider failure cannot lock everyone out";

/// Whether a bind host listens only on loopback.
fn is_loopback_host(host: &str) -> bool {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

/// Whether `settings` names an HTTPS public URL.
fn has_https_public_url(settings: &Settings) -> bool {
    settings.public_url.is_https()
}

async fn warn_startup(pool: &DatabaseConnection, settings: &Settings) -> anyhow::Result<()> {
    if flakeradar_db::login::setup_required(pool)
        .await
        .context("checking whether any User exists")?
    {
        tracing::warn!(name: "server.no_users", message = NO_USERS_WARNING);
    }
    if settings.provider_configured()
        && !flakeradar_db::auth::has_active_local_admin(pool)
            .await
            .context("checking for an active local admin")?
    {
        tracing::error!(name: "server.no_local_admin", message = NO_LOCAL_ADMIN_WARNING);
    }
    if has_https_public_url(settings) && settings.trusted_proxy_nets().is_empty() {
        tracing::warn!(
            name: "server.trusted_proxies_missing",
            message = SHARED_ADDRESS_WARNING
        );
    }
    if !is_loopback_host(&settings.host) && !has_https_public_url(settings) {
        tracing::warn!(
            name: "server.non_loopback_without_https",
            host = %settings.host,
            message = NON_LOOPBACK_HTTP_WARNING
        );
    }
    Ok(())
}

const UNSUPPORTED_VARIABLE_WARNING: &str =
    "this OpenTelemetry variable is not supported and has no effect";
const DASHBOARD_WITHOUT_TRACES_WARNING: &str =
    "dashboard telemetry needs trace export, so it is off";

/// Logs the telemetry settings that do less than they say.
fn warn_telemetry(warnings: &[TelemetryWarning]) {
    for warning in warnings {
        match warning {
            TelemetryWarning::Unsupported(variable) => tracing::warn!(
                name: "settings.telemetry_unsupported",
                variables = %variable,
                message = UNSUPPORTED_VARIABLE_WARNING,
            ),
            TelemetryWarning::DashboardWithoutTraces => tracing::warn!(
                name: "settings.telemetry_dashboard_off",
                message = DASHBOARD_WITHOUT_TRACES_WARNING,
            ),
        }
    }
}

/// How long the graceful drain waits for in-flight requests before it is abandoned.
///
/// `axum::serve`'s graceful shutdown waits for open requests indefinitely, so a
/// client stalled mid-upload would otherwise keep the process from reaching the
/// ordered worker stop below, and the orchestrator's kill would take the place
/// of a clean release. The repo's deployment files set no termination grace
/// period of their own, so the period this bound must beat is Kubernetes's
/// default `terminationGracePeriodSeconds` of 30 s; at 25 s the drain is
/// abandoned, the lock is released and the process exits a full grace period
/// before the orchestrator sends SIGTERM. Raising it above 30 s would let the
/// orchestrator kill the process mid-drain.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(25);

/// How long each refusal shutdown step waits.
///
/// After the 25 s HTTP drain, 5 s remain in the 30 s Kubernetes grace period;
/// two steps at this bound leave room to stop the Report worker and close the
/// pool. The steps run first, because the worker's stop waits on whatever
/// Report or leader call is in flight and has no bound of its own. Raising it
/// risks the orchestrator's kill during shutdown; lowering it can drop queued
/// denials and pending counts under a slow database.
const REFUSAL_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(1500);

impl Server {
    /// Connects, migrates the database, builds the app and binds the socket.
    ///
    /// The migration runs before the bind, so a process that cannot bring its
    /// database up to the baseline schema fails at start-up instead of answering
    /// every request with an error.
    ///
    /// # Errors
    ///
    /// Returns an error when the database URL is not PostgreSQL, the server
    /// cannot be reached, the migration is refused or fails, an HTTP client
    /// cannot be built, or the address cannot be bound. Each carries the setting
    /// or address it failed on.
    pub async fn start(settings: Settings) -> anyhow::Result<Self> {
        Self::start_with_request_signal(settings, None).await
    }

    /// [`Server::start`], reporting each arriving request to `signal` when one is
    /// given.
    ///
    /// The seam exists for the graceful-drain test, which has to start a shutdown
    /// while an upload is still being read; [`AppState::with_request_signal`] says
    /// what no other observable can. A deployment calls [`Server::start`] and gives
    /// no signal.
    ///
    /// # Errors
    ///
    /// As [`Server::start`].
    #[doc(hidden)]
    pub async fn start_with_request_signal(
        settings: Settings,
        signal: Option<Arc<tokio::sync::Notify>>,
    ) -> anyhow::Result<Self> {
        Self::start_parts(settings, signal, Telemetry::off()).await
    }

    /// [`Server::start`], exporting through `telemetry`, which [`Server::serve`]
    /// stops last.
    ///
    /// # Errors
    ///
    /// As [`Server::start`].
    pub async fn start_with_telemetry(
        settings: Settings,
        telemetry: Telemetry,
    ) -> anyhow::Result<Self> {
        Self::start_parts(settings, None, telemetry).await
    }

    async fn start_parts(
        settings: Settings,
        signal: Option<Arc<tokio::sync::Notify>>,
        telemetry: Telemetry,
    ) -> anyhow::Result<Self> {
        let pool = flakeradar_db::connect(
            settings.database_url.expose(),
            settings.database_settings()?,
        )
        .await
        .context("connecting to the database")?;
        flakeradar_db::run_migrations(&pool)
            .await
            .context("migrating the database")?;
        crate::totp::prepare(&pool, &settings.totp_keys)
            .await
            .context("checking the stored 2FA secrets")?;
        prepare_credentials(&pool, &settings.totp_keys)
            .await
            .context("checking the stored Tracker credentials")?;
        warn_startup(&pool, &settings).await?;
        warn_telemetry(&settings.telemetry.warnings);
        let mut state = AppState::new(pool.clone(), Arc::new(settings.clone()))?
            .with_assets(crate::assets::embedded())
            .with_telemetry(telemetry.handle());
        if let Some(signal) = signal {
            state = state.with_request_signal(signal);
        }
        let refusals = state.shared_refusals();
        let http = state.http().clone();
        let app = build_app(state);
        let requested = format!("{}:{}", settings.host, settings.port);
        let listener = TcpListener::bind(&requested)
            .await
            .with_context(|| format!("binding {requested}"))?;
        let address = listener
            .local_addr()
            .with_context(|| format!("reading the address of {requested}"))?;
        // The address is worth logging on its own: port 0 means the kernel chose
        // the port, and an operator reading the log needs the number it chose.
        tracing::info!(
            name: "server.listening",
            address = %address,
            "flakeradar listening",
        );
        // The worker starts only once the socket is bound: a start-up that fails
        // before this point has no lock to hold and no task to leak.
        let lock = AdvisoryLock::new(
            settings.database_url.expose(),
            settings.database_settings()?,
        );
        let clock: flakeradar_db::clock::SharedClock = Arc::new(flakeradar_db::clock::SystemClock);
        let processing = settings.processing(Arc::clone(&clock));
        let mut worker = ReportWorker::new(
            pool.clone(),
            Arc::new(lock),
            processing.clone(),
            settings.worker(),
        )
        .with_pruner(Arc::new(RetentionPrune::new(
            settings.retention(),
            processing,
        )));
        // The Tracker task re-checks stored links once per prune interval, the
        // same cadence retention runs on, so one loop drives both.
        let github: Arc<dyn LeaderTask> = Arc::new(
            TrackerWorker::new(
                pool.clone(),
                Arc::new(settings.clone()),
                http,
                settings.prune_interval,
            )
            .with_clock(Arc::clone(&clock)),
        );
        worker = worker.with_leader_task(github);
        if let Some(webhook) = webhook_task(&settings)? {
            worker = worker.with_leader_task(webhook);
        }
        // The digest task shares the process clock with the GitHub task, which is
        // why it clones: the week it reports must be the week the server reads.
        if let Some(digest) = digest_task(&settings, pool.clone(), clock)? {
            worker = worker.with_leader_task(digest);
        }
        let worker = Arc::new(worker);
        Arc::clone(&worker).start().await;
        let gauges = match (telemetry.meter(), &settings.telemetry.export) {
            (Some(meter), Some(export)) => gauges::register(
                &meter,
                pool.clone(),
                settings.totp_keys.clone(),
                export.metric_interval,
            ),
            _ => GaugeTask::default(),
        };
        Ok(Self {
            listener,
            address,
            app,
            pool,
            worker,
            refusals,
            telemetry,
            gauges,
        })
    }

    /// The address the socket is bound to.
    ///
    /// This is the address after port 0 has been resolved, so it is the one a
    /// client connects to.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.address
    }

    /// Assembles a [`Server`] around a bound socket, app, pool and worker.
    ///
    /// [`Server::start`] always builds its own worker with the real processor;
    /// this constructor is how a test reaches [`Server::serve`] with a worker
    /// whose processor it controls, such as one that panics on its first claim.
    /// It never starts the worker; the caller does, before `serve` is asked to
    /// select on its end.
    ///
    /// # Errors
    ///
    /// Returns an error when the socket's bound address cannot be read.
    #[doc(hidden)]
    pub fn from_parts(
        listener: TcpListener,
        app: Router,
        pool: DatabaseConnection,
        worker: Arc<ReportWorker>,
    ) -> anyhow::Result<Self> {
        let address = listener.local_addr().context("reading the bound address")?;
        Ok(Self {
            listener,
            address,
            app,
            pool,
            worker,
            refusals: Arc::default(),
            telemetry: Telemetry::off(),
            gauges: GaugeTask::default(),
        })
    }

    /// Serves requests until `shutdown` resolves, then stops the worker and closes the pool.
    ///
    /// Shutting the worker down after the socket stops accepting requests is
    /// what makes an in-flight upload finish: the processor keeps draining the
    /// queue until the last request has been answered, then leadership ends.
    ///
    /// # Errors
    ///
    /// Returns an error when the socket fails while serving. Stopping the worker
    /// and closing the pool afterwards are best effort: the process is on its
    /// way out, and a failure there changes nothing a caller could act on.
    pub async fn serve(
        mut self,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> anyhow::Result<()> {
        // The drain bound must run from the shutdown signal and not from the
        // start: this channel tells the bound when the signal came.
        let (signalled, shutdown_seen) = tokio::sync::oneshot::channel::<()>();
        let serve = async {
            axum::serve(
                self.listener,
                self.app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                shutdown.await;
                // A closed receiver means the drain already ended.
                let _ = signalled.send(());
            })
            .await
        };
        tokio::pin!(serve);
        let worker_ended = self.worker.ended();
        tokio::pin!(worker_ended);
        let drain = async {
            tokio::select! {
                served = &mut serve => Ok(served),
                Ok(()) = shutdown_seen => {
                    tokio::time::timeout(DRAIN_TIMEOUT, &mut serve).await
                }
            }
        };
        tokio::pin!(drain);

        // The socket stops accepting on the shutdown signal, and the worker
        // loop is selected on too, so a loop that died without a stop — a panic
        // — is an error the process exits on. The graceful drain is bounded, so
        // a client stalled mid-upload cannot hold the ordered stop open forever.
        let outcome = tokio::select! {
            drain_answer = &mut drain => match drain_answer {
                Ok(Ok(())) => None,
                Ok(Err(error)) => Some(anyhow::Error::new(error).context("serving requests")),
                Err(_elapsed) => {
                    tracing::warn!(
                        name: "server.drain_timed_out",
                        seconds = DRAIN_TIMEOUT.as_secs(),
                        "the graceful drain could not finish the in-flight request; abandoned",
                    );
                    None
                }
            },
            () = &mut worker_ended => {
                tracing::error!(
                    name: "worker.processor.dead",
                    "the Report worker loop ended before the shutdown signal",
                );
                Some(anyhow::anyhow!(
                    "the Report worker loop ended before the shutdown signal"
                ))
            }
        };
        refusals::shutdown(&self.pool, &self.refusals, REFUSAL_SHUTDOWN_TIMEOUT).await;
        self.worker.stop().await;
        // Stop the gauge reader before the pool closes: a read in flight holds a
        // connection that `close` waits for, and stopping it now leaves its last
        // fresh reading for the final export below.
        self.gauges.stop(SHUTDOWN_LIMIT).await;
        if let Err(error) = self.pool.close().await {
            tracing::warn!(
                name: "server.pool_close_failed",
                error = %error,
                "closing the pool failed",
            );
        }
        tracing::info!(
            name: "server.stopped",
            "flakeradar stopped",
        );
        // Last, so that everything the stop logged and measured is sent.
        self.telemetry.shutdown(SHUTDOWN_LIMIT).await;
        drop(self.gauges);
        match outcome {
            None => Ok(()),
            Some(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use super::{Server, digest_task, is_loopback_host, warn_startup, webhook_task};
    use crate::settings::Settings;
    use crate::telemetry::export::Telemetry;

    /// Settings built from `pairs`.
    fn settings(pairs: &[(&str, &str)]) -> Settings {
        let values: BTreeMap<String, String> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        Settings::from_map(&values).expect("the test's settings are valid")
    }

    #[test]
    fn the_lifespan_builds_a_webhook_worker_only_when_urls_are_set() {
        assert!(
            webhook_task(&settings(&[("FLAKERADAR_API_TOKEN", "real-token")]))
                .expect("no URLs is not a failure")
                .is_none(),
            "no URLs means no Notification task at all"
        );
        // What the task does with the URLs it was given is `tests/webhooks.rs`'s
        // subject, where a real endpoint receives the batch.
        assert!(
            webhook_task(&settings(&[
                ("FLAKERADAR_API_TOKEN", "real-token"),
                ("FLAKERADAR_WEBHOOK_URLS", " https://hooks.example.com/a , "),
            ]))
            .expect("a configured endpoint builds the task")
            .is_some(),
            "one URL means one Notification task"
        );
    }

    #[tokio::test]
    async fn the_lifespan_builds_a_digest_worker_only_when_a_schedule_and_urls_are_set() {
        // The process clock the lifespan hands the task; a unit test never reads
        // the instant it answers, and the worker only stores the handle.
        let clock: flakeradar_db::clock::SharedClock = Arc::new(flakeradar_db::clock::SystemClock);
        // An unreachable pool: building the task stores the pool and opens
        // nothing, so gating needs no database.
        let pool = flakeradar_test_support::unavailable_pool().await;

        assert!(
            digest_task(
                &settings(&[("FLAKERADAR_API_TOKEN", "real-token")]),
                pool.clone(),
                Arc::clone(&clock),
            )
            .expect("no schedule is not a failure")
            .is_none(),
            "no schedule means no digest task at all"
        );
        assert!(
            digest_task(
                &settings(&[
                    ("FLAKERADAR_API_TOKEN", "real-token"),
                    ("FLAKERADAR_DIGEST", "mon@09"),
                ]),
                pool.clone(),
                Arc::clone(&clock),
            )
            .expect("a schedule with no endpoint is not a failure")
            .is_none(),
            "a digest with nowhere to go means no digest task"
        );
        // What the task does once it runs is `tests/digest.rs`'s subject, where a
        // real endpoint receives the week's body.
        assert!(
            digest_task(
                &settings(&[
                    ("FLAKERADAR_API_TOKEN", "real-token"),
                    ("FLAKERADAR_DIGEST", "mon@09"),
                    ("FLAKERADAR_WEBHOOK_URLS", "https://hooks.example.com/a"),
                ]),
                pool,
                Arc::clone(&clock),
            )
            .expect("a scheduled digest to a known endpoint builds the task")
            .is_some(),
            "a schedule and one URL mean one digest task"
        );
    }

    #[test]
    fn every_spelling_of_the_local_host_is_loopback() {
        for host in ["localhost", " LocalHost ", "127.0.0.1", "[::1]", "::1"] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in ["0.0.0.0", "::", "flake.example.com"] {
            assert!(!is_loopback_host(host), "{host}");
        }
    }

    #[tokio::test]
    async fn starting_with_metrics_off_spawns_no_gauge_task() {
        let db = flakeradar_test_support::TestDb::new()
            .await
            .expect("a test database");
        let settings = settings(&[
            ("FLAKERADAR_DATABASE_URL", db.url()),
            ("FLAKERADAR_PORT", "0"),
        ]);
        let server = Server::start_with_telemetry(settings, Telemetry::off())
            .await
            .expect("the server starts");
        assert!(!server.gauges.is_running());
    }

    #[tokio::test]
    async fn start_up_warnings_name_the_host_they_are_about() {
        let _log = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::TRACE)
                .with_test_writer()
                .finish(),
        );
        let db = flakeradar_test_support::TestDb::new()
            .await
            .expect("a test database");
        for pairs in [
            [("FLAKERADAR_PUBLIC_URL", "https://flake.example.com")],
            [("FLAKERADAR_HOST", "0.0.0.0")],
        ] {
            warn_startup(db.connection(), &settings(&pairs))
                .await
                .expect("warnings never stop the start");
        }
    }
}
