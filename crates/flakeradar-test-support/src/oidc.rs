//! A local OIDC provider for provider-client and login tests.
//!
//! The provider serves discovery, JWKS, token and `UserInfo` endpoints over
//! loopback HTTP. It signs ID tokens with embedded RSA test keys and can be
//! told to send a wrong claim, rotate its keys, slow down, oversize or redirect.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::missing_panics_doc,
    reason = "a test double fails loudly when the fixture or a token request is wrong"
)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use openidconnect::core::{
    CoreHmacKey, CoreJsonWebKeySet, CoreJwsSigningAlgorithm, CoreRsaPrivateSigningKey,
};
use openidconnect::{JsonWebKeyId, PrivateSigningKey as _};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use url::Url;

const KEY1_PEM: &str = include_str!("oidc_key1.pem");
const KEY2_PEM: &str = include_str!("oidc_key2.pem");
const KID1: &str = "key-1";
const KID2: &str = "key-2";

/// The client id the mock provider expects in its metadata.
pub const MOCK_CLIENT_ID: &str = "test-client";
/// The client secret the mock provider expects.
pub const MOCK_CLIENT_SECRET: &str = "test-secret";

/// The signing algorithm of the next ID token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockTokenAlgorithm {
    /// RSA PKCS#1 v1.5 with SHA-256 and the selected test key.
    Rs256,
    /// No signature (`alg: none`).
    None,
    /// HMAC-SHA256 keyed with the client secret.
    Hs256ClientSecret,
    /// HMAC-SHA256 keyed with the public key bytes.
    Hs256PublicKey,
}

/// What the mock provider serves and signs.
#[derive(Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each switch turns one failure mode of the mock provider on or off"
)]
pub struct MockProviderConfig {
    /// The issuer the discovery document names; defaults to the base URL.
    pub metadata_issuer: Option<String>,
    /// The `iss` claim of an ID token; defaults to the metadata issuer.
    pub issuer_claim: Option<String>,
    /// The `aud` claim; defaults to the client id.
    pub audience: Option<String>,
    /// The `azp` claim, when present.
    pub azp: Option<String>,
    /// A fixed `nonce` claim instead of the one from the authorization request.
    pub nonce_override: Option<String>,
    /// A fixed `exp` claim as Unix seconds.
    pub exp: Option<i64>,
    /// The `sub` claim.
    pub sub: String,
    /// The username claim value.
    pub username: Option<String>,
    /// The groups claim value; `None` omits it.
    pub groups: Option<Vec<String>>,
    /// Whether the `_claim_names` object advertises the cut-off groups claim.
    pub groups_claim_names: bool,
    /// Whether the ID token carries the username.
    pub username_in_id_token: bool,
    /// Whether the ID token carries the groups claim.
    pub groups_in_id_token: bool,
    /// Whether the discovery document advertises a `UserInfo` endpoint.
    pub userinfo: bool,
    /// A different `sub` in the `UserInfo` answer.
    pub userinfo_sub_override: Option<String>,
    /// A different username in the `UserInfo` answer.
    pub userinfo_username: Option<String>,
    /// Different groups in the `UserInfo` answer.
    pub userinfo_groups: Option<Vec<String>>,
    /// The signing algorithms the metadata advertises.
    pub algs: Vec<String>,
    /// Override the discovery document's authorization endpoint.
    pub authorization_endpoint: Option<String>,
    /// Override the discovery document's token endpoint.
    pub token_endpoint: Option<String>,
    /// Override the discovery document's JWKS URL.
    pub jwks_uri: Option<String>,
    /// Override the discovery document's `UserInfo` endpoint.
    pub userinfo_endpoint: Option<String>,
    /// The token endpoint auth methods the metadata advertises.
    pub token_auth_methods: Option<Vec<String>>,
    /// Extra bytes in the discovery document.
    pub metadata_padding_bytes: usize,
    /// A delay before answering discovery.
    pub metadata_delay_ms: Option<u64>,
    /// Whether discovery returns invalid JSON.
    pub metadata_bad_json: bool,
    /// A fixed status for the JWKS endpoint.
    pub jwks_status: Option<u16>,
    /// Whether the JWKS endpoint returns invalid JSON.
    pub jwks_bad_json: bool,
    /// A fixed status for the `UserInfo` endpoint.
    pub userinfo_status: Option<u16>,
    /// Whether `UserInfo` returns invalid JSON.
    pub userinfo_bad_json: bool,
    /// Which test keys the JWKS serves, by index.
    pub jwks_keys: Vec<usize>,
    /// Which test key signs the next ID token.
    pub signing_key: usize,
    /// The algorithm of the next ID token.
    pub alg: MockTokenAlgorithm,
    /// Whether to corrupt the signature after signing.
    pub corrupt_signature: bool,
    /// Whether the discovery document advertises the callback `iss` parameter.
    pub iss_parameter_supported: bool,
    /// The claim name that holds the username.
    pub username_claim_name: String,
    /// The claim name that holds the groups.
    pub groups_claim_name: String,
    /// A delay before answering the token endpoint.
    pub token_delay_ms: Option<u64>,
    /// Extra bytes added to the token response body.
    pub token_padding_bytes: usize,
    /// A fixed status code for the token endpoint.
    pub token_status: Option<u16>,
    /// Whether to include an ID token in the token response.
    pub include_id_token: bool,
    /// Whether discovery answers a redirect.
    pub redirect_discovery: bool,
    /// Whether the token endpoint answers a redirect.
    pub redirect_token: bool,
    /// Whether `UserInfo` answers a redirect.
    pub redirect_userinfo: bool,
}

