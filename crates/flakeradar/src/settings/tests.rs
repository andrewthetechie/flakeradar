//! Settings parsing needs no server, so it is checked here.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context as _;

use super::LineCounted;
use super::{
    DEFAULT_DATABASE_URL, DEFAULT_HOST, DEFAULT_PORT, DigestSchedule, REMOVED_VARIABLES, Secret,
    Settings, SettingsError, WebhookFormat, dotenv_values, environment_values, valid_claim_name,
    valid_client_id, warn_removed_settings,
};

/// Every variable `Settings::from_map` reads, without the `FLAKERADAR_`
/// prefix and in alphabetical order: the one list the fixture and the
/// documentation tests compare themselves against.
const VARIABLES: &[&str] = &[
    "AUDIT_RETENTION_DAYS",
    "BROKEN_STREAK",
    "CLOSE_FIXED",
    "CORS_ORIGINS",
    "DATABASE_URL",
    "DB_COMMAND_TIMEOUT_SECONDS",
    "DIGEST",
    "EXECUTION_RETENTION_DAYS",
    "FAILED_REPORT_RETENTION_DAYS",
    "FIXED_STREAK",
    "FLAKE_THRESHOLD",
    "HOST",
    "INFRA_FAIL_SHARE",
    "INFRA_MIN_TESTS",
    "ISSUE_MIN_FAILURES",
    "ISSUE_MIN_PROVEN_FLAKES",
    "ISSUE_MIN_SCORE",
    "MAX_REPORT_RETRIES",
    "NEW_TEST_DAYS",
    "OAUTH_CLIENT_METADATA",
    "OIDC_BUTTON_LABEL",
    "OIDC_CLIENT_ID",
    "OIDC_CLIENT_SECRET",
    "OIDC_GROUPS_CLAIM",
    "OIDC_ISSUER",
    "OIDC_LOGIN_MAX_AGE_HOURS",
    "OIDC_SCOPES",
    "OIDC_USERNAME_CLAIM",
    "OTEL_DASHBOARD",
    "PORT",
    "PRUNE_BATCH",
    "PRUNE_INTERVAL_SECONDS",
    "PRUNE_TIME_BUDGET_SECONDS",
    "PUBLIC_URL",
    "RECOVER_THRESHOLD",
    "REOPEN_DAYS",
    "REPORT_RETENTION_DAYS",
    "SCORE_DECAY",
    "SCORE_HISTORY_RETENTION_DAYS",
    "SCORE_WINDOW",
    "SYNC_BATCH",
    "SYNC_BUDGET_SECONDS",
    "TRUSTED_PROXIES",
    "WEBHOOK_FORMAT",
    "WEBHOOK_URLS",
    "WORKER_POLL_SECONDS",
];

/// The `FLAKERADAR_`-prefixed keys `values` holds, in map order.
fn flakeradar_keys(values: &BTreeMap<String, String>) -> Vec<String> {
    values
        .keys()
        .filter(|key| key.starts_with("FLAKERADAR_"))
        .cloned()
        .collect()
}

/// Every name in [`VARIABLES`] with the `FLAKERADAR_` prefix the environment
/// adds: the keys a fixture must hold to cover every setting.
fn documented_variables() -> Vec<String> {
    VARIABLES
        .iter()
        .map(|name| format!("FLAKERADAR_{name}"))
        .collect()
}

/// A settings map holding `pairs`.
fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

#[test]
fn claim_names_and_client_ids_are_non_empty_with_no_controls() {
    assert_eq!(
        valid_claim_name(" preferred_username "),
        Some("preferred_username".to_owned())
    );
    assert_eq!(valid_claim_name("   "), None);
    assert_eq!(valid_claim_name(""), None);
    assert_eq!(valid_claim_name(&"a".repeat(129)), None);
    assert_eq!(valid_claim_name("a\u{7}b"), None);
    assert_eq!(valid_client_id(" client "), Some("client".to_owned()));
    assert_eq!(valid_client_id("   "), None);
    assert_eq!(valid_client_id(""), None);
    assert_eq!(valid_client_id("cli\nent"), None);
}

/// The log lines `body` writes, captured from a subscriber installed for it.
fn captured_log(body: impl FnOnce()) -> String {
    /// An `io::Write` that appends to the shared buffer.
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&lines);
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || Sink(Arc::clone(&sink)))
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    body();
    drop(guard);
    let buffer = lines
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    String::from_utf8_lossy(&buffer).into_owned()
}

#[test]
fn every_setting_defaults_to_the_documented_value() {
    // A literal here is the requirement, not a restatement of the code under
    // it: this test is the contract with the deployment. It is not a copy of
    // what `.env.example` and `docs/configuration.md` state, and no test
    // compares a documented default with these values:
    // `every_setting_is_documented` only checks that both documents name every
    // variable, and it is the only test that reads either file.
    let settings = Settings::default();
    assert_eq!(settings.database_url.expose(), DEFAULT_DATABASE_URL);
    assert_eq!(settings.score_window, 50);
    assert_eq!(settings.score_decay, 0.85);
    assert_eq!(settings.broken_streak, 5);
    assert_eq!(settings.new_test_days, 7);
    assert_eq!(settings.issue_min_score, 0.30);
    assert_eq!(settings.issue_min_proven_flakes, 0);
    assert_eq!(settings.issue_min_failures, 0);
    assert_eq!(settings.sync_batch, 2000);
    assert_eq!(settings.fixed_streak, 0);
    assert!(!settings.close_fixed);
    assert_eq!(settings.reopen_days, 30);
    assert_eq!(settings.sync_budget_seconds, 20.0);
    assert_eq!(settings.public_url.as_str(), "");
    assert_eq!(settings.trusted_proxies, "");
    assert!(settings.oauth_client_metadata);
    assert_eq!(settings.audit_retention_days, 90);
    assert_eq!(settings.flake_threshold, 0.30);
    assert_eq!(settings.recover_threshold, 0.20);
    assert_eq!(settings.infra_fail_share, 0.8);
    assert_eq!(settings.infra_min_tests, 20);
    assert_eq!(settings.webhook_urls.expose(), "");
    assert_eq!(settings.webhook_format, WebhookFormat::Json);
    assert_eq!(settings.digest, None);
    assert_eq!(settings.cors_origins, "http://localhost:5173");
    assert_eq!(settings.worker_poll, Duration::from_secs(1));
    assert_eq!(settings.db_command_timeout_seconds, 30.0);
    assert_eq!(settings.max_report_retries, 3);
    assert_eq!(settings.report_retention_days, 7);
    assert_eq!(settings.failed_report_retention_days, 0);
    assert_eq!(settings.execution_retention_days, 90);
    assert_eq!(settings.score_history_retention_days, 365);
    assert_eq!(settings.prune_interval, Duration::from_secs(3600));
    assert_eq!(settings.prune_batch, 5000);
    assert_eq!(settings.prune_time_budget_seconds, 60.0);
    assert_eq!(settings.host, DEFAULT_HOST);
    assert_eq!(settings.port, DEFAULT_PORT);
    assert_eq!(Settings::from_map(&BTreeMap::new()).ok(), Some(settings));
}

