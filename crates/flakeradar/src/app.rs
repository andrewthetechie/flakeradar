//! The Axum app: state, routes, middleware and the fallback.
//!
//! [`build_app`] is the whole server minus the socket, so a test drives it with
//! `tower::ServiceExt::oneshot` instead of binding a port. Later tasks add their
//! routes to [`routes::router`], and every one of them runs under the middleware
//! [`with_common_layers`] applies.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::Mutex;

use tokio::sync::Notify;

use axum::Router;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{HeaderMap, HeaderName, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Redirect, Response};
use flakeradar_db::{clock::SharedClock, clock::SystemClock, reads::ReadSettings};
use sea_orm::DatabaseConnection;

use crate::assets::{Asset, AssetSource, NoAssets};
use crate::error::ApiError;
use crate::gate::Gate;
use crate::middleware::{
    cors_layer, no_store, report_arrival, request_log_layer, require_authenticated,
};
use crate::oauth::{OAuthServices, metadata::MetadataClient};
use crate::oidc::OidcClient;
use crate::password::Passwords;
use crate::refusals::RefusalLimit;
use crate::routes;
use crate::settings::Settings;
use crate::signin::SignInServices;
use crate::telemetry::TelemetryHandle;
use crate::trackers::http::Http;

/// The largest JSON request body the app accepts unless a route says otherwise.
///
/// Axum's own default is 2 MB, which is under a Pipeline report for a large
/// matrix, so it is raised to the 20 MiB `POST /api/ingest` already allows. The
/// ingest route replaces it with its own limit for the length of one request, so
/// an oversized upload is cut off rather than buffered whole.
pub const JSON_BODY_LIMIT: usize = 20 * 1024 * 1024;

/// How long a browser may keep a file under `assets/` without asking again.
///
/// Vite puts a content hash in every such name, so the bytes behind one name
/// never change and a year is as good as forever. A year is what every bundler's
/// own documentation recommends; a longer one buys nothing, and the maximum a
/// cache is allowed to honour is a year for the `max-age` directive.
const HASHED_ASSET_CACHE: &str = "public, max-age=31536000, immutable";

/// What a browser may do with a page it has already fetched.
///
/// `index.html` is the one file whose name says nothing about its content: a
/// rebuild rewrites it in place, so a cached copy would keep pointing at the
/// previous build's hashed files. `no-cache` still lets it be stored, and makes
/// the browser ask before using it, which the `ETag` turns into a 304.
const PAGE_CACHE: &str = "no-cache";

/// The path prefixes whose 404 is a JSON error rather than a page.
const API_PREFIXES: [&str; 3] = ["/api", "/mcp", "/metrics"];

/// The Content-Security-Policy for the application's HTML.
///
/// The app loads only its own bundle, CSS and fonts, and calls only its own
/// `/api`. The inline theme bootstrap in `index.html` is allowed by its SHA-256
/// hash so no other inline script can run. Inline styles are allowed because
/// React sets `style` attributes and the ALTCHA widget injects its own style
/// element; the policy still blocks every external style origin. ALTCHA solves
/// the challenge in a Worker created from a Blob URL, and the QR code and
/// recovery-code download use Blob URLs, so `worker-src` and `img-src` allow
/// `blob:` (and `data:` for older data-URI assets).
const APP_CSP: &str = "default-src 'self'; script-src 'self' 'sha256-O7DAsV5JABgN2rU5En4mFljOg0YYwo9idEhVhAeLbPc='; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self'; connect-src 'self'; worker-src 'self' blob:; object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'none'";

/// What every handler, middleware and extractor can reach.
#[derive(Debug, Clone)]
pub struct AppState {
    pool: DatabaseConnection,
    settings: Arc<Settings>,
    http: Http,
    assets: Arc<dyn AssetSource>,
    clock: SharedClock,
    request_signal: Option<Arc<Notify>>,
    signin: Arc<SignInServices>,
    oauth: Arc<OAuthServices>,
    oidc: Option<Arc<OidcClient>>,
    refusals: Arc<RefusalLimit>,
    forwarded_peer_warned: Arc<Mutex<BTreeSet<IpAddr>>>,
    telemetry: Arc<TelemetryHandle>,
}