struct PendingCode {
    nonce: String,
    challenge: String,
}

struct Runtime {
    base: String,
    config: MockProviderConfig,
    keys: [CoreRsaPrivateSigningKey; 2],
    codes: HashMap<String, PendingCode>,
    sequence: u64,
    discovery_requests: usize,
    jwks_requests: usize,
    token_requests: usize,
    userinfo_requests: usize,
    other_requests: usize,
    traceparent_seen: bool,
}

type Shared = Arc<Mutex<Runtime>>;

/// A running mock OIDC provider.
pub struct MockProvider {
    base: String,
    runtime: Shared,
    task: tokio::task::JoinHandle<()>,
}

impl std::fmt::Debug for MockProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockProvider")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

fn lock(state: &Shared) -> std::sync::MutexGuard<'_, Runtime> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

fn redirect() -> Response {
    (
        StatusCode::SEE_OTHER,
        [(header::LOCATION, "/redirected")],
        "redirect",
    )
        .into_response()
}

fn set_field(document: &mut Value, key: &str, value: Value) {
    let _ = document.as_object_mut().map(|object| {
        let _ = object.insert(key.to_owned(), value);
    });
}

async fn discovery(State(state): State<Shared>) -> Response {
    let (base, config, redirect_discovery) = {
        let mut runtime = lock(&state);
        runtime.discovery_requests += 1;
        (
            runtime.base.clone(),
            runtime.config.clone(),
            runtime.config.redirect_discovery,
        )
    };
    if redirect_discovery {
        return redirect();
    }
    if let Some(ms) = config.metadata_delay_ms {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
    if config.metadata_bad_json {
        return (StatusCode::OK, "not json").into_response();
    }
    let issuer = config
        .metadata_issuer
        .clone()
        .unwrap_or_else(|| base.clone());
    let authorization_endpoint = config
        .authorization_endpoint
        .clone()
        .unwrap_or_else(|| format!("{base}/authorize"));
    let token_endpoint = config
        .token_endpoint
        .clone()
        .unwrap_or_else(|| format!("{base}/token"));
    let jwks_uri = config
        .jwks_uri
        .clone()
        .unwrap_or_else(|| format!("{base}/jwks"));
    let mut document = json!({
        "issuer": issuer,
        "authorization_endpoint": authorization_endpoint,
        "token_endpoint": token_endpoint,
        "jwks_uri": jwks_uri,
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": config.algs,
        "code_challenge_methods_supported": ["S256"],
        "authorization_response_iss_parameter_supported": config.iss_parameter_supported,
    });
    if let Some(methods) = config.token_auth_methods {
        set_field(
            &mut document,
            "token_endpoint_auth_methods_supported",
            json!(methods),
        );
    }
    if config.metadata_padding_bytes > 0 {
        set_field(
            &mut document,
            "padding",
            Value::String("x".repeat(config.metadata_padding_bytes)),
        );
    }
    if config.userinfo {
        let endpoint = config
            .userinfo_endpoint
            .clone()
            .unwrap_or_else(|| format!("{base}/userinfo"));
        set_field(&mut document, "userinfo_endpoint", Value::String(endpoint));
    }
    Json(document).into_response()
}

async fn jwks(State(state): State<Shared>) -> Response {
    let runtime = {
        let mut runtime = lock(&state);
        runtime.jwks_requests += 1;
        if let Some(status) = runtime.config.jwks_status {
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            return (status, "{\"error\":\"server_error\"}").into_response();
        }
        if runtime.config.jwks_bad_json {
            return (StatusCode::OK, "not json").into_response();
        }
        let selected = runtime.config.jwks_keys.clone();
        let keys: Vec<_> = selected
            .iter()
            .filter_map(|index| runtime.keys.get(*index))
            .map(CoreRsaPrivateSigningKey::as_verification_key)
            .collect();
        CoreJsonWebKeySet::new(keys)
    };
    Json(serde_json::to_value(runtime).expect("the JWKS serializes")).into_response()
}

#[expect(
    clippy::too_many_lines,
    reason = "the mock token endpoint validates the code and builds one response in one place"
)]
async fn token(State(state): State<Shared>, _headers: HeaderMap, body: Bytes) -> Response {
    let delay = {
        let mut runtime = lock(&state);
        runtime.token_requests += 1;
        runtime.config.token_delay_ms
    };
    if let Some(ms) = delay {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
    let form: HashMap<String, String> = form_urlencoded::parse(&body).into_owned().collect();
    let (config, pending, base) = {
        let mut runtime = lock(&state);
        if let Some(status) = runtime.config.token_status {
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            return (status, "{\"error\":\"server_error\"}").into_response();
        }
        if runtime.config.redirect_token {
            return redirect();
        }
        let config = runtime.config.clone();
        let base = runtime.base.clone();
        if form.get("grant_type").map(String::as_str) != Some("authorization_code") {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "unsupported_grant_type"})),
            )
                .into_response();
        }
        let Some(code) = form.get("code") else {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "invalid_request"})),
            )
                .into_response();
        };
        let Some(pending) = runtime.codes.remove(code) else {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "invalid_grant"})),
            )
                .into_response();
        };
        let verifier = form.get("code_verifier").cloned().unwrap_or_default();
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        if challenge != pending.challenge {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "invalid_grant"})),
            )
                .into_response();
        }
        (config, pending, base)
    };

    let issuer = config
        .issuer_claim
        .clone()
        .unwrap_or_else(|| config.metadata_issuer.clone().unwrap_or(base));
    let audience = config
        .audience
        .clone()
        .unwrap_or_else(|| MOCK_CLIENT_ID.to_owned());
    let nonce = config
        .nonce_override
        .clone()
        .unwrap_or_else(|| pending.nonce.clone());
    let mut claims = json!({
        "iss": issuer,
        "sub": config.sub,
        "aud": audience,
        "exp": config.exp.unwrap_or(4_102_444_800_i64),
        "iat": 1_700_000_000_i64,
        "nonce": nonce,
    });
    if let Some(azp) = &config.azp {
        set_field(&mut claims, "azp", Value::String(azp.clone()));
    }
    if config.username_in_id_token
        && let Some(username) = &config.username
    {
        set_field(
            &mut claims,
            &config.username_claim_name,
            Value::String(username.clone()),
        );
    }
    if config.groups_in_id_token {
        if config.groups_claim_names {
            set_field(
                &mut claims,
                "_claim_names",
                json!({ config.groups_claim_name.clone(): "src1" }),
            );
        } else if let Some(groups) = &config.groups {
            set_field(
                &mut claims,
                &config.groups_claim_name,
                Value::Array(groups.iter().cloned().map(Value::String).collect()),
            );
        }
    }
    let token = {
        let runtime = lock(&state);
        sign_token(&runtime, &config, &claims)
    };
    let mut response = json!({
        "access_token": "mock-access-token",
        "token_type": "Bearer",
        "expires_in": 3600,
    });
    if config.include_id_token {
        set_field(&mut response, "id_token", Value::String(token));
    }
    if config.token_padding_bytes > 0 {
        set_field(
            &mut response,
            "padding",
            Value::String("x".repeat(config.token_padding_bytes)),
        );
    }
    Json(response).into_response()
}

