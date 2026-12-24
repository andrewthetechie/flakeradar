//! Provider-client behavior against a local mock OIDC provider.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the provider client answers the wrong way"
)]

use chrono::{DateTime, FixedOffset};
use flakeradar::oidc::{CallbackInput, ExpectedLogin, OidcClient, ProviderError};
use flakeradar::settings::{OidcSettings, PublicUrl, Secret};
use flakeradar_core::federated::{Groups, VerifiedIdentity};
use flakeradar_db::clock::SharedClock;
use flakeradar_test_support::{
    CapturedLog, MOCK_CLIENT_ID, MOCK_CLIENT_SECRET, MockProvider, MockTokenAlgorithm,
    SteppedClock, settings,
};

fn instant() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("a fixed instant")
}

fn client_for(provider: &MockProvider) -> OidcClient {
    client_with(provider, &[])
}

fn client_with(provider: &MockProvider, extra: &[(&str, &str)]) -> OidcClient {
    let mut pairs = vec![
        ("FLAKERADAR_PUBLIC_URL", "http://localhost:8000"),
        ("FLAKERADAR_OIDC_ISSUER", provider.issuer()),
        ("FLAKERADAR_OIDC_CLIENT_ID", MOCK_CLIENT_ID),
        ("FLAKERADAR_OIDC_CLIENT_SECRET", MOCK_CLIENT_SECRET),
    ];
    pairs.extend_from_slice(extra);
    let settings = settings(&pairs);
    OidcClient::new(
        settings.oidc.clone().expect("the provider is configured"),
        &settings.public_url,
    )
    .expect("the provider client builds")
}

fn client_with_clock(provider: &MockProvider, clock: SharedClock) -> OidcClient {
    let pairs = vec![
        ("FLAKERADAR_PUBLIC_URL", "http://localhost:8000"),
        ("FLAKERADAR_OIDC_ISSUER", provider.issuer()),
        ("FLAKERADAR_OIDC_CLIENT_ID", MOCK_CLIENT_ID),
        ("FLAKERADAR_OIDC_CLIENT_SECRET", MOCK_CLIENT_SECRET),
    ];
    let settings = settings(&pairs);
    OidcClient::with_clock(
        settings.oidc.expect("the provider is configured"),
        &settings.public_url,
        clock,
    )
    .expect("the provider client builds")
}

async fn login_at(
    client: &OidcClient,
    provider: &MockProvider,
    now: DateTime<FixedOffset>,
    issuer: Option<&str>,
) -> Result<VerifiedIdentity, ProviderError> {
    let start = client.start().await.expect("login start succeeds");
    let code = provider.authorize(&start.authorize_url);
    client
        .finish(
            CallbackInput {
                code: &code,
                issuer,
            },
            ExpectedLogin {
                nonce: &start.nonce,
                pkce_verifier: &start.pkce_verifier,
            },
            now,
        )
        .await
}

fn direct_settings(issuer: &str) -> OidcSettings {
    OidcSettings {
        issuer: issuer.to_owned(),
        client_id: MOCK_CLIENT_ID.to_owned(),
        client_secret: Secret::new(MOCK_CLIENT_SECRET),
        button_label: "Sign in".to_owned(),
        scopes: Vec::new(),
        username_claim: "preferred_username".to_owned(),
        groups_claim: "groups".to_owned(),
        login_max_age_hours: 24,
    }
}

#[tokio::test]
async fn a_client_needs_a_secure_issuer_and_an_origin_that_can_be_one() {
    let public_url = PublicUrl::parse("http://localhost:8000");
    for issuer in [
        "http://id.example.com",
        "not a url",
        "https://user:pass@id.example.com",
        "file:///etc/passwd",
    ] {
        assert!(
            matches!(
                OidcClient::new(direct_settings(issuer), &public_url),
                Err(ProviderError::Config)
            ),
            "{issuer}"
        );
    }
    let path_url = PublicUrl::parse("https://flake.example.com/path");
    assert!(matches!(
        OidcClient::new(direct_settings("https://id.example.com"), &path_url),
        Err(ProviderError::Config)
    ));
}