impl AppState {
    /// Builds the state from the connection pool and the settings.
    ///
    /// Nothing is served from memory until [`AppState::with_assets`] names a
    /// source, which is how [`crate::server::Server`] hands the state the
    /// frontend it was built with. A test that has to know which instant a
    /// request wrote calls [`AppState::with_clock`].
    ///
    /// # Errors
    ///
    /// Returns an error when the shared Tracker HTTP client cannot be built.
    pub fn new(pool: DatabaseConnection, settings: Arc<Settings>) -> anyhow::Result<Self> {
        let http = Http::new()?;
        let clock: SharedClock = Arc::new(SystemClock);
        let oidc = match &settings.oidc {
            Some(configured) => Some(Arc::new(
                OidcClient::with_clock(
                    configured.clone(),
                    &settings.public_url,
                    Arc::clone(&clock),
                )
                .map_err(|error| {
                    anyhow::anyhow!("the identity provider client cannot be built: {error}")
                })?,
            )),
            None => None,
        };
        Ok(Self {
            pool,
            settings,
            http,
            assets: Arc::new(NoAssets),
            clock,
            request_signal: None,
            signin: Arc::default(),
            oauth: Arc::default(),
            oidc,
            refusals: Arc::default(),
            forwarded_peer_warned: Arc::new(Mutex::new(BTreeSet::new())),
            telemetry: Arc::default(),
        })
    }

    /// Replaces the clock every handler and worker reads, so a test can say
    /// which instant a request wrote.
    #[must_use]
    pub fn with_clock(mut self, clock: SharedClock) -> Self {
        if let Some(oidc) = &self.oidc {
            oidc.set_clock(Arc::clone(&clock));
        }
        self.clock = clock;
        self
    }

    /// Sets how much work a captcha asks for, so a test can solve one quickly.
    #[must_use]
    pub fn with_captcha_work(mut self, cost: u32, counters: u32) -> Self {
        self.signin = Arc::new(SignInServices {
            captcha: crate::captcha::Captcha::with_work(cost, counters),
            ..SignInServices::default()
        });
        self
    }

    /// Sets how much hashing and captcha work may run or wait at once, so a
    /// test can fill the queues. Call it after [`AppState::with_captcha_work`].
    #[must_use]
    pub fn with_sign_in_capacity(mut self, capacity: usize) -> Self {
        if let Some(signin) = Arc::get_mut(&mut self.signin) {
            signin.passwords = Passwords::with_capacity(capacity);
            signin.captcha_gate = Gate::with_capacity(capacity);
        }
        self
    }

    /// Gives handlers the running export's meter and dashboard sink.
    #[must_use]
    pub fn with_telemetry(mut self, telemetry: Arc<TelemetryHandle>) -> Self {
        self.telemetry = telemetry;
        self
    }

    /// What handlers reach of the running export.
    #[must_use]
    pub fn telemetry(&self) -> &TelemetryHandle {
        &self.telemetry
    }

    /// The sign-in services, for work that outlives its request.
    pub(crate) fn shared_signin(&self) -> Arc<SignInServices> {
        Arc::clone(&self.signin)
    }

    /// The hashing limit, attempt limits and captcha.
    #[must_use]
    pub fn signin(&self) -> &SignInServices {
        &self.signin
    }

    /// Replaces the client that fetches client metadata documents, so a test
    /// can answer them.
    #[must_use]
    pub fn with_metadata_client(mut self, metadata: MetadataClient) -> Self {
        self.oauth = Arc::new(OAuthServices {
            metadata,
            ..OAuthServices::default()
        });
        self
    }

    /// The metadata fetch and the registration limit of MCP sign-in.
    #[must_use]
    pub fn oauth(&self) -> &OAuthServices {
        &self.oauth
    }

    /// The configured identity provider client, when provider login is on.
    #[must_use]
    pub fn oidc(&self) -> Option<&Arc<OidcClient>> {
        self.oidc.as_ref()
    }

    /// The limit on auditing refused credentials.
    pub(crate) fn refusals(&self) -> &RefusalLimit {
        &self.refusals
    }

    /// The refusal limit shared with background denial work.
    pub(crate) fn shared_refusals(&self) -> Arc<RefusalLimit> {
        Arc::clone(&self.refusals)
    }

    /// The clock every handler reads the current instant from.
    #[must_use]
    pub fn clock(&self) -> &SharedClock {
        &self.clock
    }

    /// The read layer's view of these settings, on this state's clock.
    #[must_use]
    pub fn reads(&self) -> ReadSettings {
        self.settings.reads(Arc::clone(&self.clock))
    }

    /// The shared Tracker HTTP client every outward call goes through.
    #[must_use]
    pub fn http(&self) -> &Http {
        &self.http
    }

    /// The connection pool every query borrows from.
    #[must_use]
    pub fn pool(&self) -> &DatabaseConnection {
        &self.pool
    }

