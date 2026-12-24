//! A fake OTLP collector that keeps what it receives.
//!
//! It runs on its own thread with its own runtime, so a test may block its
//! runtime, as a flush does, and the collector still answers. Tests read the
//! decoded data: what left the process, not what the SDK holds.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::missing_panics_doc,
    reason = "a double fails loudly when it is asked for something it cannot answer"
)]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Read as _;
use std::net::{SocketAddr, TcpListener as StdListener};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value};
use opentelemetry_proto::tonic::metrics::v1::{NumberDataPoint, metric, number_data_point};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::pem::PemObject as _;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};

/// The CA a client trusts to reach [`Collector::start_tls`].
const CA_PEM: &str = include_str!("collector_ca.pem");
/// The collector's certificate, for `localhost` and `127.0.0.1`.
const CERT_PEM: &[u8] = include_bytes!("collector_cert.pem");
/// The key of [`CERT_PEM`]. It protects nothing: it exists for tests.
const KEY_PEM: &[u8] = include_bytes!("collector_key.pem");

/// Attribute values as text, by key.
pub type Attributes = BTreeMap<String, String>;

/// How the collector answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Behavior {
    /// Takes every request.
    #[default]
    Accept,
    /// Closes each new connection without reading it.
    Refuse,
    /// Reads each request and never answers.
    Hang,
    /// Answers 503.
    Unavailable,
}

/// One request, with its body already decompressed.
#[derive(Debug, Clone)]
pub struct ReceivedRequest {
    /// The path, such as `/v1/traces`.
    pub path: String,
    /// The headers, with lower-case names.
    pub headers: Vec<(String, String)>,
    /// The protobuf body.
    pub body: Vec<u8>,
}

/// One exported span.
#[derive(Debug, Clone)]
pub struct ReceivedSpan {
    /// The span's name.
    pub name: String,
    /// The trace id in hexadecimal.
    pub trace_id: String,
    /// The span id in hexadecimal.
    pub span_id: String,
    /// The parent's span id, empty for a root.
    pub parent_span_id: String,
    /// The OTLP span kind.
    pub kind: i32,
    /// The span's attributes.
    pub attributes: Attributes,
    /// The trace and span id of each link.
    pub links: Vec<(String, String)>,
    /// The names of the span's events.
    pub events: Vec<String>,
    /// The OTLP status code.
    pub status_code: i32,
    /// The status description.
    pub status_message: String,
    /// The resource's attributes.
    pub resource: Attributes,
}

/// One exported log record.
#[derive(Debug, Clone)]
pub struct ReceivedLog {
    /// The message, empty when the record has none.
    pub body: String,
    /// The severity's name.
    pub severity: String,
    /// The event's name.
    pub event_name: String,
    /// The scope's name.
    pub scope: String,
    /// The trace id in hexadecimal, empty outside a trace.
    pub trace_id: String,
    /// The span id in hexadecimal.
    pub span_id: String,
    /// The record's attributes.
    pub attributes: Attributes,
    /// The resource's attributes.
    pub resource: Attributes,
}

/// One data point of one metric.
#[derive(Debug, Clone)]
pub struct ReceivedPoint {
    /// The instrument's name.
    pub name: String,
    /// The instrument's unit.
    pub unit: String,
    /// The point's attributes.
    pub attributes: Attributes,
    /// The value of a gauge or a sum, and the sum of a histogram.
    pub value: f64,
    /// How many measurements a histogram point holds; 0 for the others.
    pub count: u64,
    /// The histogram's explicit bucket boundaries; empty for other kinds.
    pub explicit_bounds: Vec<f64>,
    /// The histogram's bucket counts; empty for other kinds.
    pub bucket_counts: Vec<u64>,
    /// The resource's attributes.
    pub resource: Attributes,
}

/// What the test thread and the collector thread share.
#[derive(Debug, Default)]
struct Shared {
    behavior: Mutex<Behavior>,
    requests: Mutex<Vec<ReceivedRequest>>,
    connections: AtomicUsize,
}

