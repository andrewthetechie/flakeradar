//! The server's configuration, read from `FLAKERADAR_*` environment variables.
//!
//! One field per variable, each documented with what it changes, and the literals
//! of `every_setting_defaults_to_the_documented_value` are the requirement the
//! shipped defaults must meet. `.env.example` and `docs/configuration.md` name
//! every variable; `every_setting_is_documented` checks that, never comparing a
//! documented default with the code's, and no other test reads either file.
//! Values are read once at start-up and then shared immutably, so no handler can
//! observe a half-applied change and no test needs a process-wide environment
//! variable.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::time::Duration;

use flakeradar_core::defaults;
use flakeradar_core::digest::DigestSchedule;
use flakeradar_core::dto::lax_bool;
use flakeradar_core::lax::text_int;
use flakeradar_core::notify::WebhookFormat;
use serde_json::Value;
use thiserror::Error;
use url::Url;

use crate::totp_key::{TotpKeyError, TotpKeys};

pub mod telemetry;

use telemetry::TelemetrySettings;

/// The database a fresh install expects.
pub const DEFAULT_DATABASE_URL: &str =
    "postgresql://flakeradar:flakeradar@localhost:5432/flakeradar";

/// The address the server binds when nothing says otherwise.
///
/// Loopback, so a self-hosted instance is not reachable from the network until
/// its operator asks for it. The container image sets `FLAKERADAR_HOST=0.0.0.0`
/// instead.
pub const DEFAULT_HOST: &str = "127.0.0.1";

/// The port the server binds when nothing says otherwise.
pub const DEFAULT_PORT: u16 = 8000;

/// A configuration value that must never reach a log line.
///
/// The API token, the Webhook URLs (ADR 0009) and the database URL's password are
/// credentials, so they are wrapped rather than stored as
/// plain strings: a derived `Debug` on any struct holding one prints the
/// wrapper's redacted form, not the secret.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Wraps `value` as a secret.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The secret itself, for the one place that compares or parses it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// The public URL setting, parsed once into a normalized origin.
///
/// The scheme and host are compared in lower case and a default port is dropped,
/// so `HTTPS://Flake.Example.com:443` has the same origin as
/// `https://flake.example.com`. The original text stays for links.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PublicUrl {
    text: String,
    parsed: Option<Url>,
}

impl PublicUrl {
    /// Parses `value` after trimming surrounding whitespace.
    #[must_use]
    pub fn parse(value: &str) -> Self {
        let text = value.trim().to_owned();
        let parsed = Url::parse(&text).ok();
        Self { text, parsed }
    }

    /// Refuses a setting that names no `http` or `https` origin.
    ///
    /// No browser sends an `Origin` such a value matches, so every sign-in would
    /// answer 403. An unset value is accepted.
    fn check(&self) -> Result<(), SettingsError> {
        let web = self
            .parsed
            .as_ref()
            .is_some_and(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some());
        if web || self.text.is_empty() {
            return Ok(());
        }
        Err(SettingsError::InvalidValue {
            variable: "FLAKERADAR_PUBLIC_URL".to_owned(),
            value: self.text.clone(),
            expected: "an http:// or https:// URL such as https://flakeradar.example.com",
        })
    }

    /// The setting as written, without surrounding whitespace.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether the setting is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// The normalized origin, with no path, query or fragment.
    #[must_use]
    pub fn origin(&self) -> Option<String> {
        self.parsed
            .as_ref()
            .map(|url| url.origin().ascii_serialization())
    }

    /// Whether the setting names an HTTPS origin.
    #[must_use]
    pub fn is_https(&self) -> bool {
        self.parsed
            .as_ref()
            .is_some_and(|url| url.scheme() == "https" && url.host().is_some())
    }

    /// The OAuth issuer this setting names, when it can be one.
    ///
    /// It can when it is an `https` URL, or an `http` URL of the local host,
    /// with no path, query or user information. The answer has no trailing slash.
    #[must_use]
    pub fn issuer(&self) -> Option<String> {
        let url = self.parsed.as_ref()?;
        let secure = match url.scheme() {
            "https" => url.host().is_some(),
            "http" => crate::oauth::redirect::is_loopback(url),
            _ => false,
        };
        let bare = url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none();
        (secure && bare).then(|| url.origin().ascii_serialization())
    }
}