#[tokio::test]
async fn a_valid_login_returns_the_verified_identity() {
    let provider = MockProvider::start().await;
    let client = client_for(&provider);
    let identity = login_at(&client, &provider, instant(), None)
        .await
        .expect("the login succeeds");
    assert_eq!(identity.issuer, provider.issuer());
    assert_eq!(identity.subject, "subject-1");
    assert_eq!(identity.username.as_deref(), Some("alice"));
    assert_eq!(identity.groups, Groups::Known(vec!["team-a".to_owned()]));
    assert_eq!(provider.token_requests(), 1);
    assert_eq!(provider.userinfo_requests(), 0);
}

#[tokio::test]
async fn a_wrong_issuer_claim_is_refused() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.issuer_claim = Some("https://wrong.example".to_owned());
    });
    let client = client_for(&provider);
    let error = login_at(&client, &provider, instant(), None)
        .await
        .expect_err("a wrong issuer is refused");
    assert!(matches!(error, ProviderError::IdToken), "{error:?}");
}

#[tokio::test]
async fn a_wrong_metadata_issuer_is_refused() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.metadata_issuer = Some("https://wrong.example".to_owned());
    });
    let client = client_for(&provider);
    let error = client
        .start()
        .await
        .expect_err("a wrong metadata issuer is refused");
    assert!(matches!(error, ProviderError::Metadata), "{error:?}");
}

#[tokio::test]
async fn a_wrong_audience_is_refused() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.audience = Some("another-client".to_owned());
    });
    let client = client_for(&provider);
    let error = login_at(&client, &provider, instant(), None)
        .await
        .expect_err("a wrong audience is refused");
    assert!(matches!(error, ProviderError::IdToken), "{error:?}");
}

#[tokio::test]
async fn a_wrong_azp_is_refused() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.azp = Some("another-client".to_owned());
    });
    let client = client_for(&provider);
    let error = login_at(&client, &provider, instant(), None)
        .await
        .expect_err("a wrong authorized party is refused");
    assert!(
        matches!(error, ProviderError::AuthorizedPartyMismatch),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_wrong_nonce_is_refused() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.nonce_override = Some("another-nonce".to_owned());
    });
    let client = client_for(&provider);
    let error = login_at(&client, &provider, instant(), None)
        .await
        .expect_err("a wrong nonce is refused");
    assert!(matches!(error, ProviderError::IdToken), "{error:?}");
}

#[tokio::test]
async fn a_corrupt_signature_is_refused() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.corrupt_signature = true;
    });
    let client = client_for(&provider);
    let error = login_at(&client, &provider, instant(), None)
        .await
        .expect_err("a corrupt signature is refused");
    assert!(matches!(error, ProviderError::IdToken), "{error:?}");
}

#[tokio::test]
async fn a_token_signed_with_an_unknown_key_is_refused() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.signing_key = 1;
    });
    let client = client_for(&provider);
    let error = login_at(&client, &provider, instant(), None)
        .await
        .expect_err("an unknown key is refused");
    assert!(matches!(error, ProviderError::UnknownKey), "{error:?}");
}

#[tokio::test]
async fn an_expired_token_is_refused() {
    let provider = MockProvider::start().await;
    let now = instant();
    provider.update(|config| {
        config.exp = Some(now.timestamp() - 3600);
    });
    let client = client_for(&provider);
    let error = login_at(&client, &provider, now, None)
        .await
        .expect_err("an expired token is refused");
    assert!(matches!(error, ProviderError::IdToken), "{error:?}");
}

