//! Middleware: the default-deny Caller gate, the CORS policy, the no-store
//! response rule, the request log line and the arrival signal a drain test waits
//! on.

// Rust guideline compliant 2026-07-21

use axum::extract::{ConnectInfo, MatchedPath, Request, State};
use axum::http::{HeaderValue, Method};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use flakeradar_core::auth::Caller;
use tower_http::classify::{ServerErrorsAsFailures, SharedClassifier};
use tower_http::cors::{AllowOrigin, Any, CorsLayer};
use tower_http::trace::{
    DefaultOnBodyChunk, DefaultOnEos, DefaultOnFailure, DefaultOnRequest, DefaultOnResponse,
    MakeSpan, TraceLayer,
};
use tracing::{Level, Span};

use crate::app::AppState;
use crate::settings::Settings;
use crate::telemetry::browser::INTAKE_PATH;
use crate::telemetry::spans::{self, RequestTrace};

/// The request header a CI system presents an API token in.
///
/// An API token may also arrive as an `Authorization: Bearer`; this header is
/// what `actions/report/report.sh` sends.
pub const API_KEY_HEADER: &str = "x-api-key";

/// The one 401 body every missing or invalid credential gets.
pub const AUTHENTICATION_REQUIRED: &str = "Authentication required";

/// Resolves a Caller for every route that is not explicitly open.
///
/// The route table in [`crate::open`] is the only list of anonymous paths. Every
/// other path — including an unknown `/api` path — needs a valid session, API
/// token or, on the MCP transport, an OAuth access token. The MCP transport
/// authenticates itself so its 401 can carry the protocol's challenge.
pub async fn require_authenticated(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    if crate::mcp::owns_path(path) {
        return next.run(request).await;
    }
    let open = crate::open::is_open(&state, request.method(), path);
    let (mut parts, body) = request.into_parts();
    let trace = parts.extensions.remove::<RequestTrace>();
    if open {
        return traced(trace, None, next.run(Request::from_parts(parts, body))).await;
    }
    let peer = parts
        .extensions
        .get::<ConnectInfo<std::net::SocketAddr>>()
        .map(|info| info.0.ip());
    let auth =
        match crate::caller::resolve_request(&state, &parts.headers, &parts.method, peer).await {
            Ok(auth) => auth,
            Err(error) => return error.into_response(),
        };
    let caller = auth.caller.clone();
    parts.extensions.insert(auth);
    traced(
        trace,
        Some(&caller),
        next.run(Request::from_parts(parts, body)),
    )
    .await
}

/// Runs `next` in the request's span, when the request has one.
async fn traced<F: Future>(
    trace: Option<RequestTrace>,
    caller: Option<&Caller>,
    next: F,
) -> F::Output {
    match trace {
        Some(trace) => trace.run(caller, next).await,
        None => next.await,
    }
}

/// The paths that answer probes and scrapes, which hide real requests in a
/// trace list.
const UNTRACED_PATHS: [&str; 4] = ["/api/health", "/api/health/ready", "/metrics", INTAKE_PATH];

/// Whether a request for `path`, which matched `route`, gets a span.
///
/// Health checks, the scrape, the dashboard's intake and the frontend's files
/// get none.
fn is_traced(state: &AppState, route: Option<&str>, path: &str) -> bool {
    let path = path
        .strip_suffix('/')
        .filter(|trimmed| !trimmed.is_empty())
        .unwrap_or(path);
    if UNTRACED_PATHS.contains(&path) || path == "/docs/redoc.standalone.js" {
        return false;
    }
    // What no route matched is a file of the frontend or an unknown path.
    route.is_some()
        || crate::app::is_api_path(path)
        || !crate::open::is_open(state, &Method::GET, path)
}

/// Makes the request's span and records how it was answered.
///
/// The span is not entered here: [`require_authenticated`], or the MCP
/// transport, enters it once the Caller is known, so it can still join the
/// client's trace. It reads `traceparent` and never `baggage`.
pub(crate) async fn trace_request(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(MatchedPath::as_str);
    if !is_traced(&state, route, request.uri().path()) {
        return next.run(request).await;
    }
    let span = spans::server(request.method(), route);
    let traceparent = request
        .headers()
        .get("traceparent")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    request
        .extensions_mut()
        .insert(RequestTrace::new(span.clone(), traceparent));
    let response = next.run(request).await;
    spans::finish_server(&span, response.status().as_u16());
    response
}

/// The most untrusted peers one start logs a warning for.
///
/// A client can send `X-Forwarded-For` directly, so the remembered peers are
/// bounded. Eight covers a few misconfigured proxies while a scan over many
/// addresses cannot grow memory or fill the log.
pub(crate) const MAX_WARNED_FORWARDED_PEERS: usize = 8;

/// The warning logged once per untrusted peer, up to the bounded set.
const UNTRUSTED_FORWARDED_PEER_WARNING: &str = "X-Forwarded-For came from a peer outside TRUSTED_PROXIES; add that peer to FLAKERADAR_TRUSTED_PROXIES only if it is your proxy, because a direct client can forge the header";