impl fmt::Display for PublicUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// Why the configuration cannot be used.
#[derive(Debug, Error)]
pub enum SettingsError {
    /// A variable holds a value the field cannot take.
    #[error("{}: expected {expected}, got '{value}'", .variable)]
    InvalidValue {
        /// The variable's name, such as `FLAKERADAR_SCORE_WINDOW`.
        variable: String,
        /// The value that was read.
        value: String,
        /// What the field accepts, in words.
        expected: &'static str,
    },
    /// A variable holds a value that parses but that the field could not mean.
    ///
    /// Taking every value the type admits is what a NaN decay did: it scored every
    /// Test flaky instead of refusing to start. Only non-secret fields are checked
    /// against a range, so the value here is never a token.
    #[error("{}: expected {expected}, got '{value}'", .variable)]
    OutOfRange {
        /// The variable's name, such as `FLAKERADAR_SCORE_DECAY`.
        variable: String,
        /// The value that was read.
        value: String,
        /// What the field accepts, in words.
        expected: String,
    },
    /// An encryption key setting cannot be used.
    #[error(transparent)]
    TotpKey(#[from] TotpKeyError),
    /// The database URL is not a PostgreSQL URL.
    ///
    /// The text is [`flakeradar_db::DbError::NotPostgres`]'s, so the start-up
    /// check and the pool refuse a URL in the same words.
    #[error("{}", flakeradar_db::DbError::NotPostgres)]
    NotPostgres,
    /// An old GitHub-named setting is still present.
    ///
    /// The message names the variable and its replacement, or the Trackers page;
    /// it never repeats the value, because the old token setting held a secret.
    #[error("{variable} is a removed setting: {replacement}")]
    LegacySetting {
        /// The old variable name.
        variable: String,
        /// What to use instead.
        replacement: &'static str,
    },
    /// An identity-provider setting is unusable. It never carries a secret.
    #[error("{variable}: {detail}")]
    OidcConfig {
        /// The variable that needs attention.
        variable: String,
        /// What is wrong, without any secret value.
        detail: String,
    },
    /// A telemetry setting is unusable. It never carries the value, which may
    /// hold a secret.
    #[error("{variable}: {detail}")]
    Telemetry {
        /// The variable that needs attention.
        variable: String,
        /// What is wrong, without the value.
        detail: &'static str,
    },
    /// The `.env` file exists but cannot be read.
    #[error("reading {path}: {source}")]
    EnvFile {
        /// The file that could not be read.
        path: String,
        /// Why it could not be read.
        source: std::io::Error,
    },
    /// A line of the `.env` file is not a `KEY=value` assignment.
    ///
    /// The line's text is deliberately absent, and so is the key: a `.env` holds
    /// tokens, and this message reaches the log line `main` writes.
    #[error("reading {path}: line {line} is not a FLAKERADAR_* assignment")]
    EnvFileLine {
        /// The file that could not be parsed.
        path: String,
        /// The 1-based number of the line that does not parse.
        line: usize,
    },
}

/// The variable holding one setting.
fn variable(field: &str) -> String {
    format!("FLAKERADAR_{field}")
}

/// Sets `slot` to `value`, which is `None` when its variable was unset.
fn set_if_some<T>(slot: &mut T, value: Option<T>) {
    if let Some(value) = value {
        *slot = value;
    }
}

/// Refuses a whole-number setting below `lowest`.
fn at_least<T: PartialOrd + fmt::Display>(
    field: &str,
    value: &T,
    lowest: &T,
) -> Result<(), SettingsError> {
    if value >= lowest {
        return Ok(());
    }
    Err(out_of_range(field, value, &format!("{lowest} or more")))
}

/// Refuses a value outside 0 to 1, which no score or weight can be.
fn fraction(field: &str, value: f64) -> Result<(), SettingsError> {
    if value.is_finite() && (0.0..=1.0).contains(&value) {
        return Ok(());
    }
    Err(out_of_range(field, value, "a number from 0 to 1"))
}

/// Refuses a share outside 0 (exclusive) to 1, which no "how much of the whole"
/// setting can be.
///
/// [`fraction`] accepts 0, and that is right for a weight a score may lose
/// entirely; a share of 0 would put every Run above it, so the whole suite would
/// read as infrastructure on the first failure.
fn share(field: &str, value: f64) -> Result<(), SettingsError> {
    if value.is_finite() && value > 0.0 && value <= 1.0 {
        return Ok(());
    }
    Err(out_of_range(field, value, "a number above 0 and at most 1"))
}

/// What a field holding a wait accepts, in words.
const WAIT_EXPECTED: &str = "a number of seconds more than 0";

/// The wait `seconds` names, when a `Duration` holds it and it is not zero.
///
/// A finite value above 0 is not enough: `1e30` overflows a `Duration` and
/// `1e-12` rounds it to nothing, so either would have become a zero wait at the
/// point of use — a worker querying with no wait, a prune running on every loop.
/// Both are refused here, by name.
fn wait_of(field: &str, seconds: f64) -> Result<Duration, SettingsError> {
    Duration::try_from_secs_f64(seconds)
        .ok()
        .filter(|wait| !wait.is_zero())
        .ok_or_else(|| out_of_range(field, seconds, WAIT_EXPECTED))
}

/// The refusal for a value the field could never take.
fn out_of_range(field: &str, value: impl fmt::Display, expected: &str) -> SettingsError {
    SettingsError::OutOfRange {
        variable: variable(field),
        value: value.to_string(),
        expected: expected.to_owned(),
    }
}

/// Parses `FLAKERADAR_TRUSTED_PROXIES` once, refusing an entry that is not an
/// IP address or CIDR range.
fn parse_trusted_proxies(raw: &str) -> Result<Vec<ipnet::IpNet>, SettingsError> {
    let mut ranges = Vec::new();
    for entry in raw
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
    {
        let parsed = entry
            .parse::<ipnet::IpNet>()
            .ok()
            .or_else(|| {
                entry
                    .parse::<std::net::IpAddr>()
                    .ok()
                    .map(ipnet::IpNet::from)
            })
            .ok_or_else(|| {
                out_of_range(
                    "TRUSTED_PROXIES",
                    entry,
                    "a comma-separated list of IP addresses or CIDR ranges",
                )
            })?;
        ranges.push(parsed);
    }
    Ok(ranges)
}

/// The raw `FLAKERADAR_*` values, before they are parsed into [`Settings`].
struct Raw<'a> {
    values: &'a BTreeMap<String, String>,
}

impl Raw<'_> {
    /// The value of `field` exactly as the environment held it, or `None` when
    /// the variable is unset.
    ///
    /// Nothing is trimmed: a `str` field keeps every space an operator typed, so a
    /// token or a URL is read back byte for byte.
    fn raw(&self, field: &str) -> Option<&str> {
        self.values.get(&variable(field)).map(String::as_str)
    }

    /// The value of `field` with surrounding whitespace removed.
    ///
    /// Only the fields that are numbers use this: a number read from text ignores
    /// leading and trailing whitespace, so ` 30 ` and `30` are the same timeout.
    fn trimmed(&self, field: &str) -> Option<&str> {
        self.raw(field).map(str::trim)
    }

    /// The value of `field`, or `None` when it is unset.
    fn text(&self, field: &str) -> Option<String> {
        self.raw(field).map(str::to_owned)
    }

    /// The value of `field` parsed by `T`, or `None` when it is unset.
    fn parsed<T: std::str::FromStr>(
        &self,
        field: &str,
        expected: &'static str,
    ) -> Result<Option<T>, SettingsError> {
        match self.trimmed(field) {
            None => Ok(None),
            Some(text) => text
                .parse()
                .map(Some)
                .map_err(|_error| SettingsError::InvalidValue {
                    variable: variable(field),
                    value: text.to_owned(),
                    expected,
                }),
        }
    }

    /// The value of `field` parsed as a whole number, or `None` when it is unset.
    ///
    /// The spelling is the request body's, read by the same reader: a trailing
    /// zero fraction and underscores between digits are part of a whole number,
    /// so `5.0`, `1_000` and `+5` are 5, 1000 and 5.
    fn whole<T: TryFrom<i64>>(&self, field: &str) -> Result<Option<T>, SettingsError> {
        let Some(text) = self.trimmed(field) else {
            return Ok(None);
        };
        let value = text_int(text).and_then(|value| T::try_from(value).ok());
        value.map(Some).ok_or_else(|| SettingsError::InvalidValue {
            variable: variable(field),
            value: text.to_owned(),
            expected: "a whole number",
        })
    }

    /// The value of `field` parsed as a number, or `None` when it is unset.
    fn float(&self, field: &str) -> Result<Option<f64>, SettingsError> {
        self.parsed(field, "a number")
    }

    /// The value of `field` parsed as a number of seconds one of the waits that
    /// no `Duration` is built from is held as, or `None` when it is unset.
    ///
    /// [`Raw::wait`] is the reader for a field that *is* a `Duration`; this one
    /// keeps the seconds a budget and a statement timeout are spent in, and
    /// applies the same rule so the refusal names the text as well.
    fn wait_seconds(&self, field: &str) -> Result<Option<f64>, SettingsError> {
        let Some(text) = self.trimmed(field) else {
            return Ok(None);
        };
        let seconds: f64 = text.parse().map_err(|_error| SettingsError::InvalidValue {
            variable: variable(field),
            value: text.to_owned(),
            expected: "a number",
        })?;
        wait_of(field, seconds).map_err(|_refusal| SettingsError::OutOfRange {
            variable: variable(field),
            value: text.to_owned(),
            expected: WAIT_EXPECTED.to_owned(),
        })?;
        Ok(Some(seconds))
    }

    /// The value of `field` parsed as a wait, or `None` when it is unset.
    ///
    /// The refusal names the text the operator typed rather than the float it
    /// parsed to, so `1e30` is the value the message quotes.
    fn wait(&self, field: &str) -> Result<Option<Duration>, SettingsError> {
        let Some(text) = self.trimmed(field) else {
            return Ok(None);
        };
        let seconds: f64 = text.parse().map_err(|_error| SettingsError::InvalidValue {
            variable: variable(field),
            value: text.to_owned(),
            expected: "a number",
        })?;
        Duration::try_from_secs_f64(seconds)
            .ok()
            .filter(|wait| !wait.is_zero())
            .map(Some)
            .ok_or_else(|| SettingsError::OutOfRange {
                variable: variable(field),
                value: text.to_owned(),
                expected: WAIT_EXPECTED.to_owned(),
            })
    }

    /// The value of `field` parsed as a TCP port, or `None` when it is unset.
    fn port(&self, field: &str) -> Result<Option<u16>, SettingsError> {
        self.parsed(field, "a port number between 0 and 65535")
    }

    /// The value of `field` parsed as a boolean, or `None` when it is unset.
    ///
    /// The spelling is the request body's, read by the same reader: `1`/`0`,
    /// `true`/`false`, `t`/`f`, `yes`/`no` and `on`/`off`, in any case. The
    /// spelling is compared exactly, so a padded `" yes "` is not one of them and
    /// is refused: a value nobody meant to set must not switch a feature on.
    fn boolean(&self, field: &str) -> Result<Option<bool>, SettingsError> {
        let Some(text) = self.raw(field) else {
            return Ok(None);
        };
        let read = lax_bool::read(&Value::from(text));
        read.map(Some)
            .map_err(|_refusal| SettingsError::InvalidValue {
                variable: variable(field),
                value: text.to_owned(),
                expected: "a boolean (1/0, true/false, t/f, yes/no, y/n or on/off)",
            })
    }

    /// The value of `field` parsed as a Webhook format, or `None` when unset.
    ///
    /// The two names are compared exactly, so a padded `" slack "` is refused.
    fn webhook_format(&self, field: &str) -> Result<Option<WebhookFormat>, SettingsError> {
        match self.raw(field) {
            None => Ok(None),
            Some("json") => Ok(Some(WebhookFormat::Json)),
            Some("slack") => Ok(Some(WebhookFormat::Slack)),
            Some(other) => Err(SettingsError::InvalidValue {
                variable: variable(field),
                value: other.to_owned(),
                expected: "one of json, slack",
            }),
        }
    }

    /// The value of `field` parsed as a weekly digest schedule, or `None` when the
    /// variable is unset or empty.
    ///
    /// Empty is off rather than a parse failure: a deployment that exports
    /// `FLAKERADAR_DIGEST=` with nothing in it asks for no digest, exactly like one
    /// that leaves the variable out, so both answer `None` and both match the
    /// default. Any other text is parsed by [`DigestSchedule`] itself, compared byte
    /// for byte, so `" mon@09 "` is refused rather than read as a schedule.
    fn digest_schedule(&self, field: &str) -> Result<Option<DigestSchedule>, SettingsError> {
        let Some(text) = self.raw(field) else {
            return Ok(None);
        };
        if text.is_empty() {
            return Ok(None);
        }
        text.parse()
            .map(Some)
            .map_err(|_refusal| SettingsError::InvalidValue {
                variable: variable(field),
                value: text.to_owned(),
                expected: "a digest schedule (<mon|tue|wed|thu|fri|sat|sun>@<00-23>, like mon@09)",
            })
    }
}