impl Shared {
    fn behavior(&self) -> Behavior {
        *self.behavior.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A collector listening on a loopback port until it is dropped.
#[derive(Debug)]
pub struct Collector {
    address: SocketAddr,
    scheme: &'static str,
    shared: Arc<Shared>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Collector {
    /// A collector that speaks plain HTTP.
    #[must_use]
    pub fn start() -> Self {
        Self::listen(None, "http")
    }

    /// A collector that speaks TLS, and the PEM of the CA that signed it.
    #[must_use]
    pub fn start_tls() -> (Self, &'static str) {
        (Self::listen(Some(acceptor()), "https"), CA_PEM)
    }

    fn listen(tls: Option<TlsAcceptor>, scheme: &'static str) -> Self {
        let listener = StdListener::bind("127.0.0.1:0").expect("a loopback port");
        listener
            .set_nonblocking(true)
            .expect("a non-blocking socket");
        let address = listener.local_addr().expect("the bound address");
        let shared = Arc::new(Shared::default());
        let (stop, stopped) = oneshot::channel();
        let state = Arc::clone(&shared);
        let thread = std::thread::spawn(move || serve(listener, tls, state, stopped));
        Self {
            address,
            scheme,
            shared,
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    /// The base URL, the value of `OTEL_EXPORTER_OTLP_ENDPOINT`.
    #[must_use]
    pub fn url(&self) -> String {
        format!("{}://{}", self.scheme, self.address)
    }

    /// Changes how the collector answers from now on.
    pub fn set(&self, behavior: Behavior) {
        *self
            .shared
            .behavior
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = behavior;
    }

    /// How many connections were opened, refused ones included.
    #[must_use]
    pub fn connections(&self) -> usize {
        self.shared.connections.load(Ordering::SeqCst)
    }

    /// Every request so far, in the order it arrived.
    #[must_use]
    pub fn requests(&self) -> Vec<ReceivedRequest> {
        self.shared
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether `needle` is anywhere in a path or a body.
    ///
    /// Headers are left out, because the login header is meant to be there.
    #[must_use]
    pub fn contains(&self, needle: &str) -> bool {
        assert!(!needle.is_empty(), "an empty needle is in everything");
        self.requests().iter().any(|request| {
            request.path.contains(needle)
                || request
                    .body
                    .windows(needle.len())
                    .any(|window| window == needle.as_bytes())
        })
    }

    /// The bodies sent to `path`, decoded as `T`.
    fn decoded<T: prost::Message + Default>(&self, path: &str) -> Vec<T> {
        self.requests()
            .iter()
            .filter(|request| request.path.ends_with(path))
            .map(|request| T::decode(request.body.as_slice()).expect("an OTLP protobuf body"))
            .collect()
    }

    /// Every exported span.
    #[must_use]
    pub fn spans(&self) -> Vec<ReceivedSpan> {
        let mut found = Vec::new();
        for request in self.decoded::<ExportTraceServiceRequest>("/v1/traces") {
            for resource_spans in request.resource_spans {
                let resource = attributes(&resource_spans.resource.unwrap_or_default().attributes);
                for span in resource_spans.scope_spans.into_iter().flat_map(|s| s.spans) {
                    let status = span.status.unwrap_or_default();
                    found.push(ReceivedSpan {
                        name: span.name,
                        trace_id: hex(&span.trace_id),
                        span_id: hex(&span.span_id),
                        parent_span_id: hex(&span.parent_span_id),
                        kind: span.kind,
                        attributes: attributes(&span.attributes),
                        links: span
                            .links
                            .iter()
                            .map(|link| (hex(&link.trace_id), hex(&link.span_id)))
                            .collect(),
                        events: span.events.into_iter().map(|event| event.name).collect(),
                        status_code: status.code,
                        status_message: status.message,
                        resource: resource.clone(),
                    });
                }
            }
        }
        found
    }

    /// Every exported log record.
    #[must_use]
    pub fn logs(&self) -> Vec<ReceivedLog> {
        let mut found = Vec::new();
        for request in self.decoded::<ExportLogsServiceRequest>("/v1/logs") {
            for resource_logs in request.resource_logs {
                let resource = attributes(&resource_logs.resource.unwrap_or_default().attributes);
                for scoped in resource_logs.scope_logs {
                    let scope = scoped.scope.unwrap_or_default().name;
                    for record in scoped.log_records {
                        found.push(ReceivedLog {
                            body: record.body.as_ref().map_or_else(String::new, text),
                            severity: record.severity_text,
                            event_name: record.event_name,
                            scope: scope.clone(),
                            trace_id: hex(&record.trace_id),
                            span_id: hex(&record.span_id),
                            attributes: attributes(&record.attributes),
                            resource: resource.clone(),
                        });
                    }
                }
            }
        }
        found
    }

    /// Every exported data point of gauges, sums and histograms.
    #[must_use]
    pub fn metrics(&self) -> Vec<ReceivedPoint> {
        self.metric_exports().into_iter().flatten().collect()
    }

    /// The data points of each metric export request, in the order sent.
    ///
    /// One entry is one `/v1/metrics` request, so a test can assert what the
    /// last export carried rather than what any export carried.
    #[must_use]
    pub fn metric_exports(&self) -> Vec<Vec<ReceivedPoint>> {
        self.decoded::<ExportMetricsServiceRequest>("/v1/metrics")
            .into_iter()
            .map(points_of)
            .collect()
    }
}

/// Every data point in one metric export request.
fn points_of(request: ExportMetricsServiceRequest) -> Vec<ReceivedPoint> {
    let mut found = Vec::new();
    for resource_metrics in request.resource_metrics {
        let resource = attributes(&resource_metrics.resource.unwrap_or_default().attributes);
        let metrics = resource_metrics.scope_metrics.into_iter();
        for one in metrics.flat_map(|scoped| scoped.metrics) {
            let point = |attributes_of: &[KeyValue],
                         value: f64,
                         count: u64,
                         explicit_bounds: Vec<f64>,
                         bucket_counts: Vec<u64>| ReceivedPoint {
                name: one.name.clone(),
                unit: one.unit.clone(),
                attributes: attributes(attributes_of),
                value,
                count,
                explicit_bounds,
                bucket_counts,
                resource: resource.clone(),
            };
            let number = |data: &NumberDataPoint| {
                point(&data.attributes, number_of(data), 0, Vec::new(), Vec::new())
            };
            match &one.data {
                Some(metric::Data::Gauge(gauge)) => {
                    found.extend(gauge.data_points.iter().map(number));
                }
                Some(metric::Data::Sum(sum)) => {
                    found.extend(sum.data_points.iter().map(number));
                }
                Some(metric::Data::Histogram(histogram)) => {
                    found.extend(histogram.data_points.iter().map(|data| {
                        point(
                            &data.attributes,
                            data.sum.unwrap_or_default(),
                            data.count,
                            data.explicit_bounds.clone(),
                            data.bucket_counts.clone(),
                        )
                    }));
                }
                // The server makes no other kind, and a test that
                // waits for its points then finds none.
                _ => {}
            }
        }
    }
    found
}

impl Drop for Collector {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            // A collector thread that already ended has nothing to stop.
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            // Its panic has already been reported by the panic hook.
            let _ = thread.join();
        }
    }
}

/// The TLS side of [`Collector::start_tls`].
fn acceptor() -> TlsAcceptor {
    let certificate = CertificateDer::from_pem_slice(CERT_PEM).expect("the test certificate");
    let key = PrivateKeyDer::from_pem_slice(KEY_PEM).expect("the test key");
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("the default protocol versions")
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .expect("the test certificate fits its key");
    TlsAcceptor::from(Arc::new(config))
}

/// A plain or a TLS connection.
trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// The listener, which counts connections, refuses them and speaks TLS.
struct Gate {
    listener: TcpListener,
    tls: Option<TlsAcceptor>,
    shared: Arc<Shared>,
}

impl Gate {
    /// The connection to serve, or `None` when it is refused or fails.
    async fn admit(&self, stream: TcpStream) -> Option<Box<dyn Stream>> {
        let _ = self.shared.connections.fetch_add(1, Ordering::SeqCst);
        if self.shared.behavior() == Behavior::Refuse {
            return None;
        }
        match &self.tls {
            Some(tls) => {
                let secured = tls.accept(stream).await.ok()?;
                Some(Box::new(secured))
            }
            None => Some(Box::new(stream)),
        }
    }
}

impl axum::serve::Listener for Gate {
    type Io = Box<dyn Stream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            if let Ok((stream, address)) = self.listener.accept().await
                && let Some(admitted) = self.admit(stream).await
            {
                return (admitted, address);
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

/// Serves on the current thread until `stopped` resolves.
fn serve(
    listener: StdListener,
    tls: Option<TlsAcceptor>,
    shared: Arc<Shared>,
    stopped: oneshot::Receiver<()>,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the collector's runtime");
    runtime.block_on(async move {
        let gate = Gate {
            listener: TcpListener::from_std(listener).expect("a tokio listener"),
            tls,
            shared: Arc::clone(&shared),
        };
        let app = Router::new().fallback(receive).with_state(shared);
        tokio::select! {
            served = axum::serve(gate, app) => served.expect("the collector serves"),
            _ = stopped => {}
        }
    });
}

/// Keeps one request and answers it as the behavior says.
async fn receive(State(shared): State<Arc<Shared>>, request: Request<Body>) -> Response {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, usize::MAX)
        .await
        .expect("a complete body")
        .to_vec();
    let headers: Vec<(String, String)> = parts
        .headers
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                String::from_utf8_lossy(value.as_bytes()).into_owned(),
            )
        })
        .collect();
    let gzip = parts
        .headers
        .get(header::CONTENT_ENCODING)
        .is_some_and(|value| value == "gzip");
    let body = if gzip {
        let mut plain = Vec::new();
        let _ = flate2::read::GzDecoder::new(body.as_slice())
            .read_to_end(&mut plain)
            .expect("a gzip body");
        plain
    } else {
        body
    };
    shared
        .requests
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(ReceivedRequest {
            path: parts.uri.path().to_owned(),
            headers,
            body,
        });
    match shared.behavior() {
        Behavior::Hang => std::future::pending().await,
        Behavior::Unavailable => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        Behavior::Accept | Behavior::Refuse => (
            [(header::CONTENT_TYPE, "application/x-protobuf")],
            Vec::new(),
        )
            .into_response(),
    }
}

/// `bytes` in lower-case hexadecimal.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        // Writing into a `String` never fails.
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// An attribute value as text.
fn text(value: &AnyValue) -> String {
    match &value.value {
        Some(any_value::Value::StringValue(text)) => text.clone(),
        Some(any_value::Value::IntValue(number)) => number.to_string(),
        Some(any_value::Value::DoubleValue(number)) => number.to_string(),
        Some(any_value::Value::BoolValue(flag)) => flag.to_string(),
        other => format!("{other:?}"),
    }
}

/// `pairs` by key.
fn attributes(pairs: &[KeyValue]) -> Attributes {
    pairs
        .iter()
        .map(|pair| {
            let value = pair.value.as_ref().map_or_else(String::new, text);
            (pair.key.clone(), value)
        })
        .collect()
}

/// The value of a gauge or sum point.
fn number_of(point: &NumberDataPoint) -> f64 {
    match point.value {
        Some(number_data_point::Value::AsDouble(value)) => value,
        #[expect(
            clippy::cast_precision_loss,
            reason = "a test's counts are far below 2^52"
        )]
        Some(number_data_point::Value::AsInt(value)) => value as f64,
        None => 0.0,
    }
}