fn sign_token(runtime: &Runtime, config: &MockProviderConfig, claims: &Value) -> String {
    let alg = match config.alg {
        MockTokenAlgorithm::Rs256 => "RS256",
        MockTokenAlgorithm::None => "none",
        MockTokenAlgorithm::Hs256ClientSecret | MockTokenAlgorithm::Hs256PublicKey => "HS256",
    };
    let kid = (config.alg == MockTokenAlgorithm::Rs256).then(|| {
        let kid = if config.signing_key == 1 { KID2 } else { KID1 };
        Value::String(kid.to_owned())
    });
    let mut header = json!({"alg": alg, "typ": "JWT"});
    if let Some(kid) = kid {
        set_field(&mut header, "kid", kid);
    }
    let header_text = URL_SAFE_NO_PAD.encode(header.to_string().as_bytes());
    let payload_text = URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes());
    let signing_input = format!("{header_text}.{payload_text}");
    let mut signature = match config.alg {
        MockTokenAlgorithm::Rs256 => {
            runtime
                .keys
                .get(config.signing_key.min(1))
                .map_or_else(Vec::new, |key| {
                    key.sign(
                        &CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256,
                        signing_input.as_bytes(),
                    )
                    .unwrap_or_default()
                })
        }
        MockTokenAlgorithm::None => Vec::new(),
        MockTokenAlgorithm::Hs256ClientSecret => CoreHmacKey::new(MOCK_CLIENT_SECRET.as_bytes())
            .sign(
                &CoreJwsSigningAlgorithm::HmacSha256,
                signing_input.as_bytes(),
            )
            .unwrap_or_default(),
        MockTokenAlgorithm::Hs256PublicKey => CoreHmacKey::new(KEY1_PEM.as_bytes())
            .sign(
                &CoreJwsSigningAlgorithm::HmacSha256,
                signing_input.as_bytes(),
            )
            .unwrap_or_default(),
    };
    if config.corrupt_signature {
        if let Some(last) = signature.last_mut() {
            *last ^= 0xff;
        } else {
            signature.push(1);
        }
    }
    let encoded = URL_SAFE_NO_PAD.encode(signature);
    format!("{signing_input}.{encoded}")
}

