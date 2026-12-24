//! The OIDC provider client: discovery, JWKS caching, authorization requests,
//! token exchange, ID token verification and `UserInfo` fallback.
//!
//! All protocol details stay inside this module. It uses the `openidconnect`
//! crate for metadata, token and ID token types and the workspace `reqwest`
//! through a bounded asynchronous HTTP client with no redirects.

// Rust guideline compliant 2026-07-21

use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration as StdDuration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, FixedOffset, Utc};
use flakeradar_core::federated::{Groups, VerifiedIdentity};
use flakeradar_db::auth::random_secret;
use flakeradar_db::clock::{SharedClock, SystemClock};
use openidconnect::core::{
    CoreClient, CoreClientAuthMethod, CoreIdToken, CoreIdTokenVerifier, CoreJsonWebKeySet,
    CoreJwsSigningAlgorithm, CoreProviderMetadata,
};
use openidconnect::{
    AsyncHttpClient, AuthType, AuthorizationCode, ClientId, ClientSecret, HttpRequest,
    HttpRequest as OidcHttpRequest, HttpResponse as OidcHttpResponse, IssuerUrl,
    JwsSigningAlgorithm as _, Nonce, OAuth2TokenResponse, PkceCodeVerifier, RedirectUrl,
    RequestTokenError, TokenResponse,
};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tokio::sync::Mutex;
use tracing::Instrument as _;
use url::Url;

use crate::settings::{OidcSettings, PublicUrl};
use crate::telemetry::spans::{self, OidcCall, Peer};

/// How long one provider HTTP request may take.
const PROVIDER_TIMEOUT: StdDuration = StdDuration::from_secs(10);
/// How long opening a provider connection may take.
const CONNECT_TIMEOUT: StdDuration = StdDuration::from_secs(5);
/// The largest discovery document accepted.
const METADATA_MAX_BYTES: usize = 1024 * 1024;
/// The largest JWKS accepted.
const JWKS_MAX_BYTES: usize = 1024 * 1024;
/// The largest token response accepted.
const TOKEN_MAX_BYTES: usize = 1024 * 1024;
/// The largest `UserInfo` response accepted.
const USERINFO_MAX_BYTES: usize = 256 * 1024;
/// The least time between two JWKS fetches.
const JWKS_REFRESH_SECONDS: i64 = 60;
/// How long cached provider metadata and keys stay fresh, in seconds.
const METADATA_MAX_AGE_SECONDS: i64 = 60 * 60;
/// How long cached provider metadata and keys may serve a fallback, in seconds.
const METADATA_STALE_MAX_SECONDS: i64 = 24 * 60 * 60;
/// How long to wait after a failed refresh when the cache serves as fallback.
const REFRESH_RETRY_SECONDS: i64 = 60;
/// How long to wait after a failed refresh when no cached copy can serve.
const COLD_REFRESH_RETRY_SECONDS: i64 = 5;

/// Why a provider login or one of its steps failed.
#[derive(Debug, Clone, thiserror::Error)]
pub enum ProviderError {
    /// The provider settings are incomplete or invalid for use.
    #[error("the identity provider settings are invalid")]
    Config,
    /// The provider could not be reached.
    #[error("the identity provider could not be reached")]
    Unreachable,
    /// The provider did not answer in time.
    #[error("the identity provider did not answer in time")]
    Timeout,
    /// The provider answered with an unexpected HTTP status.
    #[error("the identity provider answered with an unexpected status")]
    Status,
    /// The provider response was larger than the allowed limit.
    #[error("the identity provider response was too large")]
    ResponseTooLarge,
    /// The discovery metadata could not be parsed or failed validation.
    #[error("the identity provider metadata is unusable")]
    Metadata,
    /// The JWKS could not be parsed or failed validation.
    #[error("the identity provider keys are unusable")]
    Jwks,
    /// Token exchange failed.
    #[error("the identity provider refused the token exchange")]
    TokenExchange,
    /// The provider sent no ID token.
    #[error("the identity provider sent no ID token")]
    MissingIdToken,
    /// The callback `iss` is required by the provider's metadata and was absent.
    #[error("the provider callback must name the issuer")]
    IssuerParameterMissing,
    /// The callback `iss` does not match the configured issuer.
    #[error("the provider callback issuer does not match")]
    IssuerParameterMismatch,
    /// The ID token claims failed verification.
    #[error("the ID token is not valid")]
    IdToken,
    /// The ID token's signing algorithm is not accepted.
    #[error("the ID token signed with an unsupported algorithm")]
    UnsupportedAlgorithm,
    /// The ID token names another authorized party.
    #[error("the ID token names another authorized party")]
    AuthorizedPartyMismatch,
    /// The ID token signature could not be matched to a current key.
    #[error("the ID token signing key is unknown")]
    UnknownKey,
    /// `UserInfo` failed or its subject does not match the ID token.
    #[error("the provider UserInfo is not valid")]
    UserInfo,
    /// A generated URL or URL parameter is unusable.
    #[error("the provider URL is unusable")]
    Url,
    /// The random generator could not produce a secret.
    #[error("a login secret could not be made")]
    Random,
}

/// The browser facts of one login start.
#[derive(Clone)]
pub struct AuthorizationStart {
    /// The provider authorization URL the browser is sent to.
    pub authorize_url: Url,
    /// The one-time state value, whose hash is stored by the server.
    pub state: String,
    /// The nonce the ID token must carry.
    pub nonce: String,
    /// The PKCE verifier for the token exchange.
    pub pkce_verifier: String,
}

impl std::fmt::Debug for AuthorizationStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthorizationStart").finish_non_exhaustive()
    }
}

/// The callback values from the provider.
#[derive(Clone, Copy)]
pub struct CallbackInput<'a> {
    /// The authorization code.
    pub code: &'a str,
    /// The `iss` query parameter, when the provider sent one.
    pub issuer: Option<&'a str>,
}

impl std::fmt::Debug for CallbackInput<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallbackInput").finish_non_exhaustive()
    }
}

/// The values the stored login transaction expects back.
#[derive(Clone, Copy)]
pub struct ExpectedLogin<'a> {
    /// The nonce stored at login start.
    pub nonce: &'a str,
    /// The PKCE verifier stored at login start.
    pub pkce_verifier: &'a str,
}

