//! Settings read from `FLAKERADAR_*` variables, through the public reader.
//!
//! Rules that need the private parsing helpers stay in the module's own tests.
//! What a deployment can observe from its variables alone is checked here.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the settings answer something else"
)]

use std::collections::BTreeMap;

use flakeradar::settings::{Settings, SettingsError};
use flakeradar_core::notify::WebhookFormat;

/// The settings `pairs` give, or why they are refused.
fn read(pairs: &[(&str, &str)]) -> Result<Settings, SettingsError> {
    let values: BTreeMap<String, String> = pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    Settings::from_map(&values)
}

#[test]
fn each_webhook_format_name_selects_its_format() {
    for (name, format) in [
        ("json", WebhookFormat::Json),
        ("slack", WebhookFormat::Slack),
    ] {
        let settings = read(&[("FLAKERADAR_WEBHOOK_FORMAT", name)]).expect(name);
        assert_eq!(settings.webhook_format, format, "{name}");
    }
}

#[test]
fn a_postgres_url_is_accepted_with_either_scheme() {
    for url in ["postgresql://u:p@h:5432/d", "postgres://u:p@h:5432/d"] {
        let settings = read(&[("FLAKERADAR_DATABASE_URL", url)]).expect(url);
        assert_eq!(settings.database_url.expose(), url);
    }
}

#[test]
fn any_other_database_url_is_refused_with_the_documented_text() {
    for url in [
        "sqlite:///x.db",
        "postgresql+asyncpg://u:p@h:5432/d",
        "postgresql+psycopg://u:p@h:5432/d",
        "",
    ] {
        let error = read(&[("FLAKERADAR_DATABASE_URL", url)]).expect_err(url);
        assert!(matches!(error, SettingsError::NotPostgres), "{url:?}");
        assert_eq!(
            error.to_string(),
            "FLAKERADAR_DATABASE_URL must be a PostgreSQL URL starting postgresql:// or \
             postgres:// (postgresql://user:pass@host:5432/db)",
            "{url:?}"
        );
    }
}

#[test]
fn audit_retention_days_refuses_zero_with_a_clear_message() {
    let error = read(&[("FLAKERADAR_AUDIT_RETENTION_DAYS", "0")])
        .expect_err("zero would erase the whole Audit log at every prune");
    assert!(matches!(error, SettingsError::OutOfRange { .. }));
    assert_eq!(
        error.to_string(),
        "FLAKERADAR_AUDIT_RETENTION_DAYS: expected 1 or more, got '0'"
    );
    assert_eq!(
        read(&[("FLAKERADAR_AUDIT_RETENTION_DAYS", "1")])
            .expect("one day is the minimum")
            .audit_retention_days,
        1
    );
}

#[test]
fn a_public_url_without_an_http_origin_stops_the_start() {
    for url in ["flake.example.com", "localhost:8000", "ftp://localhost"] {
        let error = read(&[("FLAKERADAR_PUBLIC_URL", url)])
            .expect_err("no browser sends an Origin this setting matches");
        assert_eq!(
            error.to_string(),
            format!(
                "FLAKERADAR_PUBLIC_URL: expected an http:// or https:// URL such as \
                 https://flakeradar.example.com, got '{url}'"
            )
        );
    }
    for url in [
        "",
        "  ",
        "http://localhost:8000",
        "https://flake.example.com/radar",
    ] {
        let _ = read(&[("FLAKERADAR_PUBLIC_URL", url)]).expect("usable or unset");
    }
}

#[test]
fn a_trusted_proxy_with_a_leading_zero_octet_is_refused() {
    // A leading zero reads as octal to some tools, so the address is ambiguous.
    for entry in ["010.0.0.0/8", "10.0.0.01/32", "010.0.0.1"] {
        let error = read(&[("FLAKERADAR_TRUSTED_PROXIES", entry)]).expect_err(entry);
        assert!(matches!(error, SettingsError::OutOfRange { .. }), "{entry}");
    }
}

#[test]
fn oidc_claim_and_client_id_values_refuse_bad_input() {
    let base = [
        ("FLAKERADAR_PUBLIC_URL", "https://flake.example.com"),
        ("FLAKERADAR_OIDC_ISSUER", "https://id.example.com"),
        ("FLAKERADAR_OIDC_CLIENT_ID", "client"),
        ("FLAKERADAR_OIDC_CLIENT_SECRET", "secret"),
    ];
    for (key, value) in [
        ("FLAKERADAR_OIDC_CLIENT_ID", "cli\nent".to_owned()),
        ("FLAKERADAR_OIDC_USERNAME_CLAIM", "bad\u{7}name".to_owned()),
        ("FLAKERADAR_OIDC_GROUPS_CLAIM", "bad\u{7}name".to_owned()),
        ("FLAKERADAR_OIDC_GROUPS_CLAIM", "a".repeat(129)),
    ] {
        let mut pairs = base.to_vec();
        if let Some((_, existing)) = pairs.iter_mut().find(|(name, _)| *name == key) {
            *existing = &value;
        } else {
            pairs.push((key, value.as_str()));
        }
        let error = read(&pairs).expect_err(key);
        assert!(error.to_string().contains(key), "{key}: {error}");
    }
    let path_public = [
        ("FLAKERADAR_PUBLIC_URL", "https://flake.example.com/radar"),
        ("FLAKERADAR_OIDC_ISSUER", "https://id.example.com"),
        ("FLAKERADAR_OIDC_CLIENT_ID", "client"),
        ("FLAKERADAR_OIDC_CLIENT_SECRET", "secret"),
    ];
    let error = read(&path_public).expect_err("a public URL with a path is no OIDC issuer");
    assert!(
        error.to_string().contains("FLAKERADAR_PUBLIC_URL"),
        "{error}"
    );
}