/// Whether a provider URL is HTTPS or plain HTTP on a loopback host.
fn provider_url_is_secure(url: &Url) -> bool {
    if !url.has_host() || url.username() != "" || url.password().is_some() {
        return false;
    }
    match url.scheme() {
        "https" => true,
        "http" => url.host().is_some_and(|host| match host {
            url::Host::Domain(name) => name.eq_ignore_ascii_case("localhost"),
            url::Host::Ipv4(address) => address.is_loopback(),
            url::Host::Ipv6(address) => address.is_loopback(),
        }),
        _ => false,
    }
}

/// Parses and checks the provider issuer URL.
fn valid_provider_issuer(text: &str) -> Option<String> {
    let trimmed = text.trim();
    let url = Url::parse(trimmed).ok()?;
    if !provider_url_is_secure(&url)
        || url.query().is_some()
        || url.fragment().is_some()
        || trimmed.contains(['\r', '\n', '\t'])
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// A claim name: non-empty, at most 128 characters, no control characters.
fn valid_claim_name(text: &str) -> Option<String> {
    let trimmed = text.trim();
    (!trimmed.is_empty()
        && trimmed.chars().count() <= 128
        && !trimmed.chars().any(char::is_control))
    .then(|| trimmed.to_owned())
}

/// A client id: non-empty with no control characters.
fn valid_client_id(text: &str) -> Option<String> {
    let trimmed = text.trim();
    (!trimmed.is_empty() && !trimmed.chars().any(char::is_control)).then(|| trimmed.to_owned())
}

/// Reads the `OIDC_*` variables and validates all-or-nothing configuration.
#[expect(
    clippy::too_many_lines,
    reason = "one parser reads and validates all eight provider variables in order"
)]
fn read_oidc(settings: &mut Settings, raw: &Raw<'_>) -> Result<(), SettingsError> {
    let non_empty = |field: &str| raw.text(field).filter(|value| !value.trim().is_empty());
    let issuer_raw = non_empty("OIDC_ISSUER");
    let client_id_raw = non_empty("OIDC_CLIENT_ID");
    let secret_raw = raw
        .raw("OIDC_CLIENT_SECRET")
        .filter(|value| !value.trim().is_empty())
        .map(|value| value.trim().to_owned());
    let secret_file = non_empty("OIDC_CLIENT_SECRET_FILE");
    let button_raw = non_empty("OIDC_BUTTON_LABEL");
    let scopes_raw = non_empty("OIDC_SCOPES");
    let username_raw = non_empty("OIDC_USERNAME_CLAIM");
    let groups_raw = non_empty("OIDC_GROUPS_CLAIM");
    let max_age_raw = non_empty("OIDC_LOGIN_MAX_AGE_HOURS");
    let any = issuer_raw.is_some()
        || client_id_raw.is_some()
        || secret_raw.is_some()
        || secret_file.is_some()
        || button_raw.is_some()
        || scopes_raw.is_some()
        || username_raw.is_some()
        || groups_raw.is_some()
        || max_age_raw.is_some();
    if !any {
        return Ok(());
    }
    let missing = |variable: &str| SettingsError::OidcConfig {
        variable: variable.to_owned(),
        detail: "is required when the identity provider is configured".to_owned(),
    };
    let Some(issuer_raw) = issuer_raw else {
        return Err(missing("FLAKERADAR_OIDC_ISSUER"));
    };
    let Some(client_id_raw) = client_id_raw else {
        return Err(missing("FLAKERADAR_OIDC_CLIENT_ID"));
    };
    if secret_raw.is_some() && secret_file.is_some() {
        return Err(SettingsError::OidcConfig {
            variable: "FLAKERADAR_OIDC_CLIENT_SECRET_FILE".to_owned(),
            detail:
                "set FLAKERADAR_OIDC_CLIENT_SECRET or FLAKERADAR_OIDC_CLIENT_SECRET_FILE, not both"
                    .to_owned(),
        });
    }
    let secret = match (secret_raw, secret_file) {
        (Some(value), None) => Secret::new(value),
        (None, Some(path)) => {
            let text = std::fs::read_to_string(path.trim()).map_err(|error| {
                SettingsError::OidcConfig {
                    variable: "FLAKERADAR_OIDC_CLIENT_SECRET_FILE".to_owned(),
                    detail: format!("could not be read: {error}"),
                }
            })?;
            let secret = text.trim_end_matches(['\r', '\n']).to_owned();
            if secret.trim().is_empty() {
                return Err(SettingsError::OidcConfig {
                    variable: "FLAKERADAR_OIDC_CLIENT_SECRET_FILE".to_owned(),
                    detail: "holds no client secret".to_owned(),
                });
            }
            Secret::new(secret)
        }
        _ => return Err(missing("FLAKERADAR_OIDC_CLIENT_SECRET")),
    };
    let Some(issuer) = valid_provider_issuer(&issuer_raw) else {
        return Err(SettingsError::OidcConfig {
            variable: "FLAKERADAR_OIDC_ISSUER".to_owned(),
            detail: "must be an https URL, or http on localhost, with no query or fragment"
                .to_owned(),
        });
    };
    let Some(client_id) = valid_client_id(&client_id_raw) else {
        return Err(SettingsError::OidcConfig {
            variable: "FLAKERADAR_OIDC_CLIENT_ID".to_owned(),
            detail: "must be a non-empty client id".to_owned(),
        });
    };
    let button_label = button_raw.map_or_else(
        || "Sign in with your organization".to_owned(),
        |value| value.trim().to_owned(),
    );
    if button_label.chars().any(char::is_control) {
        return Err(SettingsError::OidcConfig {
            variable: "FLAKERADAR_OIDC_BUTTON_LABEL".to_owned(),
            detail: "must not hold control characters".to_owned(),
        });
    }
    let mut scopes = Vec::new();
    if let Some(raw_scopes) = scopes_raw {
        for scope in raw_scopes.split_whitespace() {
            if scope.chars().any(char::is_control) {
                return Err(SettingsError::OidcConfig {
                    variable: "FLAKERADAR_OIDC_SCOPES".to_owned(),
                    detail: "must hold scope names with no control characters".to_owned(),
                });
            }
            if scope != "openid" && !scopes.iter().any(|existing| existing == scope) {
                scopes.push(scope.to_owned());
            }
        }
    }
    let username_claim = match username_raw {
        Some(value) => valid_claim_name(&value).ok_or_else(|| SettingsError::OidcConfig {
            variable: "FLAKERADAR_OIDC_USERNAME_CLAIM".to_owned(),
            detail: "must be a non-empty claim name with no control characters".to_owned(),
        })?,
        None => "preferred_username".to_owned(),
    };
    let groups_claim = match groups_raw {
        Some(value) => valid_claim_name(&value).ok_or_else(|| SettingsError::OidcConfig {
            variable: "FLAKERADAR_OIDC_GROUPS_CLAIM".to_owned(),
            detail: "must be a non-empty claim name with no control characters".to_owned(),
        })?,
        None => "groups".to_owned(),
    };
    let login_max_age_hours = match max_age_raw {
        Some(value) => {
            let text = value.trim();
            text.parse::<i64>()
                .map_err(|_error| SettingsError::OidcConfig {
                    variable: "FLAKERADAR_OIDC_LOGIN_MAX_AGE_HOURS".to_owned(),
                    detail: "must be a whole number of hours from 1 to 168".to_owned(),
                })?
        }
        None => 24,
    };
    if !(1..=168).contains(&login_max_age_hours) {
        return Err(SettingsError::OidcConfig {
            variable: "FLAKERADAR_OIDC_LOGIN_MAX_AGE_HOURS".to_owned(),
            detail: "must be from 1 to 168 hours".to_owned(),
        });
    }
    if settings.public_url.issuer().is_none() {
        return Err(SettingsError::OidcConfig {
            variable: "FLAKERADAR_PUBLIC_URL".to_owned(),
            detail: "must be an https origin, or http on localhost, for provider login".to_owned(),
        });
    }
    settings.oidc = Some(OidcSettings {
        issuer,
        client_id,
        client_secret: secret,
        button_label,
        scopes,
        username_claim,
        groups_claim,
        login_max_age_hours,
    });
    Ok(())
}