#[tokio::test]
async fn an_unsigned_token_is_refused() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.alg = MockTokenAlgorithm::None;
    });
    let client = client_for(&provider);
    let error = login_at(&client, &provider, instant(), None)
        .await
        .expect_err("an unsigned token is refused");
    assert!(
        matches!(error, ProviderError::UnsupportedAlgorithm),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_hs256_token_signed_with_the_client_secret_is_refused() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.alg = MockTokenAlgorithm::Hs256ClientSecret;
        config.algs = vec!["RS256".to_owned(), "HS256".to_owned()];
    });
    let client = client_for(&provider);
    let error = login_at(&client, &provider, instant(), None)
        .await
        .expect_err("an HMAC token is refused even when advertised");
    assert!(
        matches!(error, ProviderError::UnsupportedAlgorithm),
        "{error:?}"
    );
}

#[tokio::test]
async fn metadata_that_lists_only_hs256_fails_closed() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.algs = vec!["HS256".to_owned()];
    });
    let client = client_for(&provider);
    let error = client
        .start()
        .await
        .expect_err("metadata without a public-key algorithm is refused");
    assert!(matches!(error, ProviderError::Metadata), "{error:?}");
}

#[tokio::test]
async fn an_hs256_token_signed_with_the_public_key_is_refused() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.alg = MockTokenAlgorithm::Hs256PublicKey;
        config.algs = vec!["RS256".to_owned(), "HS256".to_owned()];
    });
    let client = client_for(&provider);
    let error = login_at(&client, &provider, instant(), None)
        .await
        .expect_err("an HMAC token keyed with the public key is refused");
    assert!(
        matches!(error, ProviderError::UnsupportedAlgorithm),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_missing_or_wrong_callback_iss_is_refused() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.iss_parameter_supported = true;
    });
    let client = client_for(&provider);
    let missing = login_at(&client, &provider, instant(), None)
        .await
        .expect_err("a missing callback issuer is refused");
    assert!(
        matches!(missing, ProviderError::IssuerParameterMissing),
        "{missing:?}"
    );
    let wrong = login_at(&client, &provider, instant(), Some("https://wrong.example"))
        .await
        .expect_err("a wrong callback issuer is refused");
    assert!(
        matches!(wrong, ProviderError::IssuerParameterMismatch),
        "{wrong:?}"
    );
}

#[tokio::test]
async fn a_userinfo_subject_that_differs_is_refused() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.username_in_id_token = false;
        config.userinfo_sub_override = Some("another-subject".to_owned());
    });
    let client = client_for(&provider);
    let error = login_at(&client, &provider, instant(), None)
        .await
        .expect_err("a differing UserInfo subject is refused");
    assert!(matches!(error, ProviderError::UserInfo), "{error:?}");
    assert_eq!(provider.userinfo_requests(), 1);
}

#[tokio::test]
async fn userinfo_supplies_a_missing_username() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.username_in_id_token = false;
        config.userinfo_username = Some("from-userinfo".to_owned());
    });
    let client = client_for(&provider);
    let identity = login_at(&client, &provider, instant(), None)
        .await
        .expect("the login succeeds");
    assert_eq!(identity.username.as_deref(), Some("from-userinfo"));
    assert_eq!(identity.groups, Groups::Known(vec!["team-a".to_owned()]));
    assert_eq!(provider.userinfo_requests(), 1);
}

#[tokio::test]
async fn a_cut_off_groups_claim_is_unknown() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.groups_claim_names = true;
        config.userinfo = false;
    });
    let client = client_for(&provider);
    let identity = login_at(&client, &provider, instant(), None)
        .await
        .expect("the login succeeds with unknown groups");
    assert_eq!(identity.groups, Groups::Unknown);
}