/// The settings of the web layer hold what the full fixture set.
fn assert_web_settings(settings: &Settings) {
    assert_eq!(settings.public_url.as_str(), "https://flake.example.com");
    assert_eq!(settings.trusted_proxies, "127.0.0.1,10.0.0.0/8");
    assert_eq!(settings.audit_retention_days, 30);
    assert!(!settings.oauth_client_metadata);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one test sets every documented setting from its variable"
)]
fn every_setting_can_be_set_from_its_variable() {
    let values = map(&[
        ("FLAKERADAR_DATABASE_URL", "postgres://u@h/d"),
        ("FLAKERADAR_SCORE_WINDOW", "7"),
        ("FLAKERADAR_SCORE_DECAY", "0.5"),
        ("FLAKERADAR_BROKEN_STREAK", "2"),
        ("FLAKERADAR_ISSUE_MIN_SCORE", "0.4"),
        ("FLAKERADAR_SYNC_BUDGET_SECONDS", "10"),
        ("FLAKERADAR_ISSUE_MIN_PROVEN_FLAKES", "3"),
        ("FLAKERADAR_ISSUE_MIN_FAILURES", "4"),
        ("FLAKERADAR_SYNC_BATCH", "10"),
        ("FLAKERADAR_FIXED_STREAK", "11"),
        ("FLAKERADAR_CLOSE_FIXED", "true"),
        ("FLAKERADAR_REOPEN_DAYS", "7"),
        ("FLAKERADAR_PUBLIC_URL", "https://flake.example.com"),
        ("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1,10.0.0.0/8"),
        ("FLAKERADAR_OAUTH_CLIENT_METADATA", "false"),
        ("FLAKERADAR_OIDC_BUTTON_LABEL", "Company login"),
        ("FLAKERADAR_OIDC_CLIENT_ID", "client-1"),
        ("FLAKERADAR_OIDC_CLIENT_SECRET", "client-secret"),
        ("FLAKERADAR_OIDC_GROUPS_CLAIM", "groups"),
        (
            "FLAKERADAR_OIDC_ISSUER",
            "https://id.example.com/realms/main",
        ),
        ("FLAKERADAR_OIDC_LOGIN_MAX_AGE_HOURS", "12"),
        ("FLAKERADAR_OIDC_SCOPES", "profile email"),
        ("FLAKERADAR_OIDC_USERNAME_CLAIM", "preferred_username"),
        ("FLAKERADAR_OTEL_DASHBOARD", "true"),
        ("FLAKERADAR_AUDIT_RETENTION_DAYS", "30"),
        ("FLAKERADAR_FLAKE_THRESHOLD", "0.5"),
        ("FLAKERADAR_RECOVER_THRESHOLD", "0.1"),
        ("FLAKERADAR_INFRA_FAIL_SHARE", "0.9"),
        ("FLAKERADAR_INFRA_MIN_TESTS", "30"),
        ("FLAKERADAR_WEBHOOK_URLS", "https://hooks.example.com/a"),
        ("FLAKERADAR_WEBHOOK_FORMAT", "slack"),
        ("FLAKERADAR_DIGEST", "sun@23"),
        (
            "FLAKERADAR_CORS_ORIGINS",
            "https://a.example.com, https://b.example.com",
        ),
        ("FLAKERADAR_WORKER_POLL_SECONDS", "0.05"),
        ("FLAKERADAR_DB_COMMAND_TIMEOUT_SECONDS", "5"),
        ("FLAKERADAR_MAX_REPORT_RETRIES", "9"),
        ("FLAKERADAR_REPORT_RETENTION_DAYS", "1"),
        ("FLAKERADAR_FAILED_REPORT_RETENTION_DAYS", "2"),
        ("FLAKERADAR_EXECUTION_RETENTION_DAYS", "3"),
        ("FLAKERADAR_SCORE_HISTORY_RETENTION_DAYS", "4"),
        ("FLAKERADAR_NEW_TEST_DAYS", "3"),
        ("FLAKERADAR_PRUNE_INTERVAL_SECONDS", "6"),
        ("FLAKERADAR_PRUNE_BATCH", "7"),
        ("FLAKERADAR_PRUNE_TIME_BUDGET_SECONDS", "8"),
        ("FLAKERADAR_HOST", "0.0.0.0"),
        ("FLAKERADAR_PORT", "9000"),
        ("SOME_OTHER_VARIABLE", "ignored"),
    ]);
    // `SOME_OTHER_VARIABLE` stays so "anything else is ignored" is still
    // tested; every other key must be one of the documented variables.
    assert_eq!(
        flakeradar_keys(&values),
        documented_variables(),
        "the fixture sets every documented variable and nothing else"
    );
    let settings = Settings::from_map(&values).expect("the fixture is valid");
    assert_eq!(settings.database_url.expose(), "postgres://u@h/d");
    assert_eq!(settings.score_window, 7);
    assert_eq!(settings.score_decay, 0.5);
    assert_eq!(settings.broken_streak, 2);
    assert_eq!(settings.issue_min_score, 0.4);
    assert_eq!(settings.issue_min_proven_flakes, 3);
    assert_eq!(settings.issue_min_failures, 4);
    assert_eq!(settings.sync_batch, 10);
    assert_eq!(settings.fixed_streak, 11);
    assert!(settings.close_fixed);
    assert_eq!(settings.reopen_days, 7);
    assert_eq!(settings.sync_budget_seconds, 10.0);
    assert_web_settings(&settings);
    let oidc = settings.oidc.as_ref().expect("OIDC settings");
    assert_eq!(oidc.issuer, "https://id.example.com/realms/main");
    assert_eq!(oidc.client_id, "client-1");
    assert_eq!(oidc.client_secret.expose(), "client-secret");
    assert_eq!(oidc.button_label, "Company login");
    assert_eq!(oidc.scopes, ["profile", "email"]);
    assert_eq!(oidc.username_claim, "preferred_username");
    assert_eq!(oidc.groups_claim, "groups");
    assert_eq!(oidc.login_max_age_hours, 12);
    assert_eq!(settings.flake_threshold, 0.5);
    assert_eq!(settings.recover_threshold, 0.1);
    assert_eq!(settings.infra_fail_share, 0.9);
    assert_eq!(settings.infra_min_tests, 30);
    assert_eq!(
        settings.webhook_urls.expose(),
        "https://hooks.example.com/a"
    );
    assert_eq!(settings.webhook_format, WebhookFormat::Slack);
    assert_eq!(
        settings.digest,
        Some(DigestSchedule {
            weekday: chrono::Weekday::Sun,
            hour: 23,
        })
    );
    // The space after the comma is part of the second origin: splitting is all
    // this reader does.
    assert_eq!(
        settings.cors_origin_list(),
        ["https://a.example.com", " https://b.example.com"]
    );
    assert_eq!(settings.worker_poll, Duration::from_millis(50));
    assert_eq!(settings.db_command_timeout_seconds, 5.0);
    assert_eq!(settings.max_report_retries, 9);
    assert_eq!(settings.report_retention_days, 1);
    assert_eq!(settings.failed_report_retention_days, 2);
    assert_eq!(settings.execution_retention_days, 3);
    assert_eq!(settings.score_history_retention_days, 4);
    assert_eq!(settings.new_test_days, 3);
    assert_eq!(settings.prune_interval, Duration::from_secs(6));
    assert_eq!(settings.prune_batch, 7);
    assert_eq!(settings.prune_time_budget_seconds, 8.0);
    assert_eq!(settings.host, "0.0.0.0");
    assert_eq!(settings.port, 9000);
    assert!(
        !settings.telemetry.dashboard,
        "no endpoint, so the dashboard is off"
    );
}

/// The names in [`VARIABLES`] that one of the two configuration documents
/// fails to name, each as a message that says which document and which
/// variable. `.env.example` needs a line holding `FLAKERADAR_<NAME>=`;
/// `docs/configuration.md` needs a table row whose first cell holds
/// `` `<NAME>` ``, because some rows name two or three variables.
fn undocumented(env_text: &str, docs_text: &str) -> Vec<String> {
    let mut missing = Vec::new();
    for name in VARIABLES {
        let needle = format!("FLAKERADAR_{name}=");
        if !env_text.lines().any(|line| line.contains(&needle)) {
            missing.push(format!(".env.example names no {needle}"));
        }
        let cell = format!("`{name}`");
        let has_row = docs_text
            .lines()
            .filter(|line| line.starts_with('|'))
            .any(|line| {
                line.split('|')
                    .nth(1)
                    .is_some_and(|first| first.contains(&cell))
            });
        if !has_row {
            missing.push(format!(
                "docs/configuration.md has no table row whose first cell holds {cell}"
            ));
        }
    }
    missing
}