/// Old setting names and what each became.
///
/// Every name stops start-up so a filing gate or token cannot silently stop
/// applying after an upgrade. The replacement text names a new variable or the
/// Trackers page and never holds a value.
const LEGACY_SETTINGS: [(&str, &str); 9] = [
    (
        "FLAKERADAR_GITHUB_TOKEN",
        "enter the credential on the Trackers page",
    ),
    (
        "FLAKERADAR_GITHUB_ISSUE_LABEL",
        "set the label on the Trackers page",
    ),
    (
        "FLAKERADAR_GITHUB_ISSUE_MIN_SCORE",
        "use FLAKERADAR_ISSUE_MIN_SCORE",
    ),
    (
        "FLAKERADAR_GITHUB_ISSUE_MIN_PROVEN_FLAKES",
        "use FLAKERADAR_ISSUE_MIN_PROVEN_FLAKES",
    ),
    (
        "FLAKERADAR_GITHUB_ISSUE_MIN_FAILURES",
        "use FLAKERADAR_ISSUE_MIN_FAILURES",
    ),
    ("FLAKERADAR_GITHUB_SYNC_BATCH", "use FLAKERADAR_SYNC_BATCH"),
    (
        "FLAKERADAR_GITHUB_FIXED_STREAK",
        "use FLAKERADAR_FIXED_STREAK",
    ),
    (
        "FLAKERADAR_GITHUB_CLOSE_FIXED",
        "use FLAKERADAR_CLOSE_FIXED",
    ),
    (
        "FLAKERADAR_GITHUB_REOPEN_DAYS",
        "use FLAKERADAR_REOPEN_DAYS",
    ),
];

/// Refuses the first old GitHub-named setting present in `values`.
///
/// The check runs before any value is parsed, so an old name stops start-up
/// whatever its value, including an empty token.
fn reject_legacy_settings(values: &BTreeMap<String, String>) -> Result<(), SettingsError> {
    for (variable, replacement) in LEGACY_SETTINGS {
        if values.contains_key(variable) {
            return Err(SettingsError::LegacySetting {
                variable: variable.to_owned(),
                replacement,
            });
        }
    }
    Ok(())
}

/// Reads the filing settings shared by every Tracker into `settings`, in field order.
fn read_filing(settings: &mut Settings, raw: &Raw<'_>) -> Result<(), SettingsError> {
    set_if_some(&mut settings.issue_min_score, raw.float("ISSUE_MIN_SCORE")?);
    set_if_some(
        &mut settings.issue_min_proven_flakes,
        raw.whole("ISSUE_MIN_PROVEN_FLAKES")?,
    );
    set_if_some(
        &mut settings.issue_min_failures,
        raw.whole("ISSUE_MIN_FAILURES")?,
    );
    set_if_some(&mut settings.sync_batch, raw.whole("SYNC_BATCH")?);
    set_if_some(&mut settings.fixed_streak, raw.whole("FIXED_STREAK")?);
    set_if_some(&mut settings.close_fixed, raw.boolean("CLOSE_FIXED")?);
    set_if_some(&mut settings.reopen_days, raw.whole("REOPEN_DAYS")?);
    set_if_some(
        &mut settings.sync_budget_seconds,
        raw.wait_seconds("SYNC_BUDGET_SECONDS")?,
    );
    Ok(())
}

