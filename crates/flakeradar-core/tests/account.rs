//! The account DTOs keep link secrets out of debug output.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the fixture instant does not parse"
)]

use chrono::{DateTime, Utc};
use flakeradar_core::account::{LinkPreviewBody, OidcStartBody, UserLinkOut};

#[test]
fn debug_output_redacts_link_secrets_and_tokens() {
    let preview = LinkPreviewBody {
        token: "secret-link-token".to_owned(),
    };
    let printed = format!("{preview:?}");
    assert!(!printed.contains("secret-link-token"), "{printed}");
    assert!(printed.contains("<redacted>"), "{printed}");

    let start = OidcStartBody {
        next: Some("/account".to_owned()),
        link: Some("secret-link-token".to_owned()),
    };
    let printed = format!("{start:?}");
    assert!(!printed.contains("secret-link-token"), "{printed}");
    assert!(printed.contains("/account"), "{printed}");
    assert!(printed.contains("<redacted>"), "{printed}");
    let without_link = OidcStartBody {
        next: None,
        link: None,
    };
    assert!(!format!("{without_link:?}").contains("secret-link-token"));

    let link = UserLinkOut {
        url: "https://flake.example.com/login?link=secret-link-token".to_owned(),
        expires_at: DateTime::parse_from_rfc3339("2026-07-29T12:00:00Z")
            .expect("the fixture instant parses")
            .with_timezone(&Utc),
    };
    let printed = format!("{link:?}");
    assert!(!printed.contains("secret-link-token"), "{printed}");
    assert!(printed.contains("<redacted>"), "{printed}");
    assert!(printed.contains("2026-07-29"), "{printed}");
}