#[tokio::test]
async fn a_key_change_refreshes_the_keys_and_is_rate_limited() {
    let provider = MockProvider::start().await;
    let client = client_for(&provider);
    let now = instant();
    let start = client.start().await.expect("the login starts");
    let code = provider.authorize(&start.authorize_url);
    assert_eq!(provider.jwks_requests(), 1);

    provider.update(|config| {
        config.jwks_keys = vec![1];
        config.signing_key = 1;
    });
    let identity = client
        .finish(
            CallbackInput {
                code: &code,
                issuer: None,
            },
            ExpectedLogin {
                nonce: &start.nonce,
                pkce_verifier: &start.pkce_verifier,
            },
            now,
        )
        .await
        .expect("the rotated key is fetched and accepted");
    assert_eq!(identity.subject, "subject-1");
    assert_eq!(provider.jwks_requests(), 2);

    let later = now + chrono::Duration::seconds(10);
    provider.update(|config| {
        config.jwks_keys = vec![0];
        config.signing_key = 0;
    });
    let start = client.start().await.expect("the second login starts");
    let code = provider.authorize(&start.authorize_url);
    let error = client
        .finish(
            CallbackInput {
                code: &code,
                issuer: None,
            },
            ExpectedLogin {
                nonce: &start.nonce,
                pkce_verifier: &start.pkce_verifier,
            },
            later,
        )
        .await
        .expect_err("a second unknown key within a minute is refused");
    assert!(matches!(error, ProviderError::UnknownKey), "{error:?}");
    assert_eq!(provider.jwks_requests(), 2);

    let after = now + chrono::Duration::seconds(61);
    let start = client.start().await.expect("the third login starts");
    let code = provider.authorize(&start.authorize_url);
    client
        .finish(
            CallbackInput {
                code: &code,
                issuer: None,
            },
            ExpectedLogin {
                nonce: &start.nonce,
                pkce_verifier: &start.pkce_verifier,
            },
            after,
        )
        .await
        .expect("a refresh after the limit succeeds");
    assert_eq!(provider.jwks_requests(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_slow_token_answer_times_out() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.token_delay_ms = Some(30_000);
    });
    let client = client_for(&provider);
    let error = login_at(&client, &provider, instant(), None)
        .await
        .expect_err("a slow token answer is cut off");
    assert!(matches!(error, ProviderError::Timeout), "{error:?}");
}

#[tokio::test]
async fn an_oversized_token_answer_is_refused() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.token_padding_bytes = 2 * 1024 * 1024;
    });
    let client = client_for(&provider);
    let error = login_at(&client, &provider, instant(), None)
        .await
        .expect_err("an oversized token answer is refused");
    assert!(
        matches!(error, ProviderError::ResponseTooLarge),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_discovery_redirect_is_not_followed() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.redirect_discovery = true;
    });
    let client = client_for(&provider);
    let error = client
        .start()
        .await
        .expect_err("a discovery redirect is refused");
    assert!(matches!(error, ProviderError::Status), "{error:?}");
    assert_eq!(provider.other_requests(), 0);
}

#[tokio::test]
async fn a_token_redirect_is_not_followed() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.redirect_token = true;
    });
    let client = client_for(&provider);
    let error = login_at(&client, &provider, instant(), None)
        .await
        .expect_err("a token redirect is refused");
    assert!(matches!(error, ProviderError::TokenExchange), "{error:?}");
    assert_eq!(provider.other_requests(), 0);
}

#[tokio::test]
async fn a_userinfo_redirect_is_not_followed() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.username_in_id_token = false;
        config.redirect_userinfo = true;
    });
    let client = client_for(&provider);
    let error = login_at(&client, &provider, instant(), None)
        .await
        .expect_err("a UserInfo redirect is refused");
    assert!(matches!(error, ProviderError::UserInfo), "{error:?}");
    assert_eq!(provider.other_requests(), 0);
}

#[tokio::test]
async fn a_token_endpoint_error_status_is_refused() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.token_status = Some(500);
    });
    let client = client_for(&provider);
    let error = login_at(&client, &provider, instant(), None)
        .await
        .expect_err("a 500 token answer is refused");
    assert!(matches!(error, ProviderError::TokenExchange), "{error:?}");
}

#[tokio::test]
async fn a_token_answer_without_an_id_token_is_refused() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.include_id_token = false;
    });
    let client = client_for(&provider);
    let error = login_at(&client, &provider, instant(), None)
        .await
        .expect_err("a token answer without an ID token is refused");
    assert!(matches!(error, ProviderError::MissingIdToken), "{error:?}");
}