/// The configured identity provider, absent when the provider is off.
#[derive(Clone, PartialEq, Eq)]
pub struct OidcSettings {
    /// The provider issuer URL, exact as configured.
    pub issuer: String,
    /// The OAuth client id.
    pub client_id: String,
    /// The OAuth client secret.
    pub client_secret: Secret,
    /// The label of the login button.
    pub button_label: String,
    /// Extra scopes beyond `openid`.
    pub scopes: Vec<String>,
    /// The claim that carries the username.
    pub username_claim: String,
    /// The claim that carries the groups list.
    pub groups_claim: String,
    /// The time between provider logins, in hours.
    pub login_max_age_hours: i64,
}

impl fmt::Debug for OidcSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OidcSettings")
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .field("client_secret", &"Secret(..)")
            .field("button_label", &self.button_label)
            .field("scopes", &self.scopes)
            .field("username_claim", &self.username_claim)
            .field("groups_claim", &self.groups_claim)
            .field("login_max_age_hours", &self.login_max_age_hours)
            .finish()
    }
}

/// Everything the server is configured with.
///
/// Each field is one `FLAKERADAR_*` variable, named after it in upper case. The
/// fields are public because they are read-only configuration: a [`Settings`]
/// value is built once and then shared as `Arc<Settings>`, so nothing can change
/// it under a running request.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// The PostgreSQL URL, in any of the spellings [`flakeradar_db::connect`] takes.
    ///
    /// It is a [`Secret`] because it holds the database password.
    pub database_url: Secret,
    /// How many recent Executions the Flakiness score weighs.
    pub score_window: usize,
    /// The per-step decay of that weight, so recent flips count for more.
    pub score_decay: f64,
    /// Consecutive default-branch failures at which a Test counts as broken.
    pub broken_streak: i64,
    /// How many days a Test stays new; see [`defaults::NEW_TEST_DAYS`] for why a week.
    pub new_test_days: i64,
    /// The Flakiness score a Test must reach before FlakeRadar files an issue.
    ///
    /// Its shipped value is [`defaults::ISSUE_MIN_SCORE`], which says why it
    /// starts at the tier's score but is its own knob.
    pub issue_min_score: f64,
    /// The Proven flake count a Test must reach before an issue is filed. `0` skips the gate.
    pub issue_min_proven_flakes: i64,
    /// The recent failure count a Test must reach before an issue is filed. `0` skips it.
    pub issue_min_failures: i64,
    /// How many linked Tests, and separately Jobs, one maintenance sync checks.
    ///
    /// Its shipped value is [`defaults::SYNC_BATCH`], whose doc says what a
    /// change costs at GitHub.
    pub sync_batch: i64,
    /// The Clean streak at which FlakeRadar comments once that a fix appears to hold.
    pub fixed_streak: i64,
    /// Whether to also close the issue whose fix appears to hold.
    pub close_fixed: bool,
    /// How many days a closed issue stays eligible to be reopened instead of
    /// refiled; `0` disables reopening. Defaults to `defaults::REOPEN_DAYS`.
    pub reopen_days: i64,
    /// How many seconds one sync pass may spend on one Tracker.
    pub sync_budget_seconds: f64,
    /// The public base URL of this instance, used for deep links. Empty means none.
    pub public_url: PublicUrl,
    /// The configured identity provider, or `None` when provider login is off.
    pub oidc: Option<OidcSettings>,
    /// Comma-separated IP addresses or CIDRs whose forwarded client IP headers
    /// are trusted. Empty means no proxy is trusted.
    pub trusted_proxies: String,
    /// The parsed form of [`Self::trusted_proxies`], built once at start-up.
    pub trusted_proxy_ranges: Vec<ipnet::IpNet>,
    /// Whether MCP sign-in fetches Client ID Metadata Documents.
    pub oauth_client_metadata: bool,
    /// The encryption keys, which seal 2FA secrets and Tracker credentials, from
    /// `FLAKERADAR_ENCRYPTION_KEY`, `FLAKERADAR_ENCRYPTION_KEY_PREVIOUS` or
    /// their `_FILE` forms.
    pub totp_keys: TotpKeys,
    /// How many days Audit log entries and daily read counts are kept; at least 1.
    pub audit_retention_days: i64,
    /// The Flakiness score at or above which a Test or Job counts as flaky.
    pub flake_threshold: f64,
    /// The Flakiness score below which a Test or Job that is flaky recovers.
    ///
    /// Its shipped value is [`defaults::RECOVER_THRESHOLD`], which says why it sits
    /// below the Flake threshold: a score that only oscillates around the Flake
    /// threshold leaves the state alone until it falls this far.
    pub recover_threshold: f64,
    /// The share of a Run's Tests that must fail for the Run to be suspected
    /// infrastructure.
    ///
    /// Its shipped value is [`defaults::INFRA_FAIL_SHARE`], which says why the share
    /// starts at four fifths and what a change costs.
    pub infra_fail_share: f64,
    /// The fewest distinct Tests a Run must hold to be judged for suspected
    /// infrastructure at all.
    ///
    /// Its shipped value is [`defaults::INFRA_MIN_TESTS`], whose doc says why a
    /// smaller Run's failures are its own.
    pub infra_min_tests: i64,
    /// The comma-separated Webhook URLs Notifications are posted to.
    pub webhook_urls: Secret,
    /// The body format every Webhook URL receives.
    pub webhook_format: WebhookFormat,
    /// When the weekly digest goes out, as `mon@09`, or `None` when no digest is
    /// wanted.
    ///
    /// Unset and empty both mean `None`: the digest is off until an operator asks
    /// for a slot. Any other spelling is refused at start-up rather than ignored,
    /// so a typo cannot leave a week's digest unsent in silence.
    pub digest: Option<DigestSchedule>,
    /// The origins `Access-Control-Allow-Origin` may name, comma separated.
    pub cors_origins: String,
    /// The Report processor's idle poll interval.
    ///
    /// Its shipped value is [`defaults::WORKER_POLL`]: the wait an upload pays
    /// when the queue read empty.
    pub worker_poll: Duration,
    /// The statement timeout every pooled connection is set to, in seconds.
    pub db_command_timeout_seconds: f64,
    /// How often a Report may be re-processed after a transient failure.
    pub max_report_retries: i32,
    /// How many days processed Reports are kept.
    pub report_retention_days: i64,
    /// How many days failed Reports are kept; `0` keeps them until a human acts.
    pub failed_report_retention_days: i64,
    /// How many days Executions, and Runs left empty, are kept.
    pub execution_retention_days: i64,
    /// How many days Score history rows are kept.
    pub score_history_retention_days: i64,
    /// How often the processor prunes.
    ///
    /// Its shipped value is [`defaults::PRUNE_INTERVAL`]: retention's windows are
    /// days, so this only bounds how long a due delete waits.
    pub prune_interval: Duration,
    /// How many rows one prune batch deletes per table.
    pub prune_batch: i64,
    /// The wall-clock budget of one prune run, in seconds.
    pub prune_time_budget_seconds: f64,
    /// The address the server binds.
    pub host: String,
    /// The port the server binds.
    pub port: u16,
    /// What this process exports over OTLP, and whether the dashboard reports.
    pub telemetry: TelemetrySettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            database_url: Secret::new(DEFAULT_DATABASE_URL),
            score_window: defaults::SCORE_WINDOW,
            score_decay: defaults::SCORE_DECAY,
            broken_streak: defaults::BROKEN_STREAK,
            new_test_days: defaults::NEW_TEST_DAYS,
            issue_min_score: defaults::ISSUE_MIN_SCORE,
            issue_min_proven_flakes: 0,
            issue_min_failures: 0,
            sync_batch: defaults::SYNC_BATCH,
            fixed_streak: 0,
            close_fixed: false,
            reopen_days: defaults::REOPEN_DAYS,
            sync_budget_seconds: defaults::SYNC_BUDGET_SECONDS,
            public_url: PublicUrl::default(),
            oidc: None,
            trusted_proxies: String::new(),
            trusted_proxy_ranges: Vec::new(),
            oauth_client_metadata: true,
            totp_keys: TotpKeys::default(),
            audit_retention_days: defaults::AUDIT_RETENTION_DAYS,
            flake_threshold: defaults::FLAKE_THRESHOLD,
            recover_threshold: defaults::RECOVER_THRESHOLD,
            infra_fail_share: defaults::INFRA_FAIL_SHARE,
            infra_min_tests: defaults::INFRA_MIN_TESTS,
            webhook_urls: Secret::new(""),
            webhook_format: WebhookFormat::Json,
            digest: None,
            cors_origins: "http://localhost:5173".to_owned(),
            worker_poll: defaults::WORKER_POLL,
            db_command_timeout_seconds: defaults::DB_COMMAND_TIMEOUT_SECONDS,
            max_report_retries: defaults::MAX_REPORT_RETRIES,
            report_retention_days: defaults::REPORT_RETENTION_DAYS,
            failed_report_retention_days: defaults::FAILED_REPORT_RETENTION_DAYS,
            execution_retention_days: defaults::EXECUTION_RETENTION_DAYS,
            score_history_retention_days: defaults::SCORE_HISTORY_RETENTION_DAYS,
            prune_interval: defaults::PRUNE_INTERVAL,
            prune_batch: defaults::PRUNE_BATCH,
            prune_time_budget_seconds: defaults::PRUNE_TIME_BUDGET_SECONDS,
            host: DEFAULT_HOST.to_owned(),
            port: DEFAULT_PORT,
            telemetry: TelemetrySettings::default(),
        }
    }
}