async fn userinfo(State(state): State<Shared>) -> Response {
    let config = {
        let mut runtime = lock(&state);
        runtime.userinfo_requests += 1;
        runtime.config.clone()
    };
    if config.redirect_userinfo {
        return redirect();
    }
    if let Some(status) = config.userinfo_status {
        let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        return (status, "{\"error\":\"server_error\"}").into_response();
    }
    if config.userinfo_bad_json {
        return (StatusCode::OK, "not json").into_response();
    }
    let sub = config
        .userinfo_sub_override
        .clone()
        .unwrap_or_else(|| config.sub.clone());
    let mut document = json!({"sub": sub});
    if let Some(username) = config
        .userinfo_username
        .clone()
        .or_else(|| config.username.clone())
    {
        set_field(
            &mut document,
            &config.username_claim_name,
            Value::String(username),
        );
    }
    if let Some(groups) = config
        .userinfo_groups
        .clone()
        .or_else(|| config.groups.clone())
    {
        set_field(
            &mut document,
            &config.groups_claim_name,
            Value::Array(groups.into_iter().map(Value::String).collect()),
        );
    }
    Json(document).into_response()
}

async fn note_traceparent(State(state): State<Shared>, request: Request, next: Next) -> Response {
    if request.headers().contains_key("traceparent") {
        lock(&state).traceparent_seen = true;
    }
    next.run(request).await
}

async fn fallback(State(state): State<Shared>) -> Response {
    lock(&state).other_requests += 1;
    (StatusCode::NOT_FOUND, "not found").into_response()
}