#[tokio::test]
async fn userinfo_supplies_groups_missing_from_the_id_token() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.groups_in_id_token = false;
        config.userinfo_groups = Some(vec!["team-b".to_owned()]);
    });
    let client = client_for(&provider);
    let identity = login_at(&client, &provider, instant(), None)
        .await
        .expect("the login succeeds");
    assert_eq!(identity.groups, Groups::Known(vec!["team-b".to_owned()]));
    assert_eq!(provider.userinfo_requests(), 1);
}

#[tokio::test]
async fn a_matching_azp_claim_is_accepted() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.azp = Some(MOCK_CLIENT_ID.to_owned());
    });
    let client = client_for(&provider);
    login_at(&client, &provider, instant(), None)
        .await
        .expect("a matching azp succeeds");
}

#[tokio::test]
async fn provider_metadata_and_keys_refresh_after_an_hour_and_fall_back_for_a_day() {
    let provider = MockProvider::start().await;
    let clock = SteppedClock::new(instant());
    let client = client_with_clock(&provider, std::sync::Arc::new(clock.clone()));
    client.start().await.expect("the first login starts");
    assert_eq!(provider.discovery_requests(), 1);
    assert_eq!(provider.jwks_requests(), 1);

    clock.advance(chrono::Duration::minutes(59));
    client.start().await.expect("a fresh cache is reused");
    assert_eq!(provider.discovery_requests(), 1);
    assert_eq!(provider.jwks_requests(), 1);

    clock.advance(chrono::Duration::minutes(2));
    client
        .start()
        .await
        .expect("the metadata refresh starts the login");
    assert_eq!(provider.discovery_requests(), 2);
    assert_eq!(provider.jwks_requests(), 2);

    provider.update(|config| {
        config.metadata_bad_json = true;
    });
    clock.advance(chrono::Duration::minutes(61));
    let (started, logged) = CapturedLog::during_call(client.start()).await;
    started.expect("the stale cache serves the login");
    assert_eq!(provider.discovery_requests(), 3);
    assert_eq!(provider.jwks_requests(), 2);
    assert!(
        logged.contains("could not refresh the identity provider metadata and keys"),
        "{logged}"
    );

    clock.advance(chrono::Duration::seconds(30));
    let (started, logged) = CapturedLog::during_call(client.start()).await;
    started.expect("the backoff answers from the cache");
    assert_eq!(provider.discovery_requests(), 3);
    assert_eq!(provider.jwks_requests(), 2);
    assert!(
        logged.is_empty(),
        "no warning repeats during backoff: {logged}"
    );

    clock.advance(chrono::Duration::seconds(31));
    let started = client.start().await.expect("the retry falls back again");
    let _ = started;
    assert_eq!(provider.discovery_requests(), 4);
    assert_eq!(provider.jwks_requests(), 2);

    clock.advance(chrono::Duration::hours(24));
    let error = client
        .start()
        .await
        .expect_err("the cache stops answering after a day");
    assert!(matches!(error, ProviderError::Metadata), "{error:?}");
    assert_eq!(provider.discovery_requests(), 5);
    assert_eq!(provider.jwks_requests(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_cold_failed_fetch_waits_five_seconds_from_its_finish_for_retries() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.metadata_bad_json = true;
        config.metadata_delay_ms = Some(20_000);
    });
    let clock = SteppedClock::new(instant());
    let client = std::sync::Arc::new(client_with_clock(
        &provider,
        std::sync::Arc::new(clock.clone()),
    ));
    let first = {
        let client = std::sync::Arc::clone(&client);
        tokio::spawn(async move { client.start().await })
    };
    for _ in 0..1_000 {
        if provider.discovery_requests() == 1 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(provider.discovery_requests(), 1);
    clock.advance(chrono::Duration::seconds(20));
    let second = {
        let client = std::sync::Arc::clone(&client);
        tokio::spawn(async move { client.start().await })
    };
    first
        .await
        .expect("the first task finishes")
        .expect_err("the first fetch fails");
    second
        .await
        .expect("the waiting task finishes")
        .expect_err("the waiting fetch fails from the backoff");
    assert_eq!(provider.discovery_requests(), 1);

    clock.advance(chrono::Duration::seconds(4));
    client
        .start()
        .await
        .expect_err("four seconds after the failure still waits");
    assert_eq!(provider.discovery_requests(), 1);

    clock.advance(chrono::Duration::seconds(2));
    client
        .start()
        .await
        .expect_err("a retry starts after five seconds");
    assert_eq!(provider.discovery_requests(), 2);
}

#[tokio::test(start_paused = true)]
async fn five_cold_starts_share_one_provider_fetch_and_finish_in_one_delay() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.metadata_delay_ms = Some(1_000);
    });
    let client = std::sync::Arc::new(client_for(&provider));
    let begin = tokio::time::Instant::now();
    let tasks: Vec<_> = std::iter::repeat_with(|| {
        let client = std::sync::Arc::clone(&client);
        tokio::spawn(async move { client.start().await })
    })
    .take(5)
    .collect();
    for task in tasks {
        task.await
            .expect("the start task finishes")
            .expect("every start succeeds");
    }
    assert_eq!(provider.discovery_requests(), 1);
    assert_eq!(provider.jwks_requests(), 1);
    assert!(
        begin.elapsed() < std::time::Duration::from_secs(2),
        "five starts take about one provider delay: {:?}",
        begin.elapsed()
    );
}