/// The two configuration documents, read from the workspace root.
fn configuration_documents() -> (String, String) {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|directory| {
            directory.join("Cargo.toml").is_file() && directory.join("crates").is_dir()
        })
        .expect("the workspace root holds Cargo.toml and crates/");
    let env_path = root.join(".env.example");
    let docs_path = root.join("docs/configuration.md");
    // Each message names its own file, because a missing document is the
    // failure an operator has to fix, and `expect` adds the `io::Error`.
    let env =
        std::fs::read_to_string(env_path).expect("the checkout's .env.example should be there");
    let docs = std::fs::read_to_string(docs_path)
        .expect("the checkout's docs/configuration.md should be there");
    (env, docs)
}

/// A fixture `.env.example` and a fixture `docs/configuration.md` that name
/// every variable in [`VARIABLES`], except that `skip_env` is missing from the
/// first and `skip_docs` from the second.
fn fixture_documents(skip_env: Option<&str>, skip_docs: Option<&str>) -> (String, String) {
    use std::fmt::Write as _;

    let mut env = String::new();
    let mut docs = String::new();
    for name in VARIABLES {
        if Some(*name) != skip_env {
            // Writing into a `String` never fails.
            writeln!(env, "# FLAKERADAR_{name}=1").expect("the fixture is a `String`");
        }
        if Some(*name) != skip_docs {
            writeln!(docs, "| `{name}` | x | y |").expect("the fixture is a `String`");
        }
    }
    (env, docs)
}

#[test]
fn every_setting_is_documented() {
    // The only test that reads either document, and it checks only that each
    // variable is named there: no test compares a documented default with the
    // code's, which `every_setting_defaults_to_the_documented_value` pins with
    // its own literals.
    let (env, docs) = configuration_documents();
    assert_eq!(
        undocumented(&env, &docs),
        Vec::<String>::new(),
        "both documents must name every variable `Settings::from_map` reads"
    );
}

#[test]
fn a_document_that_omits_a_variable_names_it_and_the_file() {
    // A fixture rather than the real documents, so the report itself is what
    // this test proves and neither file is edited to watch it fail.
    let (env, docs) = fixture_documents(None, None);
    assert_eq!(
        undocumented(&env, &docs),
        Vec::<String>::new(),
        "a fixture that names every variable passes"
    );

    let (env_missing, _) = fixture_documents(Some("PRUNE_BATCH"), None);
    let missing = undocumented(&env_missing, &docs);
    assert_eq!(
        missing.len(),
        1,
        "one omitted name is one message: {missing:?}"
    );
    let report = missing.first().expect("the check reported one message");
    assert!(
        report.contains("PRUNE_BATCH"),
        "the report names the variable: {report}"
    );
    assert!(
        report.contains(".env.example"),
        "the report names the file: {report}"
    );

    let (_, docs_missing) = fixture_documents(None, Some("PRUNE_BATCH"));
    let missing = undocumented(&env, &docs_missing);
    assert_eq!(
        missing.len(),
        1,
        "one omitted name is one message: {missing:?}"
    );
    let report = missing.first().expect("the check reported one message");
    assert!(
        report.contains("PRUNE_BATCH"),
        "the report names the variable: {report}"
    );
    assert!(
        report.contains("docs/configuration.md"),
        "the report names the file: {report}"
    );
}

#[test]
fn a_trusted_proxy_must_be_an_ip_address_or_cidr_range() {
    for value in ["not-an-ip", "10.0.0.0/33", "1.2.3.4 extra"] {
        let error = Settings::from_map(&map(&[("FLAKERADAR_TRUSTED_PROXIES", value)]))
            .expect_err("an invalid trusted proxy is refused");
        assert!(matches!(error, SettingsError::OutOfRange { .. }));
        assert!(error.to_string().contains("TRUSTED_PROXIES"), "{error}");
    }
    let settings = Settings::from_map(&map(&[(
        "FLAKERADAR_TRUSTED_PROXIES",
        "127.0.0.1, 10.0.0.0/8, ,::1",
    )]))
    .expect("valid proxies");
    assert_eq!(settings.trusted_proxy_nets().len(), 3);
}

#[test]
fn a_boolean_takes_every_spelling_it_documents() {
    // The short `t`/`f` and `y`/`n` forms are how an operator writes a flag
    // in a shell, so a shell spelling starts the server.
    for text in ["1", "true", "TRUE", "yes", "On", "t", "T", "y", "Y"] {
        let settings = Settings::from_map(&map(&[("FLAKERADAR_CLOSE_FIXED", text)]))
            .expect("the value is a boolean");
        assert!(settings.close_fixed, "{text}");
    }
    for text in ["0", "false", "No", "OFF", "f", "F", "n", "N"] {
        let settings = Settings::from_map(&map(&[("FLAKERADAR_CLOSE_FIXED", text)]))
            .expect("the value is a boolean");
        assert!(!settings.close_fixed, "{text}");
    }
}

#[test]
fn a_whole_number_takes_every_spelling_the_wire_does() {
    // The spellings a request body takes are the spellings an environment
    // variable takes: a trailing zero fraction and underscores between
    // digits are both part of a whole number.
    for (text, expected) in [
        ("5", 5),
        ("5.0", 5),
        ("5.000", 5),
        ("+5", 5),
        ("05", 5),
        (" 5 ", 5),
        ("1_000", 1000),
    ] {
        let settings = Settings::from_map(&map(&[("FLAKERADAR_SCORE_WINDOW", text)]))
            .expect("the value is a whole number");
        assert_eq!(settings.score_window, expected, "{text}");
    }
    for text in ["0x10", "1.5", "1e3", "", "many", "1__0"] {
        let error = Settings::from_map(&map(&[("FLAKERADAR_SCORE_WINDOW", text)]))
            .expect_err("the value is no whole number");
        assert!(
            error.to_string().contains("FLAKERADAR_SCORE_WINDOW"),
            "{text}"
        );
    }
}

#[test]
fn a_padded_boolean_is_refused() {
    // The spelling is compared exactly, so
    // `FLAKERADAR_CLOSE_FIXED=" true "` is an error rather than true,
    // and the server does not start.
    for text in [" yes ", "true ", " on"] {
        let error = Settings::from_map(&map(&[("FLAKERADAR_CLOSE_FIXED", text)]))
            .expect_err("a padded spelling is not a boolean");
        assert!(error.to_string().contains("FLAKERADAR_CLOSE_FIXED"));
    }
}

#[test]
fn a_number_ignores_surrounding_space() {
    let settings = Settings::from_map(&map(&[
        ("FLAKERADAR_SCORE_WINDOW", " 7 "),
        ("FLAKERADAR_SCORE_DECAY", "0.5\t"),
        ("FLAKERADAR_PORT", " 9000\n"),
    ]))
    .expect("a number read from text ignores surrounding whitespace");
    assert_eq!(settings.score_window, 7);
    assert_eq!(settings.score_decay, 0.5);
    assert_eq!(settings.port, 9000);
    assert!(
        !settings.telemetry.dashboard,
        "no endpoint, so the dashboard is off"
    );
}

#[test]
fn a_webhook_format_must_be_one_of_the_two_names_exactly() {
    let error = Settings::from_map(&map(&[("FLAKERADAR_WEBHOOK_FORMAT", " json ")]))
        .expect_err("the two names are compared exactly");
    assert!(error.to_string().contains("FLAKERADAR_WEBHOOK_FORMAT"));
}