    /// The configuration the process runs with.
    #[must_use]
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// The source the fallback serves static files from.
    #[must_use]
    pub fn assets(&self) -> &dyn AssetSource {
        self.assets.as_ref()
    }

    /// Replaces the asset source, so a test serves the files it supplies.
    #[must_use]
    pub fn with_assets(mut self, assets: Arc<dyn AssetSource>) -> Self {
        self.assets = assets;
        self
    }

    /// Claims the untrusted-forwarded-peer warning for `peer` on this start.
    ///
    /// Answers false when `peer` was already warned for, when the small bounded
    /// set is full, or when the lock is poisoned.
    pub(crate) fn claim_forwarded_peer_warning(&self, peer: IpAddr) -> bool {
        let Ok(mut warned) = self.forwarded_peer_warned.lock() else {
            return false;
        };
        if warned.contains(&peer) || warned.len() >= crate::middleware::MAX_WARNED_FORWARDED_PEERS {
            return false;
        }
        warned.insert(peer);
        true
    }

    /// Fires `signal` when a request enters the app, for the one test that must
    /// know a body is being read.
    ///
    /// A graceful drain is proved by stopping the server mid-request, and no other
    /// observable says the handler has the request: the answer has not been
    /// written, the queue has moved on, and a socket that accepted a connection
    /// says nothing about the body. A deployment sets no signal, so the arrival
    /// check is one branch and no allocation.
    #[must_use]
    pub fn with_request_signal(mut self, signal: Arc<Notify>) -> Self {
        self.request_signal = Some(signal);
        self
    }

    /// Marks the arrival of one request, when a test is waiting for it.
    pub(crate) fn request_arrived(&self) {
        if let Some(signal) = &self.request_signal {
            signal.notify_one();
        }
    }
}

/// Builds the server's router over `state`.
pub fn build_app(state: AppState) -> Router {
    let settings = Arc::clone(&state.settings);
    let router = Router::new()
        .merge(routes::router(state.clone()))
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::password_gate::enforce,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            require_authenticated,
        ))
        // Just outside authentication, whose time the span includes.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::trace_request,
        ));
    with_common_layers(router, &settings)
        .layer(axum::middleware::map_response(security_headers))
        .layer(axum::middleware::map_response(no_store))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::warn_untrusted_forwarded_peer,
        ))
        .with_state(state.clone())
        // Applied to the finished app, so it is the outermost layer and an arrival
        // is reported even for a request the body limit or the CORS policy refuses
        // before a route runs.
        .layer(axum::middleware::from_fn_with_state(state, report_arrival))
}

/// Applies the browser hardening headers to every response.
///
/// Every response carries `X-Content-Type-Options: nosniff` and
/// `Referrer-Policy: no-referrer`. HTML gets the app's own CSP unless the handler
/// already set one (the API docs page does), and `X-Frame-Options: DENY`, so no
/// site can frame a page under the pointer for a click such as the MCP approval.
async fn security_headers(mut response: Response) -> Response {
    let html = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/html"));
    let headers = response.headers_mut();
    let _ = headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    let _ = headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("no-referrer"),
    );
    if html {
        if !headers.contains_key(header::CONTENT_SECURITY_POLICY) {
            let _ = headers.insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(APP_CSP),
            );
        }
        let _ = headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    }
    response
}

/// Applies the middleware every route runs under.
///
/// Axum applies a layer only to the routes that exist when it is applied, so
/// [`build_app`] calls this last. A test that registers its own route and wants
/// the app's own body limit, CORS policy and request log calls it too.
pub fn with_common_layers(router: Router<AppState>, settings: &Settings) -> Router<AppState> {
    router
        // Inner to outer: the body limit applies to whichever extractor reads the
        // body, CORS answers a browser's preflight before it reaches a route, and
        // the request log wraps both so every answer is logged once.
        .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT))
        .layer(cors_layer(settings))
        .layer(request_log_layer())
}

/// The response for a path that exists but does not answer this method.
///
/// The answer is the usual `{"detail": "Method Not Allowed"}` document with an
/// `Allow` header naming the methods the path does answer; Axum's own 405 has an
/// empty body and no document, which is not the shape this API answers.
async fn method_not_allowed() -> Response {
    method_not_allowed_body(None)
}

/// The 405 document, with `allow` when the path serves a known set of methods.
fn method_not_allowed_body(allow: Option<&'static str>) -> Response {
    let mut response =
        ApiError::new(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed").into_response();
    if let Some(allow) = allow {
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static(allow));
    }
    response
}