#[tokio::test(start_paused = true)]
async fn a_stale_cache_answers_while_another_login_refreshes_it() {
    let provider = MockProvider::start().await;
    let clock = SteppedClock::new(instant());
    let client = std::sync::Arc::new(client_with_clock(
        &provider,
        std::sync::Arc::new(clock.clone()),
    ));
    client.start().await.expect("the first login starts");
    clock.advance(chrono::Duration::minutes(61));
    provider.update(|config| {
        config.metadata_delay_ms = Some(1_000);
    });
    let first = {
        let client = std::sync::Arc::clone(&client);
        tokio::spawn(async move { client.start().await })
    };
    for _ in 0..1_000 {
        if provider.discovery_requests() == 2 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(provider.discovery_requests(), 2);
    let began = tokio::time::Instant::now();
    client
        .start()
        .await
        .expect("the stale cache answers during the refresh");
    assert!(
        began.elapsed() < std::time::Duration::from_millis(100),
        "the cached copy answers at once: {:?}",
        began.elapsed()
    );
    assert_eq!(provider.discovery_requests(), 2);
    first
        .await
        .expect("the refresh task finishes")
        .expect("the refresh starts the login");
}

#[tokio::test]
async fn provider_metadata_and_key_and_userinfo_failures_are_refused() {
    let provider = MockProvider::start().await;

    provider.update(|config| {
        config.metadata_bad_json = true;
    });
    assert!(matches!(
        client_for(&provider).start().await,
        Err(ProviderError::Metadata)
    ));
    provider.update(|config| {
        config.metadata_bad_json = false;
        config.metadata_padding_bytes = 2 * 1024 * 1024;
    });
    assert!(matches!(
        client_for(&provider).start().await,
        Err(ProviderError::ResponseTooLarge)
    ));
    provider.update(|config| {
        config.metadata_padding_bytes = 0;
        config.authorization_endpoint = Some("http://evil.example/authorize".to_owned());
    });
    assert!(matches!(
        client_for(&provider).start().await,
        Err(ProviderError::Metadata)
    ));
    provider.update(|config| {
        config.authorization_endpoint = None;
        config.token_endpoint = Some("http://evil.example/token".to_owned());
    });
    assert!(matches!(
        client_for(&provider).start().await,
        Err(ProviderError::Metadata)
    ));
    provider.update(|config| {
        config.token_endpoint = None;
        config.jwks_uri = Some("http://evil.example/jwks".to_owned());
    });
    assert!(matches!(
        client_for(&provider).start().await,
        Err(ProviderError::Metadata)
    ));
    provider.update(|config| {
        config.jwks_uri = None;
        config.userinfo_endpoint = Some("http://evil.example/userinfo".to_owned());
    });
    assert!(matches!(
        client_for(&provider).start().await,
        Err(ProviderError::Metadata)
    ));
    provider.update(|config| {
        config.userinfo_endpoint = None;
        config.jwks_status = Some(500);
    });
    assert!(matches!(
        client_for(&provider).start().await,
        Err(ProviderError::Status)
    ));
    provider.update(|config| {
        config.jwks_status = None;
        config.jwks_bad_json = true;
    });
    assert!(matches!(
        client_for(&provider).start().await,
        Err(ProviderError::Jwks)
    ));
    provider.update(|config| {
        config.jwks_bad_json = false;
        config.username_in_id_token = false;
        config.userinfo_status = Some(500);
    });
    assert!(matches!(
        login_at(&client_for(&provider), &provider, instant(), None).await,
        Err(ProviderError::UserInfo)
    ));
    provider.update(|config| {
        config.userinfo_status = None;
        config.userinfo_bad_json = true;
    });
    assert!(matches!(
        login_at(&client_for(&provider), &provider, instant(), None).await,
        Err(ProviderError::UserInfo)
    ));
}

#[tokio::test]
async fn a_token_endpoint_that_only_accepts_post_and_one_that_is_down_are_handled() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.token_auth_methods = Some(vec!["client_secret_post".to_owned()]);
    });
    login_at(&client_for(&provider), &provider, instant(), None)
        .await
        .expect("post-only client authentication succeeds");

    provider.update(|config| {
        config.token_auth_methods = Some(vec!["client_secret_basic".to_owned()]);
    });
    login_at(&client_for(&provider), &provider, instant(), None)
        .await
        .expect("basic-only client authentication succeeds");

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let port = listener.local_addr().expect("the address").port();
    drop(listener);
    provider.update(|config| {
        config.token_auth_methods = Some(vec![
            "client_secret_basic".to_owned(),
            "client_secret_post".to_owned(),
        ]);
        config.token_endpoint = Some(format!("http://127.0.0.1:{port}/token"));
    });
    let error = login_at(&client_for(&provider), &provider, instant(), None)
        .await
        .expect_err("an unreachable token endpoint is refused");
    assert!(matches!(error, ProviderError::TokenExchange), "{error:?}");
}