#[test]
fn a_bad_value_names_the_variable_it_came_from() {
    let cases: &[(&str, &str)] = &[
        ("FLAKERADAR_SCORE_WINDOW", "many"),
        ("FLAKERADAR_SCORE_DECAY", "high"),
        ("FLAKERADAR_CLOSE_FIXED", "perhaps"),
        ("FLAKERADAR_PORT", "65536"),
        ("FLAKERADAR_PORT", "eighty"),
        ("FLAKERADAR_WEBHOOK_FORMAT", "xml"),
        // A schedule is exact too: an out-of-range hour, a whole day name and
        // a one-digit hour are all start-up failures rather than a digest that
        // quietly never goes out.
        ("FLAKERADAR_DIGEST", "fri@24"),
        ("FLAKERADAR_DIGEST", "monday@09"),
        ("FLAKERADAR_DIGEST", "mon@9"),
        ("FLAKERADAR_PRUNE_BATCH", "1.5"),
        // A wait that is no number at all, which is what an operator who
        // writes a unit gets.
        ("FLAKERADAR_WORKER_POLL_SECONDS", "5s"),
        ("FLAKERADAR_DB_COMMAND_TIMEOUT_SECONDS", "soon"),
    ];
    for (variable, value) in cases {
        let error =
            Settings::from_map(&map(&[(variable, value)])).expect_err("the value is invalid");
        match &error {
            SettingsError::InvalidValue {
                variable: named, ..
            } => assert_eq!(named, variable),
            other => panic!("unexpected error for {variable}: {other}"),
        }
        assert!(error.to_string().contains(variable), "{error}");
        assert!(error.to_string().contains(value), "{error}");
    }
}

#[test]
fn a_public_url_is_parsed_into_a_normalized_origin() {
    for value in [
        "HTTPS://Flake.Example.com",
        "https://flake.example.com:443",
        "HTTPS://Flake.Example.com:443/",
        "  https://flake.example.com  ",
    ] {
        let settings = Settings::from_map(&map(&[("FLAKERADAR_PUBLIC_URL", value)]))
            .expect("the fixture is valid");
        assert_eq!(
            settings.public_url.origin().as_deref(),
            Some("https://flake.example.com"),
            "{value}"
        );
        assert!(settings.public_url.is_https(), "{value}");
        assert_eq!(
            settings.public_url.issuer().as_deref(),
            Some("https://flake.example.com"),
            "{value}"
        );
    }
    let path = Settings::from_map(&map(&[(
        "FLAKERADAR_PUBLIC_URL",
        "HTTPS://Flake.Example.com:443/app",
    )]))
    .expect("the fixture is valid");
    assert_eq!(
        path.public_url.origin().as_deref(),
        Some("https://flake.example.com")
    );
    assert!(path.public_url.is_https());
    assert_eq!(path.public_url.issuer(), None);
}

#[test]
fn a_public_url_on_another_scheme_is_no_oauth_issuer() {
    let public = super::PublicUrl::parse("ftp://flake.example.com");
    assert!(!public.is_https());
    assert_eq!(public.issuer(), None);
}

#[test]
fn an_empty_digest_is_off() {
    // The variable is present but empty, which is what an operator who means
    // "no digest" types: `Raw::raw` hands back `Some("")`, so this is the one
    // arm a number does not share.
    let settings = Settings::from_map(&map(&[("FLAKERADAR_DIGEST", "")]))
        .expect("an empty digest is off, not invalid");
    assert_eq!(settings.digest, None);
}

#[test]
fn an_unreadable_digest_names_the_documented_form() {
    for value in ["fri@24", "monday@09", "mon@9"] {
        let error = Settings::from_map(&map(&[("FLAKERADAR_DIGEST", value)]))
            .expect_err("only a spelled schedule is a schedule");
        assert!(
            matches!(error, SettingsError::InvalidValue { .. }),
            "unexpected error for {value}: {error}"
        );
        let message = error.to_string();
        assert!(message.contains("FLAKERADAR_DIGEST"), "{message}");
        assert!(message.contains("mon@09"), "{message}");
    }
}

#[test]
fn an_empty_value_is_not_a_default() {
    let error = Settings::from_map(&map(&[("FLAKERADAR_SCORE_WINDOW", "")]))
        .expect_err("an empty integer is invalid");
    assert!(matches!(error, SettingsError::InvalidValue { .. }));
}

#[test]
fn a_secret_never_appears_in_a_debug_line() {
    let settings = Settings::from_map(&map(&[
        (
            "FLAKERADAR_WEBHOOK_URLS",
            "https://hooks.example.com/T000/B000/xyz",
        ),
        // The database URL holds the password, so it is a credential too.
        (
            "FLAKERADAR_DATABASE_URL",
            "postgresql://flakeradar:s3cret-password@db:5432/flakeradar",
        ),
    ]))
    .expect("the fixture is valid");
    let printed = format!("{settings:?}");
    assert!(!printed.contains("hooks.example.com"), "{printed}");
    assert!(!printed.contains("s3cret-password"), "{printed}");
    assert!(printed.contains("Secret(..)"), "{printed}");
    // The wrapper redacts whatever it holds, including the empty default.
    assert_eq!(format!("{:?}", Secret::new("s3cret")), "Secret(..)");
}

#[test]
fn the_lock_session_never_prints_its_database_password() {
    let lock = crate::worker::AdvisoryLock::new(
        "postgresql://flakeradar:s3cret-password@db:5432/flakeradar",
        flakeradar_db::DbSettings::default(),
    );
    let printed = format!("{lock:?}");
    assert!(!printed.contains("s3cret-password"), "{printed}");
    assert!(printed.contains("Secret(..)"), "{printed}");
}

#[test]
fn cors_origins_split_on_commas_without_trimming() {
    let settings = Settings::from_map(&map(&[(
        "FLAKERADAR_CORS_ORIGINS",
        "http://localhost:5173,, https://a.example.com ,",
    )]))
    .expect("the fixture is valid");
    // Splitting keeps every space, so an origin written with one never
    // matched the header a browser sends.
    assert_eq!(
        settings.cors_origin_list(),
        ["http://localhost:5173", " https://a.example.com "]
    );
    assert_eq!(
        Settings::default().cors_origin_list(),
        ["http://localhost:5173"]
    );
}

#[test]
fn a_read_into_an_empty_buffer_answers_zero() {
    let mut lines = LineCounted::new(std::io::Cursor::new(b"A=1\nB=2\n".to_vec()));
    assert_eq!(std::io::Read::read(&mut lines, &mut []).expect("a read"), 0);
    // The zero-length read consumed nothing, so the next read is the first line.
    let mut buf = [0_u8; 4];
    assert_eq!(
        std::io::Read::read(&mut lines, &mut buf).expect("a read"),
        4
    );
    assert_eq!(&buf, b"A=1\n");
}

#[test]
fn a_removed_authentication_setting_logs_one_warning_and_never_its_value() {
    for present in REMOVED_VARIABLES {
        let values = map(&[(present, "s3cret-token-value")]);
        let logged = captured_log(|| warn_removed_settings(&values));
        assert!(logged.contains(present), "{present}: {logged}");
        assert!(logged.contains("ignored"), "{present}: {logged}");
        assert!(
            logged.contains("Users and API tokens"),
            "{present}: {logged}"
        );
        assert!(
            logged.contains("docs/upgrading-to-0.5.md"),
            "{present}: {logged}"
        );
        assert!(
            !logged.contains("s3cret-token-value"),
            "{present}: {logged}"
        );
        assert_eq!(
            logged
                .matches("removed authentication settings are ignored")
                .count(),
            1,
            "one warning: {present}: {logged}"
        );
    }
    let both = map(&[
        ("FLAKERADAR_API_TOKEN", "one"),
        ("FLAKERADAR_ALLOW_INSECURE", "two"),
    ]);
    let logged = captured_log(|| warn_removed_settings(&both));
    assert_eq!(
        logged
            .matches("removed authentication settings are ignored")
            .count(),
        1,
        "both settings make one warning: {logged}"
    );
    let none = map(&[("FLAKERADAR_PORT", "9000")]);
    assert_eq!(captured_log(|| warn_removed_settings(&none)), "");
}

