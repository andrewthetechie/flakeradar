//! Provider-client behavior against a local mock OIDC provider.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the provider client answers the wrong way"
)]

use chrono::{DateTime, FixedOffset};
use flakeradar::oidc::{CallbackInput, ExpectedLogin, OidcClient, ProviderError};
use flakeradar_core::federated::{Groups, VerifiedIdentity};
use flakeradar_test_support::{
    MOCK_CLIENT_ID, MOCK_CLIENT_SECRET, MockProvider, MockTokenAlgorithm, settings,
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