#[tokio::test]
async fn the_mock_provider_debug_and_base_are_usable() {
    let provider = MockProvider::start().await;
    let printed = format!("{provider:?}");
    assert!(printed.contains(provider.base()), "{printed}");
    assert_eq!(provider.base(), provider.issuer());
    let client = client_for(&provider);
    let _ = client.start().await.expect("the login starts");
    assert_eq!(provider.discovery_requests(), 1);
}

#[tokio::test]
async fn raw_token_requests_refuse_malformed_forms_and_wrong_verifiers() {
    let provider = MockProvider::start().await;
    let http = reqwest::Client::new();
    let token_url = format!("{}/token", provider.base());
    for (form, error) in [
        ("grant_type=client_credentials", "unsupported_grant_type"),
        ("grant_type=authorization_code", "invalid_request"),
        (
            "grant_type=authorization_code&code=missing&code_verifier=v",
            "invalid_grant",
        ),
    ] {
        let reply = http
            .post(&token_url)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(form.to_owned())
            .send()
            .await
            .expect("the token endpoint answers");
        assert_eq!(reply.status(), reqwest::StatusCode::BAD_REQUEST, "{form}");
        let body: serde_json::Value = reply.json().await.expect("a JSON error");
        assert_eq!(body["error"], serde_json::json!(error), "{form}");
    }
    let authorize_url = url::Url::parse(&format!(
        "{}/authorize?nonce=n&code_challenge=expected",
        provider.base()
    ))
    .expect("an authorize URL");
    let code = provider.authorize(&authorize_url);
    let reply = http
        .post(&token_url)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(format!(
            "grant_type=authorization_code&code={code}&code_verifier=wrong"
        ))
        .send()
        .await
        .expect("the token endpoint answers");
    assert_eq!(reply.status(), reqwest::StatusCode::BAD_REQUEST);
    let body: serde_json::Value = reply.json().await.expect("a JSON error");
    assert_eq!(body["error"], serde_json::json!("invalid_grant"));

    let missing = http
        .get(format!("{}/missing", provider.base()))
        .send()
        .await
        .expect("the provider answers");
    assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);
    assert_eq!(provider.other_requests(), 1);
}