#[test]
fn a_command_timeout_of_zero_is_refused() {
    let error = Settings::from_map(&map(&[("FLAKERADAR_DB_COMMAND_TIMEOUT_SECONDS", "0")]))
        .expect_err("a zero timeout would cancel every statement");
    assert!(
        error
            .to_string()
            .contains("FLAKERADAR_DB_COMMAND_TIMEOUT_SECONDS"),
        "{error}"
    );
    // The pool's own settings refuse it as well, for a caller that builds
    // them without going through the environment.
    flakeradar_db::DbSettings::new(0.0).expect_err("a zero timeout is refused");
    assert_eq!(
        Settings::default()
            .database_settings()
            .ok()
            .map(flakeradar_db::DbSettings::command_timeout),
        Some(Duration::from_secs(30))
    );
}

/// The path of a `.env` fixture in the temporary directory.
fn dotenv_fixture(name: &str, contents: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("flakeradar-env-{}-{name}", std::process::id()));
    std::fs::write(&path, contents).expect("the fixture is written");
    path
}

#[test]
fn dotenv_values_are_read_and_the_environment_wins() {
    let path = dotenv_fixture("merge", "FLAKERADAR_SCORE_WINDOW=7\nFLAKERADAR_PORT=9000\n");
    let process = vec![("FLAKERADAR_SCORE_WINDOW".to_owned(), "9".to_owned())];
    let values = environment_values(&path, process.into_iter()).expect("the fixture parses");
    let settings = Settings::from_map(&values).expect("the fixture is valid");
    assert_eq!(settings.score_window, 9);
    assert_eq!(settings.port, 9000);
    std::fs::remove_file(&path).expect("the fixture is removed");
}

#[test]
fn a_missing_dotenv_file_is_not_an_error() {
    let path = std::env::temp_dir().join("flakeradar-env-absent");
    let values = environment_values(&path, std::iter::empty()).expect("a missing file is fine");
    assert!(values.is_empty());
}