impl std::fmt::Debug for ExpectedLogin<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExpectedLogin").finish_non_exhaustive()
    }
}

/// One HTTP response read with a size bound.
struct BoundedResponse {
    status: reqwest::StatusCode,
    body: Vec<u8>,
}

impl std::fmt::Debug for BoundedResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoundedResponse")
            .field("status", &self.status)
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// An error from the bounded HTTP transport used by `openidconnect`.
#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    /// The HTTP request could not be built.
    #[error("the HTTP request is invalid")]
    Request,
    /// The request failed.
    #[error("the provider request failed")]
    Failed,
    /// The request timed out.
    #[error("the provider request timed out")]
    Timeout,
    /// The response exceeded its limit.
    #[error("the provider response was too large")]
    TooLarge,
    /// The response body could not be built.
    #[error("the HTTP response is invalid")]
    Response,
}

impl HttpError {
    fn from_reqwest(error: &reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::Timeout
        } else {
            Self::Failed
        }
    }
}

/// Bounded outbound HTTP client used by the provider client.
#[derive(Clone)]
struct HttpTransport {
    client: reqwest::Client,
    limit: usize,
}

impl<'c> AsyncHttpClient<'c> for HttpTransport {
    type Error = HttpError;
    type Future = Pin<Box<dyn Future<Output = Result<OidcHttpResponse, HttpError>> + Send + 'c>>;

    fn call(&'c self, request: HttpRequest) -> Self::Future {
        Box::pin(async move { self.call_inner(request).await })
    }
}

impl HttpTransport {
    async fn call_inner(&self, request: OidcHttpRequest) -> Result<OidcHttpResponse, HttpError> {
        let reqwest_request =
            reqwest::Request::try_from(request).map_err(|_error| HttpError::Request)?;
        let method = reqwest_request.method().clone();
        let url = reqwest_request.url().clone();
        let span = spans::outbound(&method, Peer::Oidc(OidcCall::Token), Some(&url), None);
        let guard = spans::OutboundGuard::new(&span);
        async {
            let response = match self.client.execute(reqwest_request).await {
                Ok(response) => response,
                Err(error) => {
                    guard.finish(None);
                    return Err(HttpError::from_reqwest(&error));
                }
            };
            let status = response.status();
            let version = response.version();
            let headers = response.headers().clone();
            if response
                .content_length()
                .is_some_and(|length| length > self.limit as u64)
            {
                guard.fail(Some(status.as_u16()), "too_large");
                return Err(HttpError::TooLarge);
            }
            let mut body = Vec::new();
            let mut response = response;
            while let Some(chunk) = response.chunk().await.map_err(|error| {
                guard.fail(Some(status.as_u16()), "transport");
                HttpError::from_reqwest(&error)
            })? {
                if body.len().saturating_add(chunk.len()) > self.limit {
                    guard.fail(Some(status.as_u16()), "too_large");
                    return Err(HttpError::TooLarge);
                }
                body.extend_from_slice(&chunk);
            }
            let mut builder = openidconnect::http::Response::builder()
                .status(status)
                .version(version);
            for (name, value) in &headers {
                builder = builder.header(name, value);
            }
            let Ok(answer) = builder.body(body) else {
                guard.fail(Some(status.as_u16()), "transport");
                return Err(HttpError::Response);
            };
            guard.finish(Some(status.as_u16()));
            Ok(answer)
        }
        .instrument(span)
        .await
    }
}

/// The cached provider metadata and keys.
#[derive(Clone)]
struct CachedProvider {
    metadata: CoreProviderMetadata,
    jwks: CoreJsonWebKeySet,
    iss_parameter_supported: bool,
    generation: u64,
    fetched_at: DateTime<FixedOffset>,
}

/// One fresh discovery document and its keys, before caching.
struct FetchedProvider {
    metadata: CoreProviderMetadata,
    jwks: CoreJsonWebKeySet,
    iss_parameter_supported: bool,
}

struct Cache {
    provider: Option<CachedProvider>,
    last_jwks_refresh: Option<DateTime<FixedOffset>>,
    last_failure: Option<(DateTime<FixedOffset>, ProviderError)>,
    next_generation: u64,
}

/// The OIDC provider client for one configured provider.
pub struct OidcClient {
    settings: OidcSettings,
    redirect_uri: String,
    allow_http_loopback: bool,
    clock: StdMutex<SharedClock>,
    client: reqwest::Client,
    transport: HttpTransport,
    refresh_lock: Mutex<()>,
    cache: Mutex<Cache>,
}

impl std::fmt::Debug for OidcClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcClient")
            .field("issuer", &self.settings.issuer)
            .finish_non_exhaustive()
    }
}

fn host_is_loopback(url: &Url) -> bool {
    url.host().is_some_and(|host| match host {
        url::Host::Domain(name) => name.eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(address) => address.is_loopback(),
        url::Host::Ipv6(address) => address.is_loopback(),
    })
}

fn is_http_loopback(url: &Url) -> bool {
    url.scheme() == "http" && host_is_loopback(url)
}

fn provider_url_is_secure(text: &str, allow_http_loopback: bool) -> bool {
    let Ok(url) = Url::parse(text) else {
        return false;
    };
    if !url.has_host() || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    match url.scheme() {
        "https" => true,
        "http" => allow_http_loopback && host_is_loopback(&url),
        _ => false,
    }
}

fn metadata_endpoints_are_secure(
    metadata: &CoreProviderMetadata,
    allow_http_loopback: bool,
) -> Result<(), ProviderError> {
    if !provider_url_is_secure(
        metadata.authorization_endpoint().as_str(),
        allow_http_loopback,
    ) {
        return Err(ProviderError::Metadata);
    }
    let token_endpoint = metadata.token_endpoint().ok_or(ProviderError::Metadata)?;
    if !provider_url_is_secure(token_endpoint.as_str(), allow_http_loopback) {
        return Err(ProviderError::Metadata);
    }
    if let Some(userinfo) = metadata.userinfo_endpoint()
        && !provider_url_is_secure(userinfo.as_str(), allow_http_loopback)
    {
        return Err(ProviderError::Metadata);
    }
    if !provider_url_is_secure(metadata.jwks_uri().as_str(), allow_http_loopback) {
        return Err(ProviderError::Metadata);
    }
    Ok(())
}

