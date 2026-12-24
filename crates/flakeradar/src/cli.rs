//! The binary's command line.
//!
//! One binary serves the API, and the same binary answers `healthcheck` for a
//! container probe and `--version` for a release check. [`Cli`] is the parsed
//! command line and [`healthcheck`] is the probe itself, kept out of `main` so a
//! test can run it against a listener on a loopback port.

// Rust guideline compliant 2026-07-21

use std::io::IsTerminal as _;
use std::io::Read as _;
use std::time::Duration;

use anyhow::Context as _;
use clap::{Parser, Subcommand};
use flakeradar_core::auth::{AccessLevel, Caller, PASSWORD_MAX_BYTES, validate_password};
use flakeradar_db::clock::{Clock as _, SystemClock};
use reqwest::StatusCode;

use crate::password::Passwords;
use crate::settings::{DEFAULT_HOST, Secret, Settings};
use crate::trackers::http::Http;
use crate::trackers::plugin::{
    CheckReport, PluginApi, check_plugin, valid_destination, validate_plugin_url,
};

/// How long a `healthcheck` waits for its answer.
///
/// The image's `HEALTHCHECK` allows three seconds per probe, so the client gives
/// up inside that window and the probe fails rather than hanging.
pub const HEALTHCHECK_TIMEOUT: Duration = Duration::from_secs(2);

/// The path a `healthcheck` asks for.
pub const HEALTH_PATH: &str = "/api/health";

/// The address an IPv6 wildcard host is reached by from the same machine.
const LOOPBACK_V6: &str = "::1";

/// What the command line asked the binary to do.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum Command {
    /// Serve the API, the MCP endpoint and the embedded dashboard.
    Serve,
    /// Check that a running server answers `GET /api/health`.
    Healthcheck,
    /// Manage Users in the database.
    Admin {
        /// The admin action to run.
        #[command(subcommand)]
        command: AdminCommand,
    },
    /// Check Tracker plugins and their contract.
    Tracker {
        /// The tracker action to run.
        #[command(subcommand)]
        command: TrackerCommand,
    },
}

/// The `flakeradar tracker` actions.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum TrackerCommand {
    /// Run the plugin contract check against an address.
    #[command(
        long_about = "Run the plugin contract check against an address.\n\nReads the plugin token from a hidden prompt, or from the first line of standard input when stdin is not a terminal. Never from an argument."
    )]
    Check {
        /// The plugin base URL.
        url: String,
        /// The Destination the check creates its real issues in.
        #[arg(long)]
        destination: String,
    },
}

/// The `flakeradar admin` actions.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum AdminCommand {
    /// Create a User in the database.
    Create {
        /// The User's username.
        username: String,
    },
    /// Set a User's password, and optionally clear their second factor.
    ResetPassword {
        /// The User's username.
        username: String,
        /// Also clear the User's second factor.
        #[arg(long)]
        clear_2fa: bool,
    },
}

/// The parsed command line.
///
/// With no subcommand the binary serves, which is how `docker run` starts it and
/// how the image's entrypoint runs it.
#[derive(Debug, Parser)]
#[command(
    name = "flakeradar",
    version,
    about = "Self-hosted flaky-test and flaky-job detection"
)]
pub struct Cli {
    /// The subcommand to run; serving when none is named.
    #[command(subcommand)]
    pub command: Option<Command>,
}

impl Cli {
    /// The action the command line asks for, serving when it named none.
    #[must_use]
    pub fn action(&self) -> Command {
        self.command.clone().unwrap_or(Command::Serve)
    }
}

/// The URL a healthcheck polls for `settings`' host and port.
///
/// A wildcard or empty host is not an address a client can connect to, so it is
/// reached through loopback: the probe runs inside the same container or on the
/// same machine, which is the only caller.
#[must_use]
pub fn healthcheck_url(settings: &Settings) -> String {
    let host = settings.host.trim();
    let host = match host {
        "" | "0.0.0.0" => DEFAULT_HOST,
        "::" | "[::]" => LOOPBACK_V6,
        other => other
            .strip_prefix('[')
            .and_then(|bare| bare.strip_suffix(']'))
            .unwrap_or(other),
    };
    let authority = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    format!("http://{authority}:{}{HEALTH_PATH}", settings.port)
}

/// Polls `GET /api/health` on the settings' port and refuses anything but a 200.
///
/// The probe reads no database and sends no token: `/api/health` needs neither,
/// so the answer says whether the process is serving rather than whether its
/// database is ready.
///
/// # Errors
///
/// Returns an error naming the URL when the request cannot be made, and one
/// naming the URL and the status when the answer is not a 200.
pub async fn healthcheck(settings: &Settings) -> anyhow::Result<()> {
    let url = healthcheck_url(settings);
    let response = reqwest::Client::new()
        .get(&url)
        .timeout(HEALTHCHECK_TIMEOUT)
        .send()
        .await
        .with_context(|| format!("requesting {url}"))?;
    let status = response.status();
    if status == StatusCode::OK {
        return Ok(());
    }
    anyhow::bail!("{url} answered {status}")
}