/// The response for a path no route matched.
///
/// A path with a trailing slash is redirected to the same path without it; every
/// API path is registered without the slash, so `GET /api/tests/` answers 307 and
/// the client retries. The fallback keeps that, and answers 404 only when there is
/// no slash to remove. Redirecting a path that then 404s is intended: the client
/// asked for a different resource.
///
/// The built frontend is mounted at `/`, after every API route, so a path no route
/// matched is a file when there is one and this 404 when there is not.
/// [`static_response`] is that mount; it answers first, and a path it does not
/// serve reaches the redirect and the 404.
async fn not_found(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if !is_api_path(uri.path())
        && let Some(response) = static_response(state.assets(), &method, &uri, &headers)
    {
        return response;
    }
    if let Some(target) = without_trailing_slash(&uri) {
        return Redirect::temporary(&target).into_response();
    }
    ApiError::new(StatusCode::NOT_FOUND, "Not Found").into_response()
}

/// Whether a path belongs to the API, the MCP endpoint or the metrics scrape.
///
/// A missing API route is a JSON error the consumers read, never a page, so
/// these prefixes never reach the assets.
pub(crate) fn is_api_path(path: &str) -> bool {
    API_PREFIXES.into_iter().any(|prefix| {
        path.strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// The static answer for `uri`, or `None` when the frontend does not serve it.
///
/// `None` sends the request on to the trailing-slash redirect and the 404, which
/// is what a path the frontend has no file for gets.
fn static_response(
    source: &dyn AssetSource,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
) -> Option<Response> {
    let path = relative_path(uri.path())?;
    if !is_inside_root(&path) {
        return Some(ApiError::new(StatusCode::NOT_FOUND, "Not Found").into_response());
    }
    let (asset, name) = match lookup(source, &path) {
        Some(found) => found,
        None if is_ui_page(&path) => {
            let asset = source.get("index.html")?;
            (asset, "index.html".to_owned())
        }
        None => return None,
    };
    if !matches!(*method, Method::GET | Method::HEAD) {
        // A frontend path answers every method but GET and HEAD with this 405,
        // and names the two it serves.
        return Some(method_not_allowed_body(Some("GET, HEAD")));
    }
    Some(asset_response(&asset, &name, method, headers))
}

/// The browser paths the built frontend owns, served `index.html` on a full
/// page load.
const UI_PATHS: [&str; 10] = [
    "login",
    "setup",
    "account",
    "admin/users",
    "admin/group-mappings",
    "admin/tokens",
    "admin/audit",
    "admin/trackers",
    "admin/repos",
    "oauth/authorize",
];

/// Whether a request path is one of the single-page application's own pages.
pub(crate) fn is_ui_page(path: &str) -> bool {
    UI_PATHS.contains(&path)
}

/// The path inside the frontend's root that a request path names.
fn relative_path(path: &str) -> Option<String> {
    percent_decode(path.strip_prefix('/')?)
}

/// Whether a decoded path stays inside the frontend's root.
///
/// A `..` segment, a backslash or a NUL is refused before the source is asked,
/// so no request can name a file the frontend does not contain. The percent
/// escapes are decoded first, so `%2e%2e` is refused exactly like `..`.
fn is_inside_root(path: &str) -> bool {
    !path.contains(['\\', '\0']) && path.split('/').all(|segment| segment != "..")
}

/// The file `path` names, following a directory to its `index.html`.
///
/// The answer is the asset and the name it was found under, which decides the
/// media type. A trailing slash is dropped first, so `/` and a directory path
/// resolve the way `StaticFiles(html=True)` resolved them.
fn lookup(source: &dyn AssetSource, path: &str) -> Option<(Asset, String)> {
    let path = path.trim_end_matches('/');
    if let Some(asset) = source.get(path) {
        return Some((asset, path.to_owned()));
    }
    let index = if path.is_empty() {
        "index.html".to_owned()
    } else {
        format!("{path}/index.html")
    };
    source.get(&index).map(|asset| (asset, index))
}

/// Whether the asset source serves `path`, including a directory's `index.html`.
pub(crate) fn serves_asset(source: &dyn AssetSource, path: &str) -> bool {
    let Some(relative) = relative_path(path) else {
        return false;
    };
    if !is_inside_root(&relative) {
        return false;
    }
    lookup(source, &relative).is_some()
}

/// The answer for one asset, honouring `If-None-Match`.
///
/// `content-length` is the file's own length even for `HEAD`: the method asks for
/// the headers a `GET` would carry, not for a zero-length file. Hyper would
/// otherwise derive the length from the empty body and announce `0`.
fn asset_response(asset: &Asset, name: &str, method: &Method, headers: &HeaderMap) -> Response {
    let cache = if name.starts_with("assets/") {
        HASHED_ASSET_CACHE
    } else {
        PAGE_CACHE
    };
    let etag = asset.etag().to_owned();
    if is_not_modified(headers, &etag) {
        return (
            StatusCode::NOT_MODIFIED,
            [
                (header::ETAG, etag),
                (header::CACHE_CONTROL, cache.to_owned()),
            ],
        )
            .into_response();
    }
    let body = if *method == Method::HEAD {
        Vec::new()
    } else {
        asset.data().to_vec()
    };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, content_type(name)),
            (header::ETAG, etag),
            (header::CACHE_CONTROL, cache.to_owned()),
            (header::CONTENT_LENGTH, asset.data().len().to_string()),
        ],
        body,
    )
        .into_response()
}