fn http_error(error: &reqwest::Error) -> ProviderError {
    if error.is_timeout() {
        ProviderError::Timeout
    } else {
        ProviderError::Unreachable
    }
}

impl OidcClient {
    /// Builds a client for one configured provider and public origin.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Config`] when the public origin or a provider
    /// URL cannot be used, and [`ProviderError::Url`] when the HTTP client
    /// cannot be built.
    pub fn new(settings: OidcSettings, public_url: &PublicUrl) -> Result<Self, ProviderError> {
        Self::with_clock(settings, public_url, Arc::new(SystemClock))
    }

    /// Builds a client whose cache ages read `clock`.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Config`] when the public origin or a provider
    /// URL cannot be used, and [`ProviderError::Url`] when the HTTP client
    /// cannot be built.
    pub fn with_clock(
        settings: OidcSettings,
        public_url: &PublicUrl,
        clock: SharedClock,
    ) -> Result<Self, ProviderError> {
        if !provider_url_is_secure(&settings.issuer, true) || public_url.issuer().is_none() {
            return Err(ProviderError::Config);
        }
        let allow_http_loopback =
            Url::parse(&settings.issuer).is_ok_and(|url| is_http_loopback(&url));
        let origin = public_url.origin().ok_or(ProviderError::Config)?;
        let redirect_uri = format!("{origin}/api/auth/oidc/callback");
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(PROVIDER_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(|_error| ProviderError::Url)?;
        let transport = HttpTransport {
            client: client.clone(),
            limit: TOKEN_MAX_BYTES,
        };
        Ok(Self {
            settings,
            redirect_uri,
            allow_http_loopback,
            clock: StdMutex::new(clock),
            client,
            transport,
            refresh_lock: Mutex::new(()),
            cache: Mutex::new(Cache {
                provider: None,
                last_jwks_refresh: None,
                last_failure: None,
                next_generation: 0,
            }),
        })
    }

    /// Replaces the clock that ages the cached provider metadata and keys.
    pub(crate) fn set_clock(&self, clock: SharedClock) {
        *self.clock.lock().unwrap_or_else(PoisonError::into_inner) = clock;
    }

    fn now(&self) -> DateTime<FixedOffset> {
        self.clock
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .now()
    }

    /// Starts a provider login with fresh state, nonce and PKCE verifier.
    ///
    /// # Errors
    ///
    /// Returns a [`ProviderError`] when discovery or a URL fails.
    pub async fn start(&self) -> Result<AuthorizationStart, ProviderError> {
        let provider = self.provider().await?;
        let state = random_secret();
        let nonce = random_secret();
        let pkce_verifier = random_secret();
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(pkce_verifier.as_bytes()));
        let mut url = Url::parse(provider.metadata.authorization_endpoint().as_str())
            .map_err(|_error| ProviderError::Url)?;
        let mut scopes = vec!["openid".to_owned()];
        scopes.extend(self.settings.scopes.iter().cloned());
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &self.settings.client_id)
            .append_pair("redirect_uri", &self.redirect_uri)
            .append_pair("scope", &scopes.join(" "))
            .append_pair("state", &state)
            .append_pair("nonce", &nonce)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        Ok(AuthorizationStart {
            authorize_url: url,
            state,
            nonce,
            pkce_verifier,
        })
    }

    /// Completes a provider login and returns the verified identity.
    ///
    /// # Errors
    ///
    /// Returns a [`ProviderError`] when the callback, token exchange, ID token
    /// or `UserInfo` fails validation.
    pub async fn finish(
        &self,
        callback: CallbackInput<'_>,
        expected: ExpectedLogin<'_>,
        now: DateTime<FixedOffset>,
    ) -> Result<VerifiedIdentity, ProviderError> {
        let provider = self.provider().await?;
        if provider.iss_parameter_supported && callback.issuer.is_none() {
            return Err(ProviderError::IssuerParameterMissing);
        }
        if let Some(issuer) = callback.issuer
            && issuer != self.settings.issuer
        {
            return Err(ProviderError::IssuerParameterMismatch);
        }
        let mut client = CoreClient::from_provider_metadata(
            provider.metadata.clone(),
            ClientId::new(self.settings.client_id.clone()),
            Some(ClientSecret::new(
                self.settings.client_secret.expose().to_owned(),
            )),
        )
        .set_redirect_uri(
            RedirectUrl::new(self.redirect_uri.clone()).map_err(|_error| ProviderError::Url)?,
        );
        if let Some(methods) = provider.metadata.token_endpoint_auth_methods_supported() {
            let basic = methods
                .iter()
                .any(|m| matches!(m, CoreClientAuthMethod::ClientSecretBasic));
            let post = methods
                .iter()
                .any(|m| matches!(m, CoreClientAuthMethod::ClientSecretPost));
            if post && !basic {
                client = client.set_auth_type(AuthType::RequestBody);
            }
        }
        let token_response = client
            .exchange_code(AuthorizationCode::new(callback.code.to_owned()))
            .map_err(|_error| ProviderError::Config)?
            .set_pkce_verifier(PkceCodeVerifier::new(expected.pkce_verifier.to_owned()))
            .request_async(&self.transport)
            .await
            .map_err(|error| match error {
                RequestTokenError::Request(HttpError::Timeout) => ProviderError::Timeout,
                RequestTokenError::Request(HttpError::TooLarge) => ProviderError::ResponseTooLarge,
                _ => ProviderError::TokenExchange,
            })?;
        let id_token = token_response
            .id_token()
            .ok_or(ProviderError::MissingIdToken)?;
        let raw_token = id_token.to_string();
        let raw_claims = decode_jwt_payload(&raw_token)?;
        if decode_jwt_header_alg(&raw_token) == Some("none".to_owned()) {
            return Err(ProviderError::UnsupportedAlgorithm);
        }
        let verified = match self.verify_id_token(id_token, &provider, expected.nonce, now) {
            Ok(verified) => verified,
            Err(ProviderError::UnknownKey) => {
                let refreshed = self.refresh_jwks(&provider, now).await?;
                self.verify_id_token(id_token, &refreshed, expected.nonce, now)?
            }
            Err(error) => return Err(error),
        };
        if let Some(azp) = raw_claims.get("azp").and_then(Value::as_str)
            && azp != self.settings.client_id
        {
            return Err(ProviderError::AuthorizedPartyMismatch);
        }
        let subject = verified.subject().as_str().to_owned();
        let mut username = claim_string(&raw_claims, &self.settings.username_claim);
        let mut groups = claim_groups(&raw_claims, &self.settings.groups_claim);
        if (username.is_none() || matches!(groups, Groups::Unknown))
            && let Some(endpoint) = provider.metadata.userinfo_endpoint()
        {
            let access_token = token_response.access_token().secret();
            let userinfo = self.fetch_userinfo(endpoint.as_str(), access_token).await?;
            if claim_string(&userinfo, "sub").as_deref() != Some(subject.as_str()) {
                return Err(ProviderError::UserInfo);
            }
            if username.is_none() {
                username = claim_string(&userinfo, &self.settings.username_claim);
            }
            if matches!(groups, Groups::Unknown) {
                groups = claim_groups(&userinfo, &self.settings.groups_claim);
            }
        }
        Ok(VerifiedIdentity {
            issuer: self.settings.issuer.clone(),
            subject,
            username,
            groups,
        })
    }

    fn verify_id_token<'a>(
        &self,
        id_token: &'a CoreIdToken,
        provider: &CachedProvider,
        nonce: &str,
        now: DateTime<FixedOffset>,
    ) -> Result<
        &'a openidconnect::IdTokenClaims<
            openidconnect::EmptyAdditionalClaims,
            openidconnect::core::CoreGenderClaim,
        >,
        ProviderError,
    > {
        let issuer = IssuerUrl::new(self.settings.issuer.clone())
            .map_err(|_error| ProviderError::Metadata)?;
        let mut verifier = CoreIdTokenVerifier::new_public_client(
            ClientId::new(self.settings.client_id.clone()),
            issuer,
            provider.jwks.clone(),
        )
        .set_time_fn(move || now.with_timezone(&Utc));
        let allowed: Vec<CoreJwsSigningAlgorithm> = provider
            .metadata
            .id_token_signing_alg_values_supported()
            .iter()
            .filter(|alg| {
                !alg.uses_shared_secret() && !matches!(alg, CoreJwsSigningAlgorithm::None)
            })
            .cloned()
            .collect();
        verifier = verifier.set_allowed_algs(allowed);
        let nonce = Nonce::new(nonce.to_owned());
        id_token.claims(&verifier, &nonce).map_err(|error| {
            use openidconnect::{ClaimsVerificationError, SignatureVerificationError};
            match error {
                ClaimsVerificationError::SignatureVerification(
                    SignatureVerificationError::NoMatchingKey,
                ) => ProviderError::UnknownKey,
                ClaimsVerificationError::SignatureVerification(
                    SignatureVerificationError::NoSignature
                    | SignatureVerificationError::DisallowedAlg(_),
                ) => ProviderError::UnsupportedAlgorithm,
                _ => ProviderError::IdToken,
            }
        })
    }

    async fn provider(&self) -> Result<CachedProvider, ProviderError> {
        let now = self.now();
        let cached = { self.cache.lock().await.provider.clone() };
        let Some(provider) = cached else {
            let refresh = self.refresh_lock.lock().await;
            return self.refresh_provider_locked(refresh).await;
        };
        let age = now - provider.fetched_at;
        if age <= chrono::Duration::seconds(METADATA_MAX_AGE_SECONDS) {
            return Ok(provider);
        }
        if age <= chrono::Duration::seconds(METADATA_STALE_MAX_SECONDS) {
            let Ok(refresh) = self.refresh_lock.try_lock() else {
                return Ok(provider);
            };
            return self.refresh_provider_locked(refresh).await;
        }
        let refresh = self.refresh_lock.lock().await;
        self.refresh_provider_locked(refresh).await
    }

    async fn refresh_provider_locked(
        &self,
        _refresh: tokio::sync::MutexGuard<'_, ()>,
    ) -> Result<CachedProvider, ProviderError> {
        let now = self.now();
        let (cached, last_failure) = {
            let cache = self.cache.lock().await;
            (cache.provider.clone(), cache.last_failure.clone())
        };
        if let Some(provider) = &cached
            && now - provider.fetched_at <= chrono::Duration::seconds(METADATA_MAX_AGE_SECONDS)
        {
            return Ok(provider.clone());
        }
        let fallback = cached.filter(|provider| {
            now - provider.fetched_at <= chrono::Duration::seconds(METADATA_STALE_MAX_SECONDS)
        });
        let retry_seconds = if fallback.is_some() {
            REFRESH_RETRY_SECONDS
        } else {
            COLD_REFRESH_RETRY_SECONDS
        };
        if let Some((failed_at, error)) = &last_failure
            && now - *failed_at < chrono::Duration::seconds(retry_seconds)
        {
            if let Some(provider) = fallback {
                return Ok(provider);
            }
            return Err(error.clone());
        }
        match self.fetch_provider().await {
            Ok(fetched) => {
                let fetched_at = self.now();
                let mut cache = self.cache.lock().await;
                cache.next_generation += 1;
                let metadata = fetched.metadata.set_jwks(fetched.jwks.clone());
                let provider = CachedProvider {
                    metadata,
                    jwks: fetched.jwks,
                    iss_parameter_supported: fetched.iss_parameter_supported,
                    generation: cache.next_generation,
                    fetched_at,
                };
                cache.provider = Some(provider.clone());
                cache.last_failure = None;
                Ok(provider)
            }
            Err(error) => {
                let failed_at = self.now();
                let mut cache = self.cache.lock().await;
                cache.last_failure = Some((failed_at, error.clone()));
                let fallback = cache.provider.clone().filter(|provider| {
                    failed_at - provider.fetched_at
                        <= chrono::Duration::seconds(METADATA_STALE_MAX_SECONDS)
                });
                drop(cache);
                if let Some(provider) = fallback {
                    tracing::warn!(name: "oidc.provider.refresh_failed", error = %error, "could not refresh the identity provider metadata and keys; using the cached copy");
                    return Ok(provider);
                }
                Err(error)
            }
        }
    }

    async fn fetch_provider(&self) -> Result<FetchedProvider, ProviderError> {
        let discovery_url = format!(
            "{}/.well-known/openid-configuration",
            self.settings.issuer.trim_end_matches('/')
        );
        let response = self
            .get(
                OidcCall::Discovery,
                &discovery_url,
                None,
                METADATA_MAX_BYTES,
            )
            .await?;
        if response.status != reqwest::StatusCode::OK {
            return Err(ProviderError::Status);
        }
        let value: Value =
            serde_json::from_slice(&response.body).map_err(|_error| ProviderError::Metadata)?;
        let metadata: CoreProviderMetadata =
            serde_json::from_slice(&response.body).map_err(|_error| ProviderError::Metadata)?;
        let advertised = metadata.id_token_signing_alg_values_supported();
        if !advertised.is_empty()
            && !advertised.iter().any(|alg| {
                !alg.uses_shared_secret() && !matches!(alg, CoreJwsSigningAlgorithm::None)
            })
        {
            return Err(ProviderError::Metadata);
        }
        if metadata.issuer().as_str() != self.settings.issuer {
            return Err(ProviderError::Metadata);
        }
        metadata_endpoints_are_secure(&metadata, self.allow_http_loopback)?;
        let jwks = self.fetch_jwks(metadata.jwks_uri().as_str()).await?;
        let iss_parameter_supported = value
            .get("authorization_response_iss_parameter_supported")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Ok(FetchedProvider {
            metadata,
            jwks,
            iss_parameter_supported,
        })
    }

    async fn refresh_jwks(
        &self,
        current: &CachedProvider,
        now: DateTime<FixedOffset>,
    ) -> Result<CachedProvider, ProviderError> {
        let _refresh = self.refresh_lock.lock().await;
        let mut cache = self.cache.lock().await;
        if let Some(cached) = &cache.provider
            && cached.generation > current.generation
        {
            return Ok(cached.clone());
        }
        if cache
            .last_jwks_refresh
            .is_some_and(|at| now - at < chrono::Duration::seconds(JWKS_REFRESH_SECONDS))
        {
            return Err(ProviderError::UnknownKey);
        }
        cache.last_jwks_refresh = Some(now);
        drop(cache);
        let jwks_url = current.metadata.jwks_uri().as_str().to_owned();
        let jwks = self.fetch_jwks(&jwks_url).await?;
        let mut cache = self.cache.lock().await;
        if let Some(cached) = &cache.provider
            && cached.generation > current.generation
        {
            return Ok(cached.clone());
        }
        cache.next_generation += 1;
        let metadata = current.metadata.clone().set_jwks(jwks.clone());
        let refreshed = CachedProvider {
            metadata,
            jwks,
            iss_parameter_supported: current.iss_parameter_supported,
            generation: cache.next_generation,
            fetched_at: current.fetched_at,
        };
        cache.provider = Some(refreshed.clone());
        Ok(refreshed)
    }

    async fn fetch_jwks(&self, url: &str) -> Result<CoreJsonWebKeySet, ProviderError> {
        let response = self.get(OidcCall::Jwks, url, None, JWKS_MAX_BYTES).await?;
        if response.status != reqwest::StatusCode::OK {
            return Err(ProviderError::Status);
        }
        serde_json::from_slice(&response.body).map_err(|_error| ProviderError::Jwks)
    }

    async fn fetch_userinfo(&self, url: &str, access_token: &str) -> Result<Value, ProviderError> {
        let response = self
            .get(
                OidcCall::UserInfo,
                url,
                Some(access_token),
                USERINFO_MAX_BYTES,
            )
            .await?;
        if response.status != reqwest::StatusCode::OK {
            return Err(ProviderError::UserInfo);
        }
        serde_json::from_slice(&response.body).map_err(|_error| ProviderError::UserInfo)
    }

    async fn get(
        &self,
        call: OidcCall,
        url: &str,
        bearer: Option<&str>,
        limit: usize,
    ) -> Result<BoundedResponse, ProviderError> {
        if !provider_url_is_secure(url, self.allow_http_loopback) {
            return Err(ProviderError::Metadata);
        }
        let parsed = Url::parse(url).ok();
        let span = spans::outbound(
            &reqwest::Method::GET,
            Peer::Oidc(call),
            parsed.as_ref(),
            None,
        );
        let guard = spans::OutboundGuard::new(&span);
        async {
            let mut builder = self.client.get(url);
            if let Some(token) = bearer {
                builder = builder.bearer_auth(token);
            }
            let response = match builder.send().await {
                Ok(response) => response,
                Err(error) => {
                    guard.finish(None);
                    return Err(http_error(&error));
                }
            };
            let status = response.status();
            if response
                .content_length()
                .is_some_and(|length| length > limit as u64)
            {
                guard.fail(Some(status.as_u16()), "too_large");
                return Err(ProviderError::ResponseTooLarge);
            }
            let mut body = Vec::new();
            let mut response = response;
            while let Some(chunk) = response.chunk().await.map_err(|error| {
                guard.fail(Some(status.as_u16()), "transport");
                http_error(&error)
            })? {
                if body.len().saturating_add(chunk.len()) > limit {
                    guard.fail(Some(status.as_u16()), "too_large");
                    return Err(ProviderError::ResponseTooLarge);
                }
                body.extend_from_slice(&chunk);
            }
            guard.finish(Some(status.as_u16()));
            Ok(BoundedResponse { status, body })
        }
        .instrument(span)
        .await
    }
}