impl Settings {
    /// Whether an identity provider is configured.
    #[must_use]
    pub fn provider_configured(&self) -> bool {
        self.oidc.is_some()
    }

    /// The longest time between provider logins; 24 hours when the provider is off.
    #[must_use]
    pub fn provider_login_max_age(&self) -> chrono::Duration {
        let hours = self
            .oidc
            .as_ref()
            .map_or(24, |oidc| oidc.login_max_age_hours);
        chrono::Duration::hours(hours)
    }

    /// The read layer's view of these settings, on `clock`.
    ///
    /// The caller brings the clock: one process reads every instant through
    /// [`crate::app::AppState`]'s, so a test can put a whole server on a fixed day
    /// instead of only the layer it called directly.
    #[must_use]
    pub fn reads(
        &self,
        clock: flakeradar_db::clock::SharedClock,
    ) -> flakeradar_db::reads::ReadSettings {
        flakeradar_db::reads::ReadSettings {
            flake_threshold: self.flake_threshold,
            broken_streak: self.broken_streak,
            score_window: self.score_window,
            new_test_days: self.new_test_days,
            clock,
        }
    }

    /// The processor's view of these settings, on `clock`.
    ///
    /// The database layer cannot depend on this module, so it takes only the
    /// values the processor reads.
    #[must_use]
    pub fn processing(
        &self,
        clock: flakeradar_db::clock::SharedClock,
    ) -> flakeradar_db::processing::ProcessingSettings {
        flakeradar_db::processing::ProcessingSettings {
            score_window: self.score_window,
            score_decay: self.score_decay,
            broken_streak: self.broken_streak,
            flake_threshold: self.flake_threshold,
            recover_threshold: self.recover_threshold,
            infra_fail_share: self.infra_fail_share,
            infra_min_tests: self.infra_min_tests,
            max_report_retries: self.max_report_retries,
            clock,
            ..flakeradar_db::processing::ProcessingSettings::default()
        }
    }

    /// Reads the settings, overlaid on the defaults.
    ///
    /// `values` holds `FLAKERADAR_*` variables only; anything else is ignored, so a
    /// process environment full of unrelated variables configures nothing here. A
    /// variable that is absent keeps its default, so a test states only what it
    /// changes, and every default is stated once: in [`Settings::default`].
    ///
    /// # Errors
    ///
    /// Returns [`SettingsError::InvalidValue`] naming the variable when a value
    /// cannot be parsed, [`SettingsError::OutOfRange`] when it parses but that
    /// field could never take it, and [`SettingsError::NotPostgres`] when the
    /// database URL is not PostgreSQL.
    pub fn from_map(values: &BTreeMap<String, String>) -> Result<Self, SettingsError> {
        reject_legacy_settings(values)?;
        let raw = Raw { values };
        let mut settings = Self::default();
        set_if_some(
            &mut settings.database_url,
            raw.text("DATABASE_URL").map(Secret::new),
        );
        set_if_some(&mut settings.score_window, raw.whole("SCORE_WINDOW")?);
        set_if_some(&mut settings.score_decay, raw.float("SCORE_DECAY")?);
        set_if_some(&mut settings.broken_streak, raw.whole("BROKEN_STREAK")?);
        set_if_some(&mut settings.new_test_days, raw.whole("NEW_TEST_DAYS")?);
        read_filing(&mut settings, &raw)?;
        set_if_some(
            &mut settings.public_url,
            raw.text("PUBLIC_URL").map(|text| PublicUrl::parse(&text)),
        );
        read_oidc(&mut settings, &raw)?;
        settings.totp_keys = TotpKeys::from_map(values)?;
        set_if_some(&mut settings.trusted_proxies, raw.text("TRUSTED_PROXIES"));
        set_if_some(
            &mut settings.oauth_client_metadata,
            raw.boolean("OAUTH_CLIENT_METADATA")?,
        );
        set_if_some(
            &mut settings.audit_retention_days,
            raw.whole("AUDIT_RETENTION_DAYS")?,
        );
        set_if_some(&mut settings.flake_threshold, raw.float("FLAKE_THRESHOLD")?);
        set_if_some(
            &mut settings.recover_threshold,
            raw.float("RECOVER_THRESHOLD")?,
        );
        set_if_some(
            &mut settings.infra_fail_share,
            raw.float("INFRA_FAIL_SHARE")?,
        );
        set_if_some(&mut settings.infra_min_tests, raw.whole("INFRA_MIN_TESTS")?);
        set_if_some(
            &mut settings.webhook_urls,
            raw.text("WEBHOOK_URLS").map(Secret::new),
        );
        set_if_some(
            &mut settings.webhook_format,
            raw.webhook_format("WEBHOOK_FORMAT")?,
        );
        // The digest is the field, not a value that replaces a default: an unset or
        // empty variable means off, which is also what `Settings::default` ships.
        settings.digest = raw.digest_schedule("DIGEST")?;
        set_if_some(&mut settings.cors_origins, raw.text("CORS_ORIGINS"));
        set_if_some(&mut settings.worker_poll, raw.wait("WORKER_POLL_SECONDS")?);
        set_if_some(
            &mut settings.db_command_timeout_seconds,
            raw.wait_seconds("DB_COMMAND_TIMEOUT_SECONDS")?,
        );
        set_if_some(
            &mut settings.max_report_retries,
            raw.whole("MAX_REPORT_RETRIES")?,
        );
        set_if_some(
            &mut settings.report_retention_days,
            raw.whole("REPORT_RETENTION_DAYS")?,
        );
        set_if_some(
            &mut settings.failed_report_retention_days,
            raw.whole("FAILED_REPORT_RETENTION_DAYS")?,
        );
        set_if_some(
            &mut settings.execution_retention_days,
            raw.whole("EXECUTION_RETENTION_DAYS")?,
        );
        set_if_some(
            &mut settings.score_history_retention_days,
            raw.whole("SCORE_HISTORY_RETENTION_DAYS")?,
        );
        set_if_some(
            &mut settings.prune_interval,
            raw.wait("PRUNE_INTERVAL_SECONDS")?,
        );
        set_if_some(&mut settings.prune_batch, raw.whole("PRUNE_BATCH")?);
        set_if_some(
            &mut settings.prune_time_budget_seconds,
            raw.wait_seconds("PRUNE_TIME_BUDGET_SECONDS")?,
        );
        set_if_some(&mut settings.host, raw.text("HOST"));
        set_if_some(&mut settings.port, raw.port("PORT")?);
        settings.telemetry = telemetry::read(values)?;
        settings.validate()?;
        settings.public_url.check()?;
        settings.trusted_proxy_ranges = parse_trusted_proxies(&settings.trusted_proxies)?;
        settings.check_database_url()?;
        Ok(settings)
    }