/// Reads one password from a no-echo prompt on a terminal or one line from
/// standard input.
///
/// # Errors
///
/// Returns an error when standard input cannot be read or the terminal prompt
/// cannot be shown.
pub fn read_password() -> anyhow::Result<String> {
    if std::io::stdin().is_terminal() {
        let first = rpassword::prompt_password("Password: ")
            .context("reading the password without echo")?;
        let second = rpassword::prompt_password("Confirm password: ")
            .context("reading the password confirmation without echo")?;
        if first != second {
            anyhow::bail!("passwords do not match");
        }
        return Ok(first);
    }
    let mut line = String::new();
    let mut stdin = std::io::stdin().take((PASSWORD_MAX_BYTES as u64) + 2);
    let _ = stdin
        .read_to_string(&mut line)
        .context("reading the password from standard input")?;
    let first = line.lines().next().unwrap_or_default();
    Ok(first.to_owned())
}

/// Reads a plugin token from a hidden prompt or one line of standard input.
///
/// The token is never accepted as an argument. Standard input is the CI path;
/// a terminal gets a no-echo prompt.
///
/// # Errors
///
/// Returns an error when standard input cannot be read, the terminal prompt
/// cannot be shown or the token is empty, too long or contains a control
/// character.
pub fn read_plugin_token() -> anyhow::Result<String> {
    let token = if std::io::stdin().is_terminal() {
        rpassword::prompt_password("Plugin token: ")
            .context("reading the plugin token without echo")?
    } else {
        let mut line = String::new();
        let mut stdin = std::io::stdin().take(4098);
        stdin
            .read_to_string(&mut line)
            .context("reading the plugin token from standard input")?;
        line.lines().next().unwrap_or_default().to_owned()
    };
    if token.is_empty() {
        anyhow::bail!("the plugin token is empty");
    }
    if token.chars().count() > 4096 {
        anyhow::bail!("the plugin token is too long");
    }
    if token.chars().any(char::is_control) {
        anyhow::bail!("the plugin token contains a control character");
    }
    Ok(token)
}

/// Validates the URL and Destination for `flakeradar tracker check`.
///
/// # Errors
///
/// Returns the refusal text for a bad address or Destination.
pub fn validate_tracker_check_inputs(url: &str, destination: &str) -> Result<String, String> {
    let url = validate_plugin_url(url)?;
    if !valid_destination(destination) {
        return Err("destination must be 1..255 printable characters".to_owned());
    }
    Ok(url)
}

/// Runs the plugin contract check against `url` and `destination`.
///
/// # Errors
///
/// Returns a refusal when the URL, Destination or token breaks its input rule
/// or the HTTP client cannot build. A contract failure is in the report.
pub async fn tracker_check(
    url: &str,
    destination: &str,
    token: &str,
) -> Result<CheckReport, String> {
    let url = validate_tracker_check_inputs(url, destination)?;
    if token.is_empty() || token.chars().any(char::is_control) {
        return Err("the plugin token is empty or contains a control character".to_owned());
    }
    let http = Http::new().map_err(|error| format!("building the HTTP client: {error}"))?;
    let api = PluginApi::new(&url, Secret::new(token), http);
    Ok(check_plugin(&api, destination).await)
}

/// Connects to the database and applies the migrations.
async fn admin_pool(settings: &Settings) -> anyhow::Result<sea_orm::DatabaseConnection> {
    let pool = flakeradar_db::connect(
        settings.database_url.expose(),
        settings.database_settings()?,
    )
    .await
    .context("connecting to the database")?;
    flakeradar_db::run_migrations(&pool)
        .await
        .context("migrating the database")?;
    Ok(pool)
}

/// Creates a User from the CLI, as an admin over all Repos.
///
/// # Errors
///
/// Returns an error when the database cannot be reached, the username exists or
/// the password breaks the policy.
pub async fn admin_create(
    settings: &Settings,
    username: &str,
    password: &str,
) -> anyhow::Result<()> {
    let pool = admin_pool(settings).await?;
    let now = SystemClock.now();
    let new = flakeradar_db::auth::NewUser {
        username: username.to_owned(),
        password: password.to_owned(),
        access_level: AccessLevel::Admin,
        all_repos: true,
        repos: Vec::new(),
        must_change_password: false,
        created_by: "cli".to_owned(),
    };
    validate_password(password).with_context(|| format!("creating User '{username}'"))?;
    let hash = Passwords::default().hash(password.to_owned()).await?;
    flakeradar_db::auth::create_user_hashed(&pool, &new, hash, &Caller::cli(), None, now)
        .await
        .with_context(|| format!("creating User '{username}'"))?;
    Ok(())
}

/// Resets a User's password from the CLI, optionally clearing their second
/// factor.
///
/// # Errors
///
/// Returns an error when the database cannot be reached, the User does not exist
/// or the password breaks the policy.
pub async fn admin_reset_password(
    settings: &Settings,
    username: &str,
    password: &str,
    clear_2fa: bool,
) -> anyhow::Result<()> {
    let pool = admin_pool(settings).await?;
    let now = SystemClock.now();
    let user = flakeradar_db::auth::find_user_by_username(&pool, username, now)
        .await
        .context("looking up the User")?
        .ok_or_else(|| anyhow::anyhow!("no User named '{username}'"))?;
    validate_password(password)
        .with_context(|| format!("resetting the password for '{username}'"))?;
    let hash = Passwords::default().hash(password.to_owned()).await?;
    flakeradar_db::auth::set_password_hash(&pool, user.id, hash, false, &Caller::cli(), None, now)
        .await
        .with_context(|| format!("resetting the password for '{username}'"))?;
    if clear_2fa {
        flakeradar_db::totp::reset(&pool, user.id, &Caller::cli(), None, now)
            .await
            .context("clearing the second factor")?;
    }
    Ok(())
}