impl MockProvider {
    /// Starts a mock provider on a loopback port with default settings.
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port");
        let base = format!(
            "http://{}",
            listener.local_addr().expect("the bound address")
        );
        let key1 =
            CoreRsaPrivateSigningKey::from_pem(KEY1_PEM, Some(JsonWebKeyId::new(KID1.to_owned())))
                .expect("the first test key parses");
        let key2 =
            CoreRsaPrivateSigningKey::from_pem(KEY2_PEM, Some(JsonWebKeyId::new(KID2.to_owned())))
                .expect("the second test key parses");
        let config = MockProviderConfig {
            metadata_issuer: None,
            issuer_claim: None,
            audience: None,
            azp: None,
            nonce_override: None,
            exp: None,
            sub: "subject-1".to_owned(),
            username: Some("alice".to_owned()),
            groups: Some(vec!["team-a".to_owned()]),
            groups_claim_names: false,
            username_in_id_token: true,
            groups_in_id_token: true,
            userinfo: true,
            userinfo_sub_override: None,
            userinfo_username: None,
            userinfo_groups: None,
            algs: vec!["RS256".to_owned()],
            authorization_endpoint: None,
            token_endpoint: None,
            jwks_uri: None,
            userinfo_endpoint: None,
            token_auth_methods: Some(vec![
                "client_secret_basic".to_owned(),
                "client_secret_post".to_owned(),
            ]),
            metadata_padding_bytes: 0,
            metadata_delay_ms: None,
            metadata_bad_json: false,
            jwks_status: None,
            jwks_bad_json: false,
            userinfo_status: None,
            userinfo_bad_json: false,
            jwks_keys: vec![0],
            signing_key: 0,
            alg: MockTokenAlgorithm::Rs256,
            corrupt_signature: false,
            iss_parameter_supported: false,
            username_claim_name: "preferred_username".to_owned(),
            groups_claim_name: "groups".to_owned(),
            token_delay_ms: None,
            token_padding_bytes: 0,
            token_status: None,
            include_id_token: true,
            redirect_discovery: false,
            redirect_token: false,
            redirect_userinfo: false,
        };
        let runtime = Arc::new(Mutex::new(Runtime {
            base: base.clone(),
            config,
            keys: [key1, key2],
            codes: HashMap::new(),
            sequence: 0,
            discovery_requests: 0,
            jwks_requests: 0,
            token_requests: 0,
            userinfo_requests: 0,
            other_requests: 0,
            traceparent_seen: false,
        }));
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/jwks", get(jwks))
            .route("/authorize", get(|| async { "authorize" }))
            .route("/token", post(token))
            .route("/userinfo", get(userinfo))
            .fallback(fallback)
            .layer(middleware::from_fn_with_state(
                Arc::clone(&runtime),
                note_traceparent,
            ))
            .with_state(Arc::clone(&runtime));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base,
            runtime,
            task,
        }
    }

    /// The issuer URL the discovery document names by default.
    #[must_use]
    pub fn issuer(&self) -> &str {
        &self.base
    }

    /// The base URL of the provider.
    #[must_use]
    pub fn base(&self) -> &str {
        &self.base
    }

    /// Changes the provider configuration.
    pub fn update(&self, update: impl FnOnce(&mut MockProviderConfig)) {
        update(&mut lock(&self.runtime).config);
    }

    /// Records an authorization request and answers its one-time code.
    #[must_use]
    pub fn authorize(&self, authorize_url: &Url) -> String {
        let mut nonce = String::new();
        let mut challenge = String::new();
        for (name, value) in authorize_url.query_pairs() {
            match name.as_ref() {
                "nonce" => nonce = value.into_owned(),
                "code_challenge" => challenge = value.into_owned(),
                _ => {}
            }
        }
        assert!(!nonce.is_empty(), "the authorization URL carries a nonce");
        assert!(
            !challenge.is_empty(),
            "the authorization URL carries a PKCE challenge"
        );
        let mut runtime = lock(&self.runtime);
        runtime.sequence += 1;
        let code = format!("code-{}", runtime.sequence);
        let _ = runtime
            .codes
            .insert(code.clone(), PendingCode { nonce, challenge });
        code
    }

    /// How many discovery documents were served.
    #[must_use]
    pub fn discovery_requests(&self) -> usize {
        lock(&self.runtime).discovery_requests
    }

    /// How many JWKS documents were served.
    #[must_use]
    pub fn jwks_requests(&self) -> usize {
        lock(&self.runtime).jwks_requests
    }

    /// How many token requests arrived.
    #[must_use]
    pub fn token_requests(&self) -> usize {
        lock(&self.runtime).token_requests
    }

    /// How many `UserInfo` requests arrived.
    #[must_use]
    pub fn userinfo_requests(&self) -> usize {
        lock(&self.runtime).userinfo_requests
    }

    /// How many requests reached no known endpoint.
    #[must_use]
    pub fn other_requests(&self) -> usize {
        lock(&self.runtime).other_requests
    }

    /// Whether any provider request carried a `traceparent` header.
    #[must_use]
    pub fn saw_traceparent(&self) -> bool {
        lock(&self.runtime).traceparent_seen
    }
}

impl Drop for MockProvider {
    fn drop(&mut self) {
        self.task.abort();
    }
}