    /// Reads `.env` from `path`, with real variables winning.
    ///
    /// The file is only a convenience: a value in `process` overrides it, and a
    /// missing file is not an error. A removed authentication variable found in
    /// either the file or the process logs one warning and is otherwise ignored.
    ///
    /// # Errors
    ///
    /// Returns [`SettingsError::EnvFile`] when the file exists but cannot be read
    /// or parsed, and the same errors [`Settings::from_map`] gives.
    pub fn from_env() -> Result<Self, SettingsError> {
        let values = environment_values(Path::new(".env"), std::env::vars())?;
        warn_removed_settings(&values);
        Self::from_map(&values)
    }

    /// Refuses a value that no configuration of its field could mean.
    ///
    /// The fields' meanings are narrower than their types: a NaN decay scored
    /// every Test 1.0 because `f64::min` answers the other operand, a window of 0
    /// weighed no Execution at all, and a poll of 0 made the worker query with no
    /// wait. Such a value stops the process at start-up, and the error names the
    /// variable rather than the value of a secret.
    ///
    /// # Errors
    ///
    /// Returns [`SettingsError::OutOfRange`] naming the variable and the range
    /// the field accepts.
    fn validate(&self) -> Result<(), SettingsError> {
        at_least("SCORE_WINDOW", &self.score_window, &1)?;
        fraction("SCORE_DECAY", self.score_decay)?;
        at_least("BROKEN_STREAK", &self.broken_streak, &0)?;
        // 0 would leave every Test inside the window forever, so nothing is new.
        at_least("NEW_TEST_DAYS", &self.new_test_days, &1)?;
        fraction("ISSUE_MIN_SCORE", self.issue_min_score)?;
        at_least("ISSUE_MIN_PROVEN_FLAKES", &self.issue_min_proven_flakes, &0)?;
        at_least("ISSUE_MIN_FAILURES", &self.issue_min_failures, &0)?;
        at_least("SYNC_BATCH", &self.sync_batch, &0)?;
        at_least("FIXED_STREAK", &self.fixed_streak, &0)?;
        at_least("REOPEN_DAYS", &self.reopen_days, &0)?;
        wait_of("SYNC_BUDGET_SECONDS", self.sync_budget_seconds)?;
        fraction("FLAKE_THRESHOLD", self.flake_threshold)?;
        fraction("RECOVER_THRESHOLD", self.recover_threshold)?;
        // The Recover threshold is the floor of a band that starts at the Flake
        // threshold, so a value above it describes no band at all: a row would
        // never leave the flaky state it just entered.
        if self.recover_threshold > self.flake_threshold {
            return Err(out_of_range(
                "RECOVER_THRESHOLD",
                self.recover_threshold,
                &format!("a number from 0 to {}", self.flake_threshold),
            ));
        }
        share("INFRA_FAIL_SHARE", self.infra_fail_share)?;
        at_least("INFRA_MIN_TESTS", &self.infra_min_tests, &1)?;
        wait_of(
            "DB_COMMAND_TIMEOUT_SECONDS",
            self.db_command_timeout_seconds,
        )?;
        at_least("MAX_REPORT_RETRIES", &self.max_report_retries, &0)?;
        at_least("REPORT_RETENTION_DAYS", &self.report_retention_days, &0)?;
        at_least(
            "FAILED_REPORT_RETENTION_DAYS",
            &self.failed_report_retention_days,
            &0,
        )?;
        at_least(
            "EXECUTION_RETENTION_DAYS",
            &self.execution_retention_days,
            &0,
        )?;
        at_least(
            "SCORE_HISTORY_RETENTION_DAYS",
            &self.score_history_retention_days,
            &0,
        )?;
        at_least("AUDIT_RETENTION_DAYS", &self.audit_retention_days, &1)?;
        let _ = parse_trusted_proxies(&self.trusted_proxies)?;
        at_least("PRUNE_BATCH", &self.prune_batch, &1)?;
        wait_of("PRUNE_TIME_BUDGET_SECONDS", self.prune_time_budget_seconds)?;
        Ok(())
    }

    /// Refuses a non-PostgreSQL database URL.
    ///
    /// # Errors
    ///
    /// Returns [`SettingsError::NotPostgres`] when
    /// [`flakeradar_db::is_postgres_url`] refuses the URL, so the accepted
    /// PostgreSQL spellings are stated once, in the module that opens the pool.
    /// The URL is not repeated in the error: it holds the database password.
    fn check_database_url(&self) -> Result<(), SettingsError> {
        if flakeradar_db::is_postgres_url(self.database_url.expose()) {
            return Ok(());
        }
        Err(SettingsError::NotPostgres)
    }

    /// The retention settings one prune run reads.
    ///
    /// The database layer cannot depend on this module, so it takes only the
    /// values retention reads.
    #[must_use]
    pub fn retention(&self) -> flakeradar_db::retention::RetentionSettings {
        flakeradar_db::retention::RetentionSettings {
            report_days: self.report_retention_days,
            failed_report_days: self.failed_report_retention_days,
            execution_days: self.execution_retention_days,
            history_days: self.score_history_retention_days,
            audit_days: self.audit_retention_days,
            batch: self.prune_batch,
            time_budget_seconds: self.prune_time_budget_seconds,
        }
    }

    /// The intervals the Report worker runs on.
    #[must_use]
    pub fn worker(&self) -> crate::worker::WorkerSettings {
        crate::worker::WorkerSettings::from_settings(self)
    }