#[tokio::test]
async fn the_mock_provider_notes_a_traceparent_header_when_one_arrives() {
    let provider = MockProvider::start().await;
    assert!(!provider.saw_traceparent());
    let reply = reqwest::Client::new()
        .get(format!("{}/missing", provider.base()))
        .header(
            "traceparent",
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
        )
        .send()
        .await
        .expect("the mock provider answers");
    assert_eq!(reply.status(), reqwest::StatusCode::NOT_FOUND);
    assert!(provider.saw_traceparent());
    assert_eq!(provider.other_requests(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_slow_metadata_answer_times_out() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.metadata_delay_ms = Some(30_000);
    });
    let error = client_for(&provider)
        .start()
        .await
        .expect_err("a slow discovery answer times out");
    assert!(matches!(error, ProviderError::Timeout), "{error:?}");
}

#[tokio::test]
async fn the_client_debug_output_names_the_issuer_and_hides_the_secret() {
    let provider = MockProvider::start().await;
    let printed = format!("{:?}", client_for(&provider));
    assert!(printed.contains(provider.issuer()), "{printed}");
    assert!(!printed.contains(MOCK_CLIENT_SECRET), "{printed}");
}

#[tokio::test]
async fn userinfo_without_username_or_groups_leaves_them_missing() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.username = None;
        config.username_in_id_token = true;
    });
    let identity = login_at(&client_for(&provider), &provider, instant(), None)
        .await
        .expect("a login without a username succeeds");
    assert_eq!(identity.username, None);
    assert_eq!(identity.groups, Groups::Known(vec!["team-a".to_owned()]));

    provider.update(|config| {
        config.username_in_id_token = false;
        config.groups = None;
        config.groups_in_id_token = true;
        config.userinfo_groups = None;
    });
    let identity = login_at(&client_for(&provider), &provider, instant(), None)
        .await
        .expect("a login without groups in either source succeeds");
    assert_eq!(identity.username, None);
    assert_eq!(identity.groups, Groups::Unknown);
}

#[tokio::test]
async fn a_corrupt_unsigned_token_and_missing_auth_methods_are_handled() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.alg = MockTokenAlgorithm::None;
        config.corrupt_signature = true;
    });
    let error = login_at(&client_for(&provider), &provider, instant(), None)
        .await
        .expect_err("an unsigned token is refused");
    assert!(
        matches!(error, ProviderError::UnsupportedAlgorithm),
        "{error:?}"
    );

    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.token_auth_methods = None;
    });
    login_at(&client_for(&provider), &provider, instant(), None)
        .await
        .expect("metadata without auth methods uses the default client authentication");
}

#[tokio::test]
async fn metadata_with_no_signing_algorithms_fails_closed() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.algs = Vec::new();
    });
    let result = login_at(&client_for(&provider), &provider, instant(), None).await;
    assert!(
        matches!(
            result,
            Err(ProviderError::Metadata
                | ProviderError::UnsupportedAlgorithm
                | ProviderError::IdToken)
        ),
        "{result:?}"
    );
}