fn decode_jwt_segment(token: &str, index: usize) -> Result<Vec<u8>, ProviderError> {
    let segment = token.split('.').nth(index).ok_or(ProviderError::IdToken)?;
    URL_SAFE_NO_PAD
        .decode(segment)
        .map_err(|_error| ProviderError::IdToken)
}

fn decode_jwt_header_alg(token: &str) -> Option<String> {
    let bytes = decode_jwt_segment(token, 0).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value.get("alg").and_then(Value::as_str).map(str::to_owned)
}

fn decode_jwt_payload(token: &str) -> Result<Value, ProviderError> {
    let bytes = decode_jwt_segment(token, 1)?;
    serde_json::from_slice(&bytes).map_err(|_error| ProviderError::IdToken)
}

fn claim_string(claims: &Value, name: &str) -> Option<String> {
    claims
        .get(name)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn claim_groups(claims: &Value, name: &str) -> Groups {
    if claims
        .get("_claim_names")
        .and_then(Value::as_object)
        .is_some_and(|names| names.contains_key(name))
    {
        return Groups::Unknown;
    }
    match claims.get(name) {
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => Groups::Known(
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        ),
        _ => Groups::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AuthorizationStart, BoundedResponse, CallbackInput, ExpectedLogin, ProviderError,
        claim_groups, metadata_endpoints_are_secure, provider_url_is_secure,
    };
    use flakeradar_core::federated::Groups;
    use serde_json::json;

    use crate::telemetry::spans::OidcCall;

    #[test]
    fn provider_urls_require_https_except_loopback() {
        assert!(provider_url_is_secure(
            "https://id.example.com/realms/main",
            false
        ));
        assert!(provider_url_is_secure(
            "http://localhost:8080/realms/main",
            true
        ));
        assert!(provider_url_is_secure("http://127.0.0.1:8080", true));
        assert!(provider_url_is_secure("http://[::1]:8080", true));
        assert!(provider_url_is_secure("https://10.0.0.5/realms/x", false));
        assert!(!provider_url_is_secure("http://localhost:8080", false));
        assert!(!provider_url_is_secure("http://127.0.0.1:8080", false));
        assert!(!provider_url_is_secure("http://id.example.com", true));
        assert!(!provider_url_is_secure("http://id.example.com", false));
        assert!(!provider_url_is_secure(
            "https://user:pass@id.example.com",
            true
        ));
        assert!(!provider_url_is_secure(
            "https://:pass@id.example.com",
            true
        ));
        assert!(!provider_url_is_secure("not a url", true));
        assert!(!provider_url_is_secure("file:///etc/passwd", true));
        assert!(!provider_url_is_secure("ftp://id.example.com", true));
    }

    #[test]
    fn an_https_issuer_refuses_loopback_http_metadata_endpoints() {
        use openidconnect::core::CoreProviderMetadata;
        use serde_json::json;
        let metadata: CoreProviderMetadata = serde_json::from_value(json!({
            "issuer": "https://id.example.com",
            "authorization_endpoint": "https://id.example.com/authorize",
            "token_endpoint": "http://127.0.0.1:8080/token",
            "jwks_uri": "https://id.example.com/jwks",
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"]
        }))
        .expect("the metadata parses");
        let error = metadata_endpoints_are_secure(&metadata, false)
            .expect_err("loopback HTTP is refused for an HTTPS issuer");
        assert!(matches!(error, ProviderError::Metadata), "{error:?}");
        metadata_endpoints_are_secure(&metadata, true)
            .expect("a loopback issuer accepts loopback HTTP endpoints");
    }

    #[test]
    fn a_client_refuses_invalid_provider_or_public_settings() {
        use super::{OidcClient, ProviderError};
        use crate::settings::{OidcSettings, PublicUrl, Secret};
        let settings = OidcSettings {
            issuer: "http://id.example.com".to_owned(),
            client_id: "client".to_owned(),
            client_secret: Secret::new("secret"),
            button_label: "Sign in".to_owned(),
            scopes: Vec::new(),
            username_claim: "preferred_username".to_owned(),
            groups_claim: "groups".to_owned(),
            login_max_age_hours: 24,
        };
        let public_url = PublicUrl::parse("https://flake.example.com");
        assert!(matches!(
            OidcClient::new(settings.clone(), &public_url),
            Err(ProviderError::Config)
        ));
        let mut valid = settings;
        valid.issuer = "https://id.example.com".to_owned();
        let bad_public = PublicUrl::parse("https://flake.example.com/path");
        assert!(matches!(
            OidcClient::new(valid, &bad_public),
            Err(ProviderError::Config)
        ));
    }

    #[test]
    fn secrets_do_not_appear_in_debug_output() {
        let start = AuthorizationStart {
            authorize_url: url::Url::parse("https://id.example.com/authorize?state=secret-state")
                .expect("a URL"),
            state: "secret-state".to_owned(),
            nonce: "secret-nonce".to_owned(),
            pkce_verifier: "secret-verifier".to_owned(),
        };
        let debug = format!("{start:?}");
        assert!(!debug.contains("secret-state"), "{debug}");
        assert!(!debug.contains("secret-nonce"), "{debug}");
        assert!(!debug.contains("secret-verifier"), "{debug}");
        let callback = CallbackInput {
            code: "secret-code",
            issuer: Some("https://id.example.com"),
        };
        let debug = format!("{callback:?}");
        assert!(!debug.contains("secret-code"), "{debug}");
        let expected = ExpectedLogin {
            nonce: "secret-nonce",
            pkce_verifier: "secret-verifier",
        };
        let debug = format!("{expected:?}");
        assert!(!debug.contains("secret-nonce"), "{debug}");
        assert!(!debug.contains("secret-verifier"), "{debug}");
        let response = BoundedResponse {
            status: reqwest::StatusCode::OK,
            body: b"secret-token-body".to_vec(),
        };
        let debug = format!("{response:?}");
        assert!(!debug.contains("secret-token-body"), "{debug}");
    }

    #[test]
    fn groups_are_known_for_an_array_and_unknown_for_missing_or_claim_names() {
        assert_eq!(
            claim_groups(&json!({"groups": []}), "groups"),
            Groups::Known(Vec::new())
        );
        assert_eq!(
            claim_groups(&json!({"groups": ["a", "b"]}), "groups"),
            Groups::Known(vec!["a".to_owned(), "b".to_owned()])
        );
        assert_eq!(claim_groups(&json!({}), "groups"), Groups::Unknown);
        assert_eq!(
            claim_groups(&json!({"groups": [1]}), "groups"),
            Groups::Unknown
        );
        assert_eq!(
            claim_groups(
                &json!({"_claim_names": {"groups": "src1"}, "groups": ["partial"]}),
                "groups"
            ),
            Groups::Unknown
        );
    }

    #[tokio::test]
    async fn a_get_refuses_an_insecure_url_before_any_request() {
        use super::{OidcClient, ProviderError};
        use crate::settings::{OidcSettings, PublicUrl, Secret};
        let settings = OidcSettings {
            issuer: "https://id.example.com".to_owned(),
            client_id: "client".to_owned(),
            client_secret: Secret::new("secret"),
            button_label: "Sign in".to_owned(),
            scopes: Vec::new(),
            username_claim: "preferred_username".to_owned(),
            groups_claim: "groups".to_owned(),
            login_max_age_hours: 24,
        };
        let client = OidcClient::new(settings, &PublicUrl::parse("https://flake.example.com"))
            .expect("the client builds");
        let error = client
            .get(
                OidcCall::Discovery,
                "http://id.example.com/.well-known/openid-configuration",
                None,
                1024,
            )
            .await
            .expect_err("an insecure URL is refused");
        assert!(matches!(error, ProviderError::Metadata), "{error:?}");
        let error = client
            .get(OidcCall::Discovery, "http://127.0.0.1:1/jwks", None, 1024)
            .await
            .expect_err("loopback HTTP is refused for an HTTPS issuer");
        assert!(matches!(error, ProviderError::Metadata), "{error:?}");
    }

    #[tokio::test]
    async fn chunked_responses_over_the_limit_are_refused() {
        use super::{HttpError, HttpTransport, OidcClient, ProviderError};
        use crate::settings::{OidcSettings, PublicUrl, Secret};
        use axum::Router;
        use axum::body::{Body, Bytes};
        use axum::routing::get;
        use futures_util::stream;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port");
        let port = listener.local_addr().expect("the address").port();
        let app = Router::new().route(
            "/large",
            get(|| async {
                let chunks = vec![
                    Ok::<_, std::io::Error>(Bytes::from_static(b"0123456789")),
                    Ok(Bytes::from_static(b"0123456789")),
                ];
                Body::from_stream(stream::iter(chunks))
            }),
        );
        let (shutdown, stopped) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = stopped.await;
                })
                .await;
        });

        let settings = OidcSettings {
            issuer: format!("http://127.0.0.1:{port}"),
            client_id: "client".to_owned(),
            client_secret: Secret::new("secret"),
            button_label: "Sign in".to_owned(),
            scopes: Vec::new(),
            username_claim: "preferred_username".to_owned(),
            groups_claim: "groups".to_owned(),
            login_max_age_hours: 24,
        };
        let client = OidcClient::new(settings, &PublicUrl::parse("http://localhost:8000"))
            .expect("the client builds");
        let error = client
            .get(
                OidcCall::Discovery,
                &format!("http://127.0.0.1:{port}/large"),
                None,
                10,
            )
            .await
            .expect_err("a chunked body over the limit is refused");
        assert!(
            matches!(error, ProviderError::ResponseTooLarge),
            "{error:?}"
        );

        let transport = HttpTransport {
            client: reqwest::Client::new(),
            limit: 10,
        };
        let mut request = super::HttpRequest::new(Vec::new());
        *request.method_mut() = axum::http::Method::GET;
        *request.uri_mut() = format!("http://127.0.0.1:{port}/large")
            .parse()
            .expect("the request URI parses");
        let error = transport
            .call_inner(request)
            .await
            .expect_err("a chunked transport body over the limit is refused");
        assert!(matches!(error, HttpError::TooLarge), "{error:?}");
        let _ = shutdown.send(());
        server.await.expect("the server stops");
    }

    #[tokio::test]
    async fn a_body_that_ends_before_its_chunked_terminator_is_a_failed_request() {
        use super::{HttpError, HttpRequest, HttpTransport};
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port");
        let port = listener.local_addr().expect("the address").port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("a connection");
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request).await;
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n")
                .await
                .expect("the first chunk is sent");
            stream
                .shutdown()
                .await
                .expect("the connection closes early");
        });
        let transport = HttpTransport {
            client: reqwest::Client::new(),
            limit: 1024,
        };
        let mut request = HttpRequest::new(Vec::new());
        *request.method_mut() = axum::http::Method::GET;
        *request.uri_mut() = format!("http://127.0.0.1:{port}/")
            .parse()
            .expect("the request URI parses");
        let error = transport
            .call_inner(request)
            .await
            .expect_err("a body without its final chunk is refused");
        assert!(matches!(error, HttpError::Failed), "{error:?}");
        server.await.expect("the server task finishes");
    }

    #[tokio::test]
    async fn a_truncated_provider_response_is_a_transport_failure() {
        use super::{OidcClient, ProviderError};
        use crate::settings::{OidcSettings, PublicUrl, Secret};
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port");
        let address = listener.local_addr().expect("the address");
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("a connection");
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request).await;
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 10\r\n\r\nab")
                .await;
            let _ = stream.shutdown().await;
        });
        let settings = OidcSettings {
            issuer: format!("http://{address}"),
            client_id: "client".to_owned(),
            client_secret: Secret::new("secret"),
            button_label: "Sign in".to_owned(),
            scopes: Vec::new(),
            username_claim: "preferred_username".to_owned(),
            groups_claim: "groups".to_owned(),
            login_max_age_hours: 24,
        };
        let client = OidcClient::new(settings, &PublicUrl::parse("http://localhost:8000"))
            .expect("the client builds");
        let error = client
            .get(
                OidcCall::UserInfo,
                &format!("http://{address}/userinfo"),
                None,
                1024,
            )
            .await
            .expect_err("a body that ends early is refused");
        assert!(matches!(error, ProviderError::Unreachable), "{error:?}");
        server.await.expect("the server ends");
    }

    #[tokio::test]
    async fn a_key_refresh_without_a_newer_copy_fetches_and_replaces_the_same_generation() {
        use super::{CachedProvider, OidcClient};
        use crate::settings::{OidcSettings, PublicUrl, Secret};
        use axum::Router;
        use axum::routing::get;
        use openidconnect::core::{CoreJsonWebKeySet, CoreProviderMetadata};
        use serde_json::json;

        async fn set_cache(
            client: &OidcClient,
            provider: Option<CachedProvider>,
            last_refresh: chrono::DateTime<chrono::FixedOffset>,
        ) {
            let mut cache = client.cache.lock().await;
            cache.provider = provider;
            cache.last_jwks_refresh = Some(last_refresh);
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port");
        let port = listener.local_addr().expect("the address").port();
        let app = Router::new().route("/jwks", get(|| async { axum::Json(json!({"keys": []})) }));
        let (shutdown, stopped) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = stopped.await;
                })
                .await;
        });
        let issuer = format!("http://127.0.0.1:{port}");
        let metadata: CoreProviderMetadata = serde_json::from_value(json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/authorize"),
            "token_endpoint": format!("{issuer}/token"),
            "jwks_uri": format!("{issuer}/jwks"),
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"]
        }))
        .expect("the metadata parses");
        let jwks = CoreJsonWebKeySet::new(Vec::new());
        let fetched_at = chrono::DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00")
            .expect("a fixed instant");
        let current = CachedProvider {
            metadata: metadata.clone().set_jwks(jwks.clone()),
            jwks: jwks.clone(),
            iss_parameter_supported: false,
            generation: 1,
            fetched_at,
        };
        let settings = OidcSettings {
            issuer: issuer.clone(),
            client_id: "client".to_owned(),
            client_secret: Secret::new("secret"),
            button_label: "Sign in".to_owned(),
            scopes: Vec::new(),
            username_claim: "preferred_username".to_owned(),
            groups_claim: "groups".to_owned(),
            login_max_age_hours: 24,
        };
        let client = OidcClient::new(settings, &PublicUrl::parse("http://localhost:8000"))
            .expect("the client builds");
        let stale_refresh = fetched_at - chrono::Duration::seconds(61);
        set_cache(&client, Some(current.clone()), stale_refresh).await;
        let refreshed = client
            .refresh_jwks(&current, fetched_at)
            .await
            .expect("a same-generation cache does not skip the fetch");
        assert_eq!(refreshed.generation, 1);

        set_cache(&client, None, stale_refresh).await;
        let refreshed = client
            .refresh_jwks(&current, fetched_at)
            .await
            .expect("a missing cache does not skip the fetch");
        assert_eq!(refreshed.generation, 2);
        let _ = shutdown.send(());
        server.await.expect("the server stops");
    }

    #[tokio::test]
    async fn a_key_refresh_keeps_a_newer_cache_set_while_its_fetch_waited() {
        use super::{CachedProvider, OidcClient};
        use crate::settings::{OidcSettings, PublicUrl, Secret};
        use axum::Router;
        use axum::routing::get;
        use openidconnect::core::{CoreJsonWebKeySet, CoreProviderMetadata};
        use serde_json::json;
        use std::sync::Arc;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port");
        let port = listener.local_addr().expect("the address").port();
        let issuer = format!("http://127.0.0.1:{port}");
        let metadata: CoreProviderMetadata = serde_json::from_value(json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/authorize"),
            "token_endpoint": format!("{issuer}/token"),
            "jwks_uri": format!("{issuer}/jwks"),
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"]
        }))
        .expect("the metadata parses");
        let jwks = CoreJsonWebKeySet::new(Vec::new());
        let fetched_at = chrono::DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00")
            .expect("a fixed instant");
        let current = CachedProvider {
            metadata: metadata.clone().set_jwks(jwks.clone()),
            jwks: jwks.clone(),
            iss_parameter_supported: false,
            generation: 1,
            fetched_at,
        };
        let newer = CachedProvider {
            metadata: metadata.set_jwks(jwks.clone()),
            jwks,
            iss_parameter_supported: false,
            generation: 2,
            fetched_at,
        };
        let settings = OidcSettings {
            issuer: issuer.clone(),
            client_id: "client".to_owned(),
            client_secret: Secret::new("secret"),
            button_label: "Sign in".to_owned(),
            scopes: Vec::new(),
            username_claim: "preferred_username".to_owned(),
            groups_claim: "groups".to_owned(),
            login_max_age_hours: 24,
        };
        let client = Arc::new(
            OidcClient::new(settings, &PublicUrl::parse("http://localhost:8000"))
                .expect("the client builds"),
        );
        let mut cache = client.cache.lock().await;
        cache.provider = Some(current.clone());
        cache.last_jwks_refresh = None;
        drop(cache);
        let handler_client = Arc::clone(&client);
        let app = Router::new().route(
            "/jwks",
            get(move || {
                let client = Arc::clone(&handler_client);
                let newer = newer.clone();
                async move {
                    let mut cache = client.cache.lock().await;
                    cache.provider = Some(newer);
                    cache.next_generation = 2;
                    axum::Json(json!({"keys": []}))
                }
            }),
        );
        let (shutdown, stopped) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = stopped.await;
                })
                .await;
        });
        let refreshed = client
            .refresh_jwks(&current, fetched_at)
            .await
            .expect("the newer cached keys are returned");
        assert_eq!(refreshed.generation, 2);
        let _ = shutdown.send(());
        server.await.expect("the server stops");
    }

    #[tokio::test]
    async fn a_login_that_waits_for_a_key_refresh_uses_the_newer_cached_keys() {
        use super::{CachedProvider, OidcClient};
        use crate::settings::{OidcSettings, PublicUrl, Secret};
        use openidconnect::core::{CoreJsonWebKeySet, CoreProviderMetadata};
        use serde_json::json;
        let metadata: CoreProviderMetadata = serde_json::from_value(json!({
            "issuer": "https://id.example.com",
            "authorization_endpoint": "https://id.example.com/authorize",
            "token_endpoint": "https://id.example.com/token",
            "jwks_uri": "https://id.example.com/jwks",
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"]
        }))
        .expect("the metadata parses");
        let jwks = CoreJsonWebKeySet::new(Vec::new());
        let fetched_at = chrono::DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00")
            .expect("a fixed instant");
        let current = CachedProvider {
            metadata: metadata.clone().set_jwks(jwks.clone()),
            jwks: jwks.clone(),
            iss_parameter_supported: false,
            generation: 1,
            fetched_at,
        };
        let cached = CachedProvider {
            metadata: metadata.set_jwks(jwks.clone()),
            jwks,
            iss_parameter_supported: false,
            generation: 2,
            fetched_at,
        };
        let settings = OidcSettings {
            issuer: "https://id.example.com".to_owned(),
            client_id: "client".to_owned(),
            client_secret: Secret::new("secret"),
            button_label: "Sign in".to_owned(),
            scopes: Vec::new(),
            username_claim: "preferred_username".to_owned(),
            groups_claim: "groups".to_owned(),
            login_max_age_hours: 24,
        };
        let client = OidcClient::new(settings, &PublicUrl::parse("https://flake.example.com"))
            .expect("the client builds");
        client.cache.lock().await.provider = Some(cached);
        let now = chrono::DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00")
            .expect("a fixed instant");
        let answer = client
            .refresh_jwks(&current, now)
            .await
            .expect("the waiting login reads the newer cached keys");
        assert_eq!(answer.generation, 2);
    }
}