/// Warns once per untrusted peer, up to a small bound, on a forwarded header.
///
/// The address a forwarded header names is ignored unless that peer is trusted,
/// so a wrong list leaves every client behind the proxy sharing one rate-limit key.
/// The warning names the peer and the setting, and says to add the peer only when
/// it is the operator's own proxy: a direct client can send the header too, and
/// trusting that address would let its sender choose the client address. At most
/// [`MAX_WARNED_FORWARDED_PEERS`] peers are reported for each start.
pub(crate) async fn warn_untrusted_forwarded_peer(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    if request.headers().contains_key("x-forwarded-for")
        && let Some(peer) = request
            .extensions()
            .get::<ConnectInfo<std::net::SocketAddr>>()
            .map(|info| info.0.ip().to_canonical())
        && !state
            .settings()
            .trusted_proxy_nets()
            .iter()
            .any(|net| net.contains(&peer))
        && state.claim_forwarded_peer_warning(peer)
    {
        tracing::warn!(
            name: "server.untrusted_forwarded_peer",
            peer = %peer,
            setting = "FLAKERADAR_TRUSTED_PROXIES",
            message = UNTRUSTED_FORWARDED_PEER_WARNING,
        );
    }
    next.run(request).await
}

/// Adds `Cache-Control: no-store` to a response that carries no policy of its own.
///
/// A handler that already chose a stricter value, such as the static asset
/// cache, keeps it. Everything the API returns, including errors, is data about
/// Repo state and must not be stored by a shared cache.
pub async fn no_store(mut response: Response) -> Response {
    if !response
        .headers()
        .contains_key(axum::http::header::CACHE_CONTROL)
    {
        response.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        );
    }
    response
}

/// Reports to the state that one request has entered the app.
///
/// This is a test seam, and the only way to wait for the state the graceful drain
/// is proved against: a stop fired mid-upload needs to know the handler holds an
/// unfinished body, which no answer, row or queue reports. A deployment installs
/// no signal, so the call costs one branch. See [`AppState::with_request_signal`].
pub async fn report_arrival(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    state.request_arrived();
    next.run(request).await
}

/// The CORS policy every route answers with.
///
/// The configured origins are echoed back, any method and any header are allowed,
/// and credentials are off. An origin that is not configured is answered without
/// an `Access-Control-Allow-Origin`, so the browser blocks it.
pub(crate) fn cors_layer(settings: &Settings) -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::list(cors_origins(settings)))
        .allow_methods(Any)
        .allow_headers(Any)
}

/// The configured origins that can be echoed as a header value.
///
/// An entry that cannot be one, such as a value with a newline in it, is dropped
/// rather than failing every request: a policy with one unusable origin still
/// serves the usable ones.
fn cors_origins(settings: &Settings) -> Vec<HeaderValue> {
    settings
        .cors_origin_list()
        .iter()
        .filter_map(|origin| HeaderValue::try_from(origin).ok())
        .collect()
}

/// The span one request is logged under.
///
/// It records the method and the path, never the URI: a query string can carry a
/// token, and a logged outbound URL can carry a Webhook URL, which is a
/// credential (ADR 0009). The response line adds the status and the latency.
#[derive(Debug, Clone, Copy, Default)]
pub struct RequestSpan;

impl<B> MakeSpan<B> for RequestSpan {
    fn make_span(&mut self, request: &axum::http::Request<B>) -> Span {
        tracing::info_span!(
            "request",
            method = %request.method(),
            path = %request.uri().path(),
        )
    }
}

/// The request log's layer, named so its constructor can say what it returns.
pub(crate) type RequestLog = TraceLayer<
    SharedClassifier<ServerErrorsAsFailures>,
    RequestSpan,
    DefaultOnRequest,
    DefaultOnResponse,
    DefaultOnBodyChunk,
    DefaultOnEos,
    DefaultOnFailure,
>;

/// The request log: one span per request, one line per response.
pub(crate) fn request_log_layer() -> RequestLog {
    TraceLayer::new_for_http()
        .make_span_with(RequestSpan)
        .on_response(DefaultOnResponse::new().level(Level::INFO))
        .on_failure(DefaultOnFailure::new().level(Level::ERROR))
}

#[cfg(test)]
mod tests {
    //! The comparison and the CORS policy need no server, so they are checked here.

    use axum::Router;
    use axum::body::Body;
    use axum::http::{HeaderValue, Method, Request, StatusCode, header};
    use axum::routing::get;
    use tower::ServiceExt as _;

    use super::{cors_layer, cors_origins};
    use crate::settings::Settings;

    #[test]
    fn an_unusable_cors_origin_is_dropped_and_the_rest_kept() {
        let settings = Settings {
            cors_origins: "http://localhost:5173,\n,https://a.example.com".to_owned(),
            ..Settings::default()
        };
        let origins = cors_origins(&settings);
        assert_eq!(
            origins,
            [
                HeaderValue::from_static("http://localhost:5173"),
                HeaderValue::from_static("https://a.example.com")
            ]
        );
    }

    #[test]
    fn a_preflight_from_a_configured_origin_is_allowed() {
        let settings = Settings {
            cors_origins: "http://localhost:5173".to_owned(),
            ..Settings::default()
        };
        let allowed = preflight(&settings, "http://localhost:5173");
        assert_eq!(allowed.status(), StatusCode::OK);
        assert_eq!(
            allowed.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN),
            Some(&HeaderValue::from_static("http://localhost:5173"))
        );
        assert_eq!(
            allowed.headers().get(header::ACCESS_CONTROL_ALLOW_METHODS),
            Some(&HeaderValue::from_static("*"))
        );

        let refused = preflight(&settings, "https://elsewhere.example.com");
        assert_eq!(
            refused.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN),
            None
        );
    }

    /// The answer a browser's preflight from `origin` gets.
    fn preflight(settings: &Settings, origin: &str) -> axum::response::Response {
        let app = Router::new()
            .route("/", get(|| async {}))
            .layer(cors_layer(settings));
        let request = Request::builder()
            .method(Method::OPTIONS)
            .uri("/")
            .header(header::ORIGIN, origin)
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
            .body(Body::empty())
            .expect("the fixture request builds");
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a current-thread runtime builds")
            .block_on(app.oneshot(request))
            .expect("the app answers")
    }
}