#[test]
fn from_env_reads_the_checkout_dotenv() {
    let dir = std::env::temp_dir().join(format!("flakeradar-env-cwd-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the directory is created");
    std::fs::write(dir.join(".env"), "FLAKERADAR_SCORE_WINDOW=7\n")
        .expect("the fixture is written");
    let original = std::env::current_dir().expect("the working directory");
    std::env::set_current_dir(&dir).expect("the working directory changes");

    let settings = Settings::from_env().expect("the file alone holds a valid configuration");

    assert_eq!(settings.score_window, 7);
    std::env::set_current_dir(original).expect("the working directory is restored");
    std::fs::remove_dir_all(&dir).expect("the directory is removed");
}

#[test]
fn a_dotenv_file_that_cannot_be_opened_is_refused_by_its_path() {
    let path = std::env::temp_dir().join(format!("flakeradar-env-gone-{}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let error = dotenv_values(&path).expect_err("a missing file cannot be read");
    assert!(error.to_string().contains("flakeradar-env-gone"), "{error}");
}

#[test]
fn a_dotenv_read_that_fails_midway_is_refused_by_its_path() {
    // A directory opens but cannot be read, so the failure is an IO error
    // rather than a line parse: the error names the file alone.
    let dir = std::env::temp_dir().join(format!("flakeradar-env-dir-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the directory is created");
    let error = dotenv_values(&dir).expect_err("a directory cannot be read as a dotenv file");
    assert!(error.to_string().contains("flakeradar-env-dir"), "{error}");
    std::fs::remove_dir(&dir).expect("the directory is removed");
}

#[test]
fn a_malformed_dotenv_file_names_itself() {
    let path = dotenv_fixture("malformed", "this line has no separator\n");
    let error =
        environment_values(&path, std::iter::empty()).expect_err("a malformed line is refused");
    assert!(error.to_string().contains("flakeradar-env-"), "{error}");
    std::fs::remove_file(&path).expect("the fixture is removed");
}

#[test]
fn a_malformed_dotenv_line_names_its_number_and_never_its_text() {
    // With and without a final newline: both report the line the refused text
    // starts on, and neither repeats the text.
    for (name, contents) in [
        (
            "terminated",
            "FLAKERADAR_PORT=9000\ns3cret-token is not an assignment\n",
        ),
        (
            "unterminated",
            "FLAKERADAR_PORT=9000\ns3cret-token is not an assignment",
        ),
    ] {
        let path = dotenv_fixture(name, contents);
        let error =
            environment_values(&path, std::iter::empty()).expect_err("a malformed line is refused");
        let text = error.to_string();
        assert!(text.contains("line 2"), "{name}: {text}");
        assert!(!text.contains("s3cret-token"), "{name}: {text}");
        std::fs::remove_file(&path).expect("the fixture is removed");
    }
}

#[test]
fn a_dotenv_token_never_reaches_the_log_main_writes() {
    // The `main` path: read the settings, add the context it adds, log the
    // error the way it logs one. A `.env` holds tokens, and an unclosed
    // quote is the mistake `dotenvy` reports by printing the whole line.
    let path = dotenv_fixture(
        "token",
        "FLAKERADAR_PORT=9000\nFLAKERADAR_API_TOKEN=\"s3cret-token\n",
    );
    let logged = captured_log(|| {
        let error = environment_values(&path, std::iter::empty())
            .context("reading the settings")
            .expect_err("the unclosed quote is refused");
        tracing::error!(
            name: "server.exited",
            error = ?error,
            "flakeradar exited with a failure",
        );
    });
    assert!(logged.contains("flakeradar-env-"), "{logged}");
    assert!(logged.contains("line 2"), "{logged}");
    assert!(!logged.contains("s3cret-token"), "{logged}");
    std::fs::remove_file(&path).expect("the fixture is removed");
}

#[test]
fn a_value_no_configuration_of_its_field_could_mean_is_refused() {
    let cases: &[(&str, &str)] = &[
        ("FLAKERADAR_SCORE_DECAY", "NaN"),
        ("FLAKERADAR_SCORE_DECAY", "-0.5"),
        ("FLAKERADAR_SCORE_DECAY", "1.5"),
        ("FLAKERADAR_SCORE_DECAY", "inf"),
        ("FLAKERADAR_FLAKE_THRESHOLD", "-3"),
        ("FLAKERADAR_FLAKE_THRESHOLD", "NaN"),
        ("FLAKERADAR_RECOVER_THRESHOLD", "0.5"),
        ("FLAKERADAR_RECOVER_THRESHOLD", "-1"),
        ("FLAKERADAR_ISSUE_MIN_SCORE", "2"),
        ("FLAKERADAR_SCORE_WINDOW", "-1"),
        ("FLAKERADAR_SCORE_WINDOW", "0"),
        ("FLAKERADAR_WORKER_POLL_SECONDS", "-1"),
        ("FLAKERADAR_WORKER_POLL_SECONDS", "0"),
        ("FLAKERADAR_WORKER_POLL_SECONDS", "NaN"),
        ("FLAKERADAR_PRUNE_INTERVAL_SECONDS", "-3600"),
        ("FLAKERADAR_PRUNE_TIME_BUDGET_SECONDS", "0"),
        ("FLAKERADAR_DB_COMMAND_TIMEOUT_SECONDS", "-1"),
        ("FLAKERADAR_BROKEN_STREAK", "-1"),
        ("FLAKERADAR_FIXED_STREAK", "-2"),
        ("FLAKERADAR_REOPEN_DAYS", "-1"),
        ("FLAKERADAR_SYNC_BATCH", "-5"),
        ("FLAKERADAR_ISSUE_MIN_PROVEN_FLAKES", "-1"),
        ("FLAKERADAR_ISSUE_MIN_FAILURES", "-1"),
        ("FLAKERADAR_MAX_REPORT_RETRIES", "-1"),
        ("FLAKERADAR_REPORT_RETENTION_DAYS", "-1"),
        ("FLAKERADAR_FAILED_REPORT_RETENTION_DAYS", "-1"),
        ("FLAKERADAR_EXECUTION_RETENTION_DAYS", "-30"),
        ("FLAKERADAR_SCORE_HISTORY_RETENTION_DAYS", "-1"),
        ("FLAKERADAR_NEW_TEST_DAYS", "0"),
        ("FLAKERADAR_PRUNE_BATCH", "0"),
        ("FLAKERADAR_INFRA_FAIL_SHARE", "0"),
        ("FLAKERADAR_INFRA_FAIL_SHARE", "1.5"),
        ("FLAKERADAR_INFRA_FAIL_SHARE", "NaN"),
        ("FLAKERADAR_INFRA_MIN_TESTS", "0"),
    ];
    for (variable, value) in cases {
        let error = Settings::from_map(&map(&[(variable, value)]))
            .expect_err("the value is outside what the field means");
        let text = error.to_string();
        assert!(text.contains(variable), "{variable}={value}: {text}");
        assert!(
            text.contains(value),
            "the refusal names the value it read: {variable}={value}: {text}"
        );
    }
}

#[test]
fn a_wait_no_duration_can_hold_is_refused_by_name() {
    // A finite value above 0 is still no wait a `Duration` holds: `1e30`
    // overflows it and `1e-12` rounds to nothing, so either would have become
    // a zero wait at the point of use — a worker querying with no wait and a
    // prune running on every loop. Both are refused at start-up, by name.
    for (variable, value) in [
        ("FLAKERADAR_WORKER_POLL_SECONDS", "1e30"),
        ("FLAKERADAR_WORKER_POLL_SECONDS", "1e-12"),
        ("FLAKERADAR_PRUNE_INTERVAL_SECONDS", "1e30"),
        ("FLAKERADAR_PRUNE_INTERVAL_SECONDS", "1e-12"),
        ("FLAKERADAR_DB_COMMAND_TIMEOUT_SECONDS", "1e30"),
        ("FLAKERADAR_DB_COMMAND_TIMEOUT_SECONDS", "1e-12"),
        ("FLAKERADAR_PRUNE_TIME_BUDGET_SECONDS", "1e30"),
    ] {
        let error = Settings::from_map(&map(&[(variable, value)]))
            .expect_err("no Duration holds this wait");
        assert!(
            matches!(error, SettingsError::OutOfRange { .. }),
            "{variable}={value}: {error}"
        );
        assert!(
            error.to_string().contains(variable),
            "{variable}={value}: {error}"
        );
    }
    // The refusal quotes the value the operator typed, not a rendering of it.
    for (variable, value) in [
        ("FLAKERADAR_WORKER_POLL_SECONDS", "1e30"),
        ("FLAKERADAR_DB_COMMAND_TIMEOUT_SECONDS", "1e30"),
        ("FLAKERADAR_DB_COMMAND_TIMEOUT_SECONDS", "1e-12"),
        ("FLAKERADAR_PRUNE_TIME_BUDGET_SECONDS", "1e30"),
    ] {
        let error = Settings::from_map(&map(&[(variable, value)]))
            .expect_err("no Duration holds this wait");
        assert_eq!(
            error.to_string(),
            format!("{variable}: expected a number of seconds more than 0, got '{value}'")
        );
    }
}

#[test]
fn a_database_url_error_never_carries_the_password() {
    let error = Settings::from_map(&map(&[(
        "FLAKERADAR_DATABASE_URL",
        "sqlite://flakeradar:s3cret-password@db/flakeradar",
    )]))
    .expect_err("sqlite is not PostgreSQL");
    assert!(!error.to_string().contains("s3cret-password"), "{error}");
}

#[test]
fn the_settings_views_and_retention_agree_on_every_default() {
    let settings = Settings::default();
    let clock: flakeradar_db::clock::SharedClock = Arc::new(flakeradar_db::clock::SystemClock);
    let processing = flakeradar_db::processing::ProcessingSettings::default();
    let reads = flakeradar_db::reads::ReadSettings::default();
    let retention = flakeradar_db::retention::RetentionSettings::default();
    // The views are the same types on both sides, so a default that lives in
    // one place and is restated in another cannot drift unnoticed.
    assert_eq!(
        settings.processing(Arc::clone(&clock)).score_window,
        processing.score_window
    );
    assert_eq!(
        settings.reads(Arc::clone(&clock)).score_window,
        reads.score_window
    );
    assert_eq!(
        settings.processing(Arc::clone(&clock)).score_decay,
        processing.score_decay
    );
    assert_eq!(
        settings.processing(Arc::clone(&clock)).broken_streak,
        processing.broken_streak
    );
    assert_eq!(
        settings.reads(Arc::clone(&clock)).broken_streak,
        reads.broken_streak
    );
    assert_eq!(
        settings.processing(Arc::clone(&clock)).flake_threshold,
        processing.flake_threshold
    );
    assert_eq!(
        settings.processing(Arc::clone(&clock)).recover_threshold,
        processing.recover_threshold
    );
    assert_eq!(
        settings.reads(Arc::clone(&clock)).flake_threshold,
        reads.flake_threshold
    );
    assert_eq!(
        settings.reads(Arc::clone(&clock)).new_test_days,
        reads.new_test_days
    );
    assert_eq!(
        settings.processing(Arc::clone(&clock)).max_report_retries,
        processing.max_report_retries
    );
    assert_eq!(
        settings.processing(Arc::clone(&clock)).infra_fail_share,
        processing.infra_fail_share
    );
    assert_eq!(
        settings.processing(Arc::clone(&clock)).infra_min_tests,
        processing.infra_min_tests
    );
    assert_eq!(settings.retention(), retention);
}

#[test]
fn reads_carries_new_test_days_through() {
    let settings = Settings::from_map(&map(&[("FLAKERADAR_NEW_TEST_DAYS", "3")]))
        .expect("the fixture is valid");
    let clock: flakeradar_db::clock::SharedClock = Arc::new(flakeradar_db::clock::SystemClock);
    assert_eq!(settings.reads(clock).new_test_days, 3);
}

#[test]
fn the_filing_projection_agrees_with_the_flat_fields() {
    let settings = Settings::from_map(&map(&[
        ("FLAKERADAR_ISSUE_MIN_SCORE", "0.4"),
        ("FLAKERADAR_ISSUE_MIN_PROVEN_FLAKES", "3"),
        ("FLAKERADAR_ISSUE_MIN_FAILURES", "4"),
        ("FLAKERADAR_SYNC_BATCH", "10"),
        ("FLAKERADAR_FIXED_STREAK", "11"),
        ("FLAKERADAR_CLOSE_FIXED", "true"),
        ("FLAKERADAR_REOPEN_DAYS", "7"),
        ("FLAKERADAR_SYNC_BUDGET_SECONDS", "10"),
    ]))
    .expect("the fixture is valid");
    // Every variable carries a distinct value that its field defaults to
    // neither, so a projection field read from the wrong flat setting shows
    // up here instead of passing on a copied default.
    let github = settings.filing();
    assert_eq!(github.issue_min_score, settings.issue_min_score);
    assert_eq!(
        github.issue_min_proven_flakes,
        settings.issue_min_proven_flakes
    );
    assert_eq!(github.issue_min_failures, settings.issue_min_failures);
    assert_eq!(github.sync_batch, settings.sync_batch);
    assert_eq!(github.fixed_streak, settings.fixed_streak);
    assert_eq!(github.close_fixed, settings.close_fixed);
    assert_eq!(github.reopen_days, settings.reopen_days);
    assert_eq!(github.sync_budget_seconds, settings.sync_budget_seconds);
}

/// Every old GitHub-named setting and what its refusal must name.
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

#[test]
fn every_old_github_setting_stops_start_and_names_its_replacement() {
    for (variable, replacement) in LEGACY_SETTINGS {
        let values = map(&[(variable, "s3cret-old-value")]);
        let error = Settings::from_map(&values).expect_err("an old name stops start-up");
        assert!(
            matches!(
                &error,
                SettingsError::LegacySetting {
                    variable: named,
                    ..
                } if named == variable
            ),
            "{variable}: {error}"
        );
        let text = error.to_string();
        assert!(text.contains(variable), "{text}");
        assert!(text.contains(replacement), "{text}");
        assert!(!text.contains("s3cret-old-value"), "{text}");
    }
}

#[test]
fn an_old_setting_stops_start_from_dotenv_and_from_the_process_map() {
    let missing =
        std::env::temp_dir().join(format!("flakeradar-env-missing-{}", std::process::id()));
    for (variable, _) in LEGACY_SETTINGS {
        let path = dotenv_fixture("legacy", &format!("{variable}=s3cret-old-value\n"));
        let from_file =
            environment_values(&path, std::iter::empty()).expect("the .env fixture reads");
        let error = Settings::from_map(&from_file).expect_err("a .env old name stops start");
        assert!(
            matches!(error, SettingsError::LegacySetting { .. }),
            "{variable}: {error}"
        );
        assert!(!error.to_string().contains("s3cret-old-value"), "{error}");
        std::fs::remove_file(&path).expect("the fixture is removed");

        let from_process = environment_values(
            &missing,
            std::iter::once((variable.to_owned(), "s3cret-old-value".to_owned())),
        )
        .expect("the process map reads");
        let error = Settings::from_map(&from_process).expect_err("a process old name stops start");
        assert!(
            matches!(error, SettingsError::LegacySetting { .. }),
            "{variable}: {error}"
        );
        assert!(!error.to_string().contains("s3cret-old-value"), "{error}");
    }
}

#[test]
fn a_whitespace_only_client_secret_counts_as_missing() {
    let error = Settings::from_map(&map(&[
        ("FLAKERADAR_PUBLIC_URL", "https://flake.example.com"),
        ("FLAKERADAR_OIDC_ISSUER", "https://id.example.com"),
        ("FLAKERADAR_OIDC_CLIENT_ID", "client"),
        ("FLAKERADAR_OIDC_CLIENT_SECRET", "   "),
    ]))
    .expect_err("a whitespace-only secret is not set");
    assert!(
        error.to_string().contains("FLAKERADAR_OIDC_CLIENT_SECRET"),
        "{error}"
    );
    let settings = Settings::from_map(&map(&[
        ("FLAKERADAR_PUBLIC_URL", "https://flake.example.com"),
        ("FLAKERADAR_OIDC_ISSUER", "https://id.example.com"),
        ("FLAKERADAR_OIDC_CLIENT_ID", "client"),
        ("FLAKERADAR_OIDC_CLIENT_SECRET", "  trimmed-secret  "),
    ]))
    .expect("a padded secret is trimmed");
    assert_eq!(
        settings
            .oidc
            .as_ref()
            .expect("OIDC settings")
            .client_secret
            .expose(),
        "trimmed-secret"
    );
}

#[test]
fn incomplete_or_invalid_oidc_settings_name_the_variable_without_the_secret() {
    let error = Settings::from_map(&map(&[(
        "FLAKERADAR_OIDC_ISSUER",
        "https://id.example.com",
    )]))
    .expect_err("missing required provider fields");
    assert!(
        error.to_string().contains("FLAKERADAR_OIDC_CLIENT_ID"),
        "{error}"
    );
    let error = Settings::from_map(&map(&[
        ("FLAKERADAR_PUBLIC_URL", "http://localhost:8000"),
        ("FLAKERADAR_OIDC_ISSUER", "http://id.example.com"),
        ("FLAKERADAR_OIDC_CLIENT_ID", "client"),
        ("FLAKERADAR_OIDC_CLIENT_SECRET", "top-secret"),
    ]))
    .expect_err("provider must use HTTPS off localhost");
    assert!(
        error.to_string().contains("FLAKERADAR_OIDC_ISSUER"),
        "{error}"
    );
    assert!(!error.to_string().contains("top-secret"), "{error}");
    let error = Settings::from_map(&map(&[
        ("FLAKERADAR_PUBLIC_URL", "https://flake.example.com"),
        ("FLAKERADAR_OIDC_ISSUER", "https://id.example.com"),
        ("FLAKERADAR_OIDC_CLIENT_ID", "client"),
        ("FLAKERADAR_OIDC_CLIENT_SECRET", "top-secret"),
        ("FLAKERADAR_OIDC_LOGIN_MAX_AGE_HOURS", "169"),
    ]))
    .expect_err("provider login age must be at most 7 days");
    assert!(
        error
            .to_string()
            .contains("FLAKERADAR_OIDC_LOGIN_MAX_AGE_HOURS"),
        "{error}"
    );
    let error = Settings::from_map(&map(&[
        ("FLAKERADAR_OIDC_ISSUER", "https://id.example.com"),
        ("FLAKERADAR_OIDC_CLIENT_ID", "client"),
        ("FLAKERADAR_OIDC_CLIENT_SECRET", "top-secret"),
    ]))
    .expect_err("provider needs a public URL");
    assert!(
        error.to_string().contains("FLAKERADAR_PUBLIC_URL"),
        "{error}"
    );
    assert!(!error.to_string().contains("top-secret"), "{error}");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers every OIDC validation rule and default"
)]
fn oidc_settings_validation_covers_each_rule_and_default() {
    fn oidc(extra: &[(&str, &str)]) -> BTreeMap<String, String> {
        let mut pairs = vec![
            ("FLAKERADAR_PUBLIC_URL", "https://flake.example.com"),
            ("FLAKERADAR_OIDC_ISSUER", "https://id.example.com"),
            ("FLAKERADAR_OIDC_CLIENT_ID", "client"),
            ("FLAKERADAR_OIDC_CLIENT_SECRET", "top-secret"),
        ];
        for &(key, value) in extra {
            if let Some(index) = pairs.iter().position(|(existing, _)| *existing == key) {
                if value.is_empty() {
                    pairs.remove(index);
                } else {
                    pairs[index] = (key, value);
                }
            } else {
                pairs.push((key, value));
            }
        }
        map(&pairs)
    }

    let minimal = Settings::from_map(&oidc(&[])).expect("minimal OIDC settings parse");
    let parsed_oidc = minimal.oidc.as_ref().expect("OIDC settings");
    assert_eq!(parsed_oidc.button_label, "Sign in with your organization");
    assert_eq!(parsed_oidc.username_claim, "preferred_username");
    assert_eq!(parsed_oidc.groups_claim, "groups");
    assert_eq!(parsed_oidc.login_max_age_hours, 24);
    assert_eq!(parsed_oidc.scopes, Vec::<String>::new());
    assert!(minimal.provider_configured());

    let invalid: Vec<(BTreeMap<String, String>, &str)> = vec![
        (
            oidc(&[("FLAKERADAR_OIDC_ISSUER", "")]),
            "FLAKERADAR_OIDC_ISSUER",
        ),
        (
            oidc(&[("FLAKERADAR_OIDC_CLIENT_SECRET", "")]),
            "FLAKERADAR_OIDC_CLIENT_SECRET",
        ),
        (
            oidc(&[("FLAKERADAR_OIDC_CLIENT_SECRET_FILE", "/tmp/no-such-file")]),
            "FLAKERADAR_OIDC_CLIENT_SECRET_FILE",
        ),
        (
            oidc(&[("FLAKERADAR_OIDC_CLIENT_SECRET_FILE", "/tmp/also-set")]),
            "FLAKERADAR_OIDC_CLIENT_SECRET_FILE",
        ),
        (
            oidc(&[("FLAKERADAR_OIDC_ISSUER", "not a url")]),
            "FLAKERADAR_OIDC_ISSUER",
        ),
        (
            oidc(&[("FLAKERADAR_OIDC_ISSUER", "ftp://id.example.com")]),
            "FLAKERADAR_OIDC_ISSUER",
        ),
        (
            oidc(&[("FLAKERADAR_OIDC_ISSUER", "file:///etc/passwd")]),
            "FLAKERADAR_OIDC_ISSUER",
        ),
        (
            oidc(&[("FLAKERADAR_OIDC_ISSUER", "https://user:pw@id.example.com")]),
            "FLAKERADAR_OIDC_ISSUER",
        ),
        (
            oidc(&[("FLAKERADAR_OIDC_ISSUER", "https://:pass@id.example.com")]),
            "FLAKERADAR_OIDC_ISSUER",
        ),
        (
            oidc(&[("FLAKERADAR_OIDC_ISSUER", "https://id.example.com?x=1")]),
            "FLAKERADAR_OIDC_ISSUER",
        ),
        (
            oidc(&[("FLAKERADAR_OIDC_ISSUER", "https://id.example.com#f")]),
            "FLAKERADAR_OIDC_ISSUER",
        ),
        (
            oidc(&[(
                "FLAKERADAR_OIDC_ISSUER",
                "https://id.example.com/realms\tmain",
            )]),
            "FLAKERADAR_OIDC_ISSUER",
        ),
        (
            oidc(&[("FLAKERADAR_OIDC_CLIENT_ID", "cli\nent")]),
            "FLAKERADAR_OIDC_CLIENT_ID",
        ),
        (
            oidc(&[("FLAKERADAR_OIDC_BUTTON_LABEL", "Sign\nin")]),
            "FLAKERADAR_OIDC_BUTTON_LABEL",
        ),
        (
            oidc(&[("FLAKERADAR_OIDC_SCOPES", "profile\u{7}email")]),
            "FLAKERADAR_OIDC_SCOPES",
        ),
        (
            oidc(&[("FLAKERADAR_OIDC_USERNAME_CLAIM", "bad\u{7}name")]),
            "FLAKERADAR_OIDC_USERNAME_CLAIM",
        ),
        (
            oidc(&[("FLAKERADAR_OIDC_USERNAME_CLAIM", &"a".repeat(129))]),
            "FLAKERADAR_OIDC_USERNAME_CLAIM",
        ),
        (
            oidc(&[("FLAKERADAR_OIDC_GROUPS_CLAIM", "bad\u{7}name")]),
            "FLAKERADAR_OIDC_GROUPS_CLAIM",
        ),
        (
            oidc(&[("FLAKERADAR_OIDC_LOGIN_MAX_AGE_HOURS", "soon")]),
            "FLAKERADAR_OIDC_LOGIN_MAX_AGE_HOURS",
        ),
        (
            oidc(&[("FLAKERADAR_OIDC_LOGIN_MAX_AGE_HOURS", "0")]),
            "FLAKERADAR_OIDC_LOGIN_MAX_AGE_HOURS",
        ),
        (
            oidc(&[("FLAKERADAR_PUBLIC_URL", "https://flake.example.com/path")]),
            "FLAKERADAR_PUBLIC_URL",
        ),
    ];
    for (values, variable) in invalid {
        let error = Settings::from_map(&values).expect_err(variable);
        assert!(error.to_string().contains(variable), "{variable}: {error}");
        assert!(!error.to_string().contains("top-secret"), "{error}");
    }

    for issuer in ["http://localhost:8080/realms/main", "http://[::1]:8080"] {
        let loopback = Settings::from_map(&oidc(&[("FLAKERADAR_OIDC_ISSUER", issuer)]))
            .expect("loopback http issuers are accepted");
        assert_eq!(
            loopback.oidc.as_ref().expect("OIDC settings").issuer,
            issuer
        );
    }

    let scoped = Settings::from_map(&oidc(&[(
        "FLAKERADAR_OIDC_SCOPES",
        "openid profile profile email",
    )]))
    .expect("duplicate and openid scopes are handled");
    assert_eq!(
        scoped.oidc.as_ref().expect("OIDC settings").scopes,
        ["profile", "email"]
    );

    let secret_path =
        std::env::temp_dir().join(format!("flakeradar-oidc-secret-{}", std::process::id()));
    std::fs::write(&secret_path, "file-secret\r\n").expect("the secret file writes");
    let path = secret_path.to_string_lossy().into_owned();
    let from_file = Settings::from_map(&oidc(&[
        ("FLAKERADAR_OIDC_CLIENT_SECRET", ""),
        ("FLAKERADAR_OIDC_CLIENT_SECRET_FILE", &path),
    ]))
    .expect("a secret file is read");
    assert_eq!(
        from_file
            .oidc
            .as_ref()
            .expect("OIDC settings")
            .client_secret
            .expose(),
        "file-secret"
    );
    std::fs::write(&secret_path, "\n \n").expect("the empty secret file writes");
    let empty = Settings::from_map(&oidc(&[
        ("FLAKERADAR_OIDC_CLIENT_SECRET", ""),
        ("FLAKERADAR_OIDC_CLIENT_SECRET_FILE", &path),
    ]))
    .expect_err("an empty secret file is refused");
    assert!(
        empty.to_string().contains("holds no client secret"),
        "{empty}"
    );
    let _ = std::fs::remove_file(&secret_path);
}

#[test]
fn an_oidc_settings_debug_line_redacts_its_client_secret() {
    let settings = Settings::from_map(&map(&[
        ("FLAKERADAR_PUBLIC_URL", "https://flake.example.com"),
        ("FLAKERADAR_OIDC_ISSUER", "https://id.example.com"),
        ("FLAKERADAR_OIDC_CLIENT_ID", "client"),
        ("FLAKERADAR_OIDC_CLIENT_SECRET", "top-secret-value"),
    ]))
    .expect("OIDC settings parse");
    let printed = format!("{:?}", settings.oidc.as_ref().expect("OIDC settings"));
    assert!(!printed.contains("top-secret-value"), "{printed}");
    assert!(printed.contains("Secret(..)"), "{printed}");
    assert!(printed.contains("https://id.example.com"), "{printed}");
    assert_eq!(
        super::PublicUrl::parse("ftp://flake.example.com").issuer(),
        None
    );
}

#[test]
fn an_unreadable_oidc_secret_file_is_refused_by_name() {
    let error = Settings::from_map(&map(&[
        ("FLAKERADAR_PUBLIC_URL", "https://flake.example.com"),
        ("FLAKERADAR_OIDC_ISSUER", "https://id.example.com"),
        ("FLAKERADAR_OIDC_CLIENT_ID", "client"),
        (
            "FLAKERADAR_OIDC_CLIENT_SECRET_FILE",
            "/tmp/flakeradar-no-such-oidc-secret-file",
        ),
    ]))
    .expect_err("an unreadable secret file is refused");
    assert!(
        error
            .to_string()
            .contains("FLAKERADAR_OIDC_CLIENT_SECRET_FILE"),
        "{error}"
    );
}

#[test]
fn every_single_oidc_variable_asks_for_the_issuer_first() {
    for (variable, value) in [
        ("FLAKERADAR_OIDC_CLIENT_ID", "client"),
        ("FLAKERADAR_OIDC_CLIENT_SECRET", "secret"),
        ("FLAKERADAR_OIDC_CLIENT_SECRET_FILE", "/tmp/no-file"),
        ("FLAKERADAR_OIDC_BUTTON_LABEL", "Sign in"),
        ("FLAKERADAR_OIDC_SCOPES", "profile"),
        ("FLAKERADAR_OIDC_USERNAME_CLAIM", "username"),
        ("FLAKERADAR_OIDC_GROUPS_CLAIM", "groups"),
        ("FLAKERADAR_OIDC_LOGIN_MAX_AGE_HOURS", "24"),
    ] {
        let error = Settings::from_map(&map(&[(variable, value)]))
            .expect_err("a partial provider configuration is refused");
        assert!(
            error.to_string().contains("FLAKERADAR_OIDC_ISSUER"),
            "{variable}: {error}"
        );
    }
}