    /// The filing work's view of these settings.
    ///
    /// The struct lives with its consumers in [`crate::trackers`], which reads
    /// only these values: the public URL stays flat because the webhook render
    /// shares it.
    #[must_use]
    pub fn filing(&self) -> crate::trackers::TrackerSettings {
        crate::trackers::TrackerSettings {
            issue_min_score: self.issue_min_score,
            issue_min_proven_flakes: self.issue_min_proven_flakes,
            issue_min_failures: self.issue_min_failures,
            sync_batch: self.sync_batch,
            fixed_streak: self.fixed_streak,
            close_fixed: self.close_fixed,
            reopen_days: self.reopen_days,
            sync_budget_seconds: self.sync_budget_seconds,
        }
    }

    /// The database settings the connection pool is built with.
    ///
    /// # Errors
    ///
    /// Returns [`flakeradar_db::DbError::InvalidTimeout`] when the configured
    /// command timeout is not a positive number of seconds.
    pub fn database_settings(&self) -> Result<flakeradar_db::DbSettings, flakeradar_db::DbError> {
        flakeradar_db::DbSettings::new(self.db_command_timeout_seconds)
    }

    /// The trusted proxy addresses and ranges the client IP rule reads.
    #[must_use]
    pub fn trusted_proxy_nets(&self) -> &[ipnet::IpNet] {
        &self.trusted_proxy_ranges
    }

    /// The CORS origins, split on commas.
    ///
    /// A space after a comma stays part of the origin, so an operator who typed one
    /// configured an origin no browser sends. Blank entries are dropped because no
    /// `Origin` header is empty.
    #[must_use]
    pub fn cors_origin_list(&self) -> Vec<String> {
        self.cors_origins
            .split(',')
            .filter(|origin| !origin.is_empty())
            .map(str::to_owned)
            .collect()
    }
}

/// The two variables that no longer configure the server.
pub const REMOVED_VARIABLES: [&str; 2] = ["FLAKERADAR_API_TOKEN", "FLAKERADAR_ALLOW_INSECURE"];

/// Warns once when a removed authentication setting is still present.
///
/// The variable names are logged, never their values: `FLAKERADAR_API_TOKEN`
/// held a secret. Startup continues because the new authentication path needs no
/// migration and refusing to start would strand an upgrade.
const REMOVED_SETTINGS_WARNING: &str = "removed authentication settings are ignored; use Users and API tokens instead (see docs/upgrading-to-0.5.md)";

fn warn_removed_settings(values: &BTreeMap<String, String>) {
    let present: Vec<&str> = REMOVED_VARIABLES
        .into_iter()
        .filter(|name| values.contains_key(*name))
        .collect();
    if present.is_empty() {
        return;
    }
    let variables = present.join(", ");
    tracing::warn!(name: "settings.removed", variables = %variables, message = REMOVED_SETTINGS_WARNING);
}

/// The variables from the `.env` file at `path` overlaid with `process`.
///
/// `process` wins, so a deployment's real environment always beats a developer's
/// file. Every variable is collected and unknown ones are ignored by
/// [`Settings::from_map`].
///
/// # Errors
///
/// Returns [`SettingsError::EnvFile`] when the file exists but cannot be read, and
/// [`SettingsError::EnvFileLine`] when a line of it is not an assignment. A
/// missing file contributes nothing.
fn environment_values(
    path: &Path,
    process: impl Iterator<Item = (String, String)>,
) -> Result<BTreeMap<String, String>, SettingsError> {
    let mut values = BTreeMap::new();
    if path.is_file() {
        values.extend(dotenv_values(path)?);
    }
    values.extend(process);
    Ok(values)
}

/// Every variable the `.env` file at `path` sets.
///
/// A line that does not parse is refused by its number and never by its text:
/// the file holds tokens, and this error is what `main` logs.
fn dotenv_values(path: &Path) -> Result<BTreeMap<String, String>, SettingsError> {
    let file = std::fs::File::open(path).map_err(|source| SettingsError::EnvFile {
        path: path.display().to_string(),
        source,
    })?;
    let mut lines = LineCounted::new(std::io::BufReader::new(file));
    let mut values = BTreeMap::new();
    let mut failure = None;
    for entry in dotenvy::from_read_iter(&mut lines) {
        match entry {
            Ok((key, value)) => {
                let _ = values.insert(key, value);
            }
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    if let Some(error) = failure {
        return Err(dotenv_error(path, &lines, error));
    }
    Ok(values)
}

/// The settings error a `.env` read failure deserves.
fn dotenv_error(
    path: &Path,
    lines: &LineCounted<impl std::io::BufRead>,
    error: dotenvy::Error,
) -> SettingsError {
    let path = path.display().to_string();
    match error {
        dotenvy::Error::LineParse(text, _index) => SettingsError::EnvFileLine {
            path,
            line: lines.first_line_of(&text),
        },
        other => SettingsError::EnvFile {
            path,
            source: std::io::Error::other(other.to_string()),
        },
    }
}

/// A reader that counts the lines it has handed out.
///
/// `dotenvy` reports a malformed `.env` line by its text and its position within
/// that text, never by its line number, so the number comes from here: the reader
/// hands out one line per `read` call, which keeps `dotenvy`'s buffer from
/// running ahead of the line it is parsing.
struct LineCounted<R> {
    inner: R,
    /// How many line breaks `inner` has handed out.
    breaks: usize,
    /// Whether the last byte handed out was a line break.
    ended_line: bool,
}

impl<R: std::io::BufRead> LineCounted<R> {
    /// Reads `inner` one line at a time.
    fn new(inner: R) -> Self {
        Self {
            inner,
            breaks: 0,
            ended_line: false,
        }
    }

    /// The 1-based number of the line `text` starts on.
    ///
    /// `text` is what `dotenvy` refused: either a fragment of the line it was
    /// parsing, or every line it had read when a quote was left open. Both end at
    /// the last byte read, so the fragment's first line is that byte's line minus
    /// the line breaks inside the fragment.
    fn first_line_of(&self, text: &str) -> usize {
        let current = if self.ended_line {
            self.breaks
        } else {
            self.breaks.saturating_add(1)
        };
        let inside = text.matches('\n').count();
        let first = if text.ends_with('\n') {
            current.saturating_sub(inside).saturating_add(1)
        } else {
            current.saturating_sub(inside)
        };
        first.max(1)
    }
}

impl<R: std::io::BufRead> std::io::Read for LineCounted<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let available = self.inner.fill_buf()?;
        if available.is_empty() || buf.is_empty() {
            return Ok(0);
        }
        // Up to and including the next line break, so a caller's 8 KiB buffer
        // never holds a second line; a line longer than the buffer is split.
        let up_to_break = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |index| index.saturating_add(1));
        let read = up_to_break.min(buf.len());
        for (slot, byte) in buf.iter_mut().zip(available.iter().take(read)) {
            *slot = *byte;
        }
        self.breaks += available
            .iter()
            .take(read)
            .filter(|byte| **byte == b'\n')
            .count();
        self.ended_line = available.iter().take(read).next_back() == Some(&b'\n');
        self.inner.consume(read);
        Ok(read)
    }
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests;