/// Whether the request already holds the bytes `etag` names.
///
/// A 304 is answered for `*` and for any tag in the list that matches with a weak
/// prefix stripped.
fn is_not_modified(headers: &HeaderMap, etag: &str) -> bool {
    let Some(value) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    if value.trim() == "*" {
        return true;
    }
    value.split(',').any(|tag| {
        let tag = tag.trim();
        tag.strip_prefix("W/").unwrap_or(tag) == etag
    })
}

/// The media type of `name`, with a charset on text.
fn content_type(name: &str) -> String {
    let media = mime_guess::from_path(name)
        .first_or_octet_stream()
        .to_string();
    if media.starts_with("text/") {
        format!("{media}; charset=utf-8")
    } else {
        media
    }
}

/// The bytes `%xx` escapes stand for, with anything else kept as written.
///
/// A path is percent-encoded on the wire and the lookup wants the decoded name, so
/// a request for `/assets/index%2Dabc.js` names the same file as the plain form.
/// An escape that is not two hexadecimal digits, and a byte sequence that is not
/// UTF-8, leave the path unreadable, which is the 404 below.
pub(crate) fn percent_decode(raw: &str) -> Option<String> {
    let input = raw.as_bytes();
    let mut decoded = Vec::with_capacity(input.len());
    let mut index = 0;
    while let Some(&byte) = input.get(index) {
        if byte == b'%' {
            let high = input.get(index + 1).copied().and_then(hex_digit);
            let low = input.get(index + 2).copied().and_then(hex_digit);
            if let (Some(high), Some(low)) = (high, low) {
                decoded.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        decoded.push(byte);
        index += 1;
    }
    String::from_utf8(decoded).ok()
}

/// The value of one hexadecimal digit.
fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// The request path with one trailing slash removed, query string kept.
///
/// A target that would leave this origin is refused, so a path such as
/// `//evil.example/` answers 404 instead of a redirect. Both the raw and the
/// decoded path are checked, because a browser decodes `%2f` and `%5c` before it
/// resolves a `Location`.
fn without_trailing_slash(uri: &Uri) -> Option<String> {
    let path = uri.path();
    if path == "/" {
        return None;
    }
    let trimmed = path.strip_suffix('/')?;
    let decoded = percent_decode(trimmed)?;
    if leaves_origin(&decoded) {
        return None;
    }
    let mut target = trimmed.to_owned();
    if let Some(query) = uri.query() {
        target.push('?');
        target.push_str(query);
    }
    Some(target)
}

/// Whether `path` would be read as another origin in a `Location` header.
fn leaves_origin(path: &str) -> bool {
    path.starts_with("//") || path.starts_with("/\\")
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::Arc;

    use super::AppState;

    #[tokio::test]
    async fn a_poisoned_warning_set_stays_quiet_instead_of_panicking() {
        let db = flakeradar_test_support::TestDb::new()
            .await
            .expect("a test database");
        let settings = crate::settings::Settings::from_map(&std::collections::BTreeMap::new())
            .expect("the defaults are valid");
        let state = AppState::new(db.connection().clone(), Arc::new(settings))
            .expect("the app state builds");
        let warned = Arc::clone(&state.forwarded_peer_warned);
        let poisoned = std::thread::spawn(move || {
            let _held = warned.lock().expect("not yet poisoned");
            std::panic::resume_unwind(Box::new("poison the lock"));
        })
        .join();
        assert!(poisoned.is_err());
        assert!(!state.claim_forwarded_peer_warning(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    }
}
