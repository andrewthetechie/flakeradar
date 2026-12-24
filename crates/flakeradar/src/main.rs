//! FlakeRadar entry point.
//!
//! The binary reads its command line and its settings, and either serves until it
//! is interrupted or answers one `healthcheck`. Everything it runs lives in the
//! `flakeradar` library, so the suite proves the path a deployment takes and only
//! the process edge is left here.

// Rust guideline compliant 2026-07-21

// cargo-llvm-cov sets `coverage_nightly` on nightly; see `lib.rs`.
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

use std::io::Write as _;
use std::process::ExitCode;

use anyhow::Context as _;
use clap::Parser as _;
use flakeradar::{
    cli::{
        AdminCommand, Cli, Command, TrackerCommand, admin_create, admin_reset_password,
        healthcheck, read_password, read_plugin_token, tracker_check,
        validate_tracker_check_inputs,
    },
    server::Server,
    settings::Settings,
    telemetry::{
        env_filter,
        export::{self, Telemetry},
        init_tracing,
    },
};

/// The allocator musl builds run with.
///
/// musl's own allocator serializes badly under the multi-threaded runtime, and a
/// musl build is what the container image runs. Other targets keep the system
/// allocator.
#[cfg(all(target_os = "linux", target_env = "musl"))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

// Process start-up, environment access and signal wiring are outside what a test
// process can run, so the coverage policy excludes them.
#[cfg_attr(coverage_nightly, coverage(off))]
fn main() -> ExitCode {
    let cli = Cli::parse();
    let action = cli.action();
    // `serve` installs its own subscriber, which needs the settings first.
    if !matches!(action, Command::Serve) {
        init_tracing();
    }
    let outcome = match action {
        Command::Tracker { command } => return tracker(command),
        Command::Serve => serve(),
        Command::Healthcheck => health_check(),
        Command::Admin { command } => admin(command),
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // The subscriber is installed first, so a failure reaches the log
            // rather than a bare exit status.
            tracing::error!(
                name: "server.exited",
                error = ?error,
                "flakeradar exited with a failure",
            );
            ExitCode::FAILURE
        }
    }
}

/// Reads the settings, starts the export and serves until interrupted.
#[cfg_attr(coverage_nightly, coverage(off))]
fn serve() -> anyhow::Result<()> {
    // What the settings warn about is printed before the subscriber that
    // depends on them exists.
    let early = Telemetry::off().dispatch(env_filter(), std::io::stdout);
    let started = tracing::dispatcher::with_default(&early, || {
        let settings = Settings::from_env().context("reading the settings")?;
        let telemetry =
            Telemetry::start(&settings.telemetry).context("starting the telemetry export")?;
        anyhow::Ok((settings, telemetry))
    });
    let (settings, telemetry) = match started {
        Ok(started) => started,
        Err(error) => {
            // So that `main` can log the failure.
            init_tracing();
            return Err(error);
        }
    };
    export::install(&telemetry);
    runtime()?.block_on(async move {
        let server = Server::start_with_telemetry(settings, telemetry).await?;
        server.serve(shutdown_signal()).await
    })
}

/// Reads the settings and polls `/api/health` once.
///
/// It loads the settings the way the server does, so the probe follows the same
/// `FLAKERADAR_PORT`, but it neither touches the database nor authenticates: a
/// container must be able to tell whether its process serves without a working
/// database, and `/api/health` answers before the pool is ready.
#[cfg_attr(coverage_nightly, coverage(off))]
fn health_check() -> anyhow::Result<()> {
    let settings = Settings::from_env().context("reading the settings")?;
    runtime()?.block_on(healthcheck(&settings))
}

/// Runs one `admin` command, reading the password from a no-echo prompt or
/// standard input.
#[cfg_attr(coverage_nightly, coverage(off))]
fn admin(command: AdminCommand) -> anyhow::Result<()> {
    let settings = Settings::from_env().context("reading the settings")?;
    let password = read_password()?;
    runtime()?.block_on(async move {
        match command {
            AdminCommand::Create { username } => {
                admin_create(&settings, &username, &password).await
            }
            AdminCommand::ResetPassword {
                username,
                clear_2fa,
            } => admin_reset_password(&settings, &username, &password, clear_2fa).await,
        }
    })
}

/// Writes one line to standard output.
#[cfg_attr(coverage_nightly, coverage(off))]
fn print_line(message: impl std::fmt::Display) {
    let _ = writeln!(std::io::stdout().lock(), "{message}");
}

/// Writes one line to standard error.
#[cfg_attr(coverage_nightly, coverage(off))]
fn print_error(message: impl std::fmt::Display) {
    let _ = writeln!(std::io::stderr().lock(), "{message}");
}

/// Runs one `tracker` command and maps its result to an exit code.
///
/// Input errors exit 2, a failed contract check exits 1, and a passing check
/// exits 0. The warning is printed before the token prompt or any request.
#[cfg_attr(coverage_nightly, coverage(off))]
fn tracker(command: TrackerCommand) -> ExitCode {
    let TrackerCommand::Check { url, destination } = command;
    let url = match validate_tracker_check_inputs(&url, &destination) {
        Ok(url) => url,
        Err(error) => {
            print_error(format!("error: {error}"));
            return ExitCode::from(2);
        }
    };
    print_line(format!(
        "This command creates real issues in Destination \"{destination}\" at {url}. \
         FlakeRadar does not delete them."
    ));
    let token = match read_plugin_token() {
        Ok(token) => token,
        Err(error) => {
            print_error(format!("error: {error:#}"));
            return ExitCode::from(2);
        }
    };
    let outcome = runtime().and_then(|runtime| {
        runtime
            .block_on(tracker_check(&url, &destination, &token))
            .map_err(anyhow::Error::msg)
    });
    let report = match outcome {
        Ok(report) => report,
        Err(error) => {
            print_error(format!("error: {error:#}"));
            return ExitCode::from(2);
        }
    };
    for line in &report.lines {
        print_line(line);
    }
    let name = report.plugin_name.as_deref().unwrap_or(&url);
    if let Some(failure) = &report.failure {
        print_line(failure);
        print_line(format!(
            "FAILED: {name} did not pass the tracker plugin contract"
        ));
        return ExitCode::from(1);
    }
    print_line(format!(
        "PASS: {name} implements FlakeRadar tracker plugin contract v1"
    ));
    ExitCode::SUCCESS
}

/// A multi-threaded runtime with a worker per core, as the server runs.
#[cfg_attr(coverage_nightly, coverage(off))]
fn runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")
}

/// Resolves on Ctrl-C, or on SIGTERM where the platform has it.
///
/// The serve loop stops accepting requests and then stops the worker, so a
/// request in flight finishes. Signal wiring is the one part of the process a
/// test cannot run, so the coverage policy excludes it.
#[cfg_attr(coverage_nightly, coverage(off))]
async fn shutdown_signal() {
    let ctrl_c = async {
        // A failure to listen must not shut the server down at once, so it is
        // logged and the other arm is left to stop the process, the way the
        // SIGTERM arm below handles one.
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(
                name: "server.signal_failed",
                error = %error,
                "listening for Ctrl-C failed",
            );
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut stream) => {
                let _ = stream.recv().await;
            }
            Err(error) => {
                tracing::error!(
                    name: "server.signal_failed",
                    error = %error,
                    "listening for SIGTERM failed",
                );
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}
