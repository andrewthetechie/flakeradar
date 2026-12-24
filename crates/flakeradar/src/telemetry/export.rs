//! The exporters: how they start, what they subscribe to and how they stop.

// Rust guideline compliant 2026-07-21

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::Context as _;
use async_trait::async_trait;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Request, Response, header};
use bytes::Bytes;
use opentelemetry::logs::LoggerProvider as _;
use opentelemetry::metrics::{Meter, MeterProvider as _};
use opentelemetry::trace::{Link, SpanKind, TraceContextExt as _, TraceId, TracerProvider as _};
use opentelemetry::{Context, Key, KeyValue};
use opentelemetry_http::{HttpClient, HttpError};
use opentelemetry_otlp::{
    Compression, LogExporter, MetricExporter, Protocol, RetryPolicy, SpanExporter,
    WithExportConfig, WithHttpConfig,
};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::{OTelSdkError, OTelSdkResult};
use opentelemetry_sdk::logs::{self, BatchLogProcessor, SdkLoggerProvider};
use opentelemetry_sdk::metrics::{Instrument, PeriodicReader, SdkMeterProvider, Stream};
use opentelemetry_sdk::trace::{
    self, BatchSpanProcessor, IdGenerator as _, RandomIdGenerator, Sampler, SamplingResult,
    SdkTracerProvider, ShouldSample, SpanData, SpanProcessor,
};
use tracing::{Dispatch, Subscriber};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt as _;
use tracing_subscriber::{EnvFilter, Layer, Registry, fmt};

use super::browser::{self, BrowserSink, SinkParts};
use super::logs::LogRecords;
use super::{TelemetryHandle, allow, env_filter, layers, metrics};
use crate::settings::telemetry::{
    ExportSettings, SamplerSetting, SignalSettings, TelemetrySettings,
};

/// How long all signals together may take to send what is left at shutdown.
///
/// The process has already drained its requests by then, so this time is added
/// to the stop. Raising it risks the orchestrator's kill during shutdown.
pub const SHUTDOWN_LIMIT: Duration = Duration::from_secs(5);

/// The instrumentation scope of everything the server exports.
const SCOPE: &str = "flakeradar";

/// Why records could not be sent.
#[derive(Debug, thiserror::Error)]
#[error("the telemetry export failed: {0}")]
pub struct ExportError(pub String);

/// The running exporters of one process.
#[derive(Debug, Default)]
pub struct Telemetry {
    handle: Arc<TelemetryHandle>,
    traces: Option<SdkTracerProvider>,
    metrics: Option<SdkMeterProvider>,
    logs: Option<SdkLoggerProvider>,
}

impl Telemetry {
    /// Telemetry that exports nothing and holds no thread or connection.
    #[must_use]
    pub fn off() -> Self {
        Self::default()
    }

    /// Builds the exporters `settings` asks for. It opens no connection.
    ///
    /// # Errors
    ///
    /// Returns an error when an exporter cannot be built.
    pub fn start(settings: &TelemetrySettings) -> anyhow::Result<Self> {
        let Some(export) = &settings.export else {
            return Ok(Self::off());
        };
        // The blocking HTTP client may not be built on a thread of an async
        // runtime, so the exporters are built on one of their own.
        std::thread::scope(|scope| {
            scope
                .spawn(|| Self::build(export, settings.dashboard))
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })
    }

    fn build(export: &ExportSettings, dashboard: bool) -> anyhow::Result<Self> {
        // One id for the process, shared by its signals.
        let instance = RandomIdGenerator::default().new_trace_id().to_string();
        let resource = resource(export, &export.service_name, &instance);
        let traces = match &export.traces {
            Some(signal) => Some(tracer_provider(export, signal, resource.clone())?),
            None => None,
        };
        let metrics = match &export.metrics {
            Some(signal) => Some(meter_provider(export, signal, resource.clone())?),
            None => None,
        };
        let logs = match &export.logs {
            Some(signal) => Some(logger_provider(export, signal, resource)?),
            None => None,
        };
        let parts = match &export.traces {
            Some(signal) if dashboard => Some(SinkParts {
                spans: span_exporter(export, signal)?,
                logs: export
                    .logs
                    .as_ref()
                    .map(|signal| log_exporter(export, signal))
                    .transpose()?,
                resource: self::resource(export, "flakeradar-dashboard", &instance),
                span_batch: export.span_batch,
                log_batch: export.log_batch,
            }),
            _ => None,
        };
        let handle = TelemetryHandle {
            browser: browser::sink(parts)?,
            meter: metrics.as_ref().map(|provider| provider.meter(SCOPE)),
        };
        Ok(Self {
            handle: Arc::new(handle),
            traces,
            metrics,
            logs,
        })
    }

    /// The subscriber: stdout filtered by `filter`, plus the export layers.
    #[must_use]
    pub fn dispatch<W>(&self, filter: EnvFilter, writer: W) -> Dispatch
    where
        W: for<'a> MakeWriter<'a> + Send + Sync + 'static,
    {
        // `EnvFilter` is not `Clone`; its text form is the same filter.
        let exported = EnvFilter::new(filter.to_string());
        let stdout = fmt::layer()
            .with_ansi(false)
            .with_writer(writer)
            .with_filter(layers::stdout_filter(filter));
        self.compose(stdout, exported)
    }

    /// `stdout` plus one layer for each signal that is exported.
    fn compose<L>(&self, stdout: L, log_filter: EnvFilter) -> Dispatch
    where
        L: Layer<Registry> + Send + Sync + 'static,
    {
        let subscriber = Registry::default().with(stdout);
        // A signal that is off adds its layer as `None`, which takes every
        // span. With all of them off, spans that stdout hides must not exist.
        if self.traces.is_none() && self.logs.is_none() && self.meter().is_none() {
            return Dispatch::new(subscriber);
        }
        let subscriber = subscriber.with(self.traces.as_ref().map(traced));
        let subscriber = subscriber.with(self.logs.as_ref().map(|provider| {
            LogRecords::new(provider.logger(SCOPE)).with_filter(layers::log_filter(log_filter))
        }));
        let measured = self
            .meter()
            .map(|meter| metrics::layer(meter).with_filter(layers::metrics_filter()));
        Dispatch::new(subscriber.with(measured))
    }

    /// What request handlers may reach.
    #[must_use]
    pub fn handle(&self) -> Arc<TelemetryHandle> {
        Arc::clone(&self.handle)
    }

    /// The meter new instruments come from; `None` when metrics are off.
    #[must_use]
    pub fn meter(&self) -> Option<Meter> {
        self.handle.meter.clone()
    }

    /// Where checked dashboard records go; `None` when they are dropped.
    #[must_use]
    pub fn browser_sink(&self) -> Option<Arc<dyn BrowserSink>> {
        self.handle.browser.clone()
    }

    /// Sends what is queued. It blocks, so it must not run on an async worker.
    ///
    /// # Errors
    ///
    /// Returns [`ExportError`] when the collector did not take the records.
    pub fn flush(&self) -> Result<(), ExportError> {
        let results = [
            self.traces.as_ref().map(SdkTracerProvider::force_flush),
            self.metrics.as_ref().map(SdkMeterProvider::force_flush),
            self.logs.as_ref().map(SdkLoggerProvider::force_flush),
        ];
        for result in results.into_iter().flatten() {
            result.map_err(|error| ExportError(error.to_string()))?;
        }
        self.handle
            .browser
            .as_ref()
            .map_or(Ok(()), |sink| sink.flush())
    }

    /// Sends what is queued and stops the exporters, within `limit`.
    ///
    /// The signals stop side by side. One that has not finished within `limit`
    /// is left behind, and its records are lost when the process exits.
    pub async fn shutdown(self, limit: Duration) {
        let mut stops: Vec<Box<dyn FnOnce() + Send>> = Vec::new();
        // The SDK reports a failed last export on stdout itself.
        if let Some(provider) = self.traces {
            stops.push(Box::new(move || {
                drop(provider.shutdown_with_timeout(limit));
            }));
        }
        if let Some(provider) = self.metrics {
            stops.push(Box::new(move || {
                drop(provider.shutdown_with_timeout(limit));
            }));
        }
        if let Some(provider) = self.logs {
            stops.push(Box::new(move || {
                drop(provider.shutdown_with_timeout(limit));
            }));
        }
        if let Some(sink) = self.handle.browser.clone() {
            stops.push(Box::new(move || sink.shutdown(limit)));
        }
        // Plain threads, not `spawn_blocking`: the runtime would wait for those
        // at exit, whatever the limit.
        let running: Vec<_> = stops
            .into_iter()
            .map(|stop| {
                let (done, finished) = tokio::sync::oneshot::channel::<()>();
                drop(std::thread::spawn(move || {
                    stop();
                    drop(done);
                }));
                finished
            })
            .collect();
        let _ = tokio::time::timeout(limit, async {
            for finished in running {
                // The sender is dropped, never sent on.
                let _ = finished.await;
            }
        })
        .await;
    }
}

/// Makes `telemetry` the process-wide subscriber, with stdout filtered by
/// `RUST_LOG`.
///
/// A subscriber that is already installed is left in place.
// Process-wide state a test cannot install twice or observe from another thread.
#[cfg_attr(coverage_nightly, coverage(off))]
pub fn install(telemetry: &Telemetry) {
    let stdout = fmt::layer().with_filter(layers::stdout_filter(env_filter()));
    let _ = telemetry.compose(stdout, env_filter()).try_init();
}

/// The layer that turns the traced spans into exported ones.
fn traced<S>(provider: &SdkTracerProvider) -> impl Layer<S> + use<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    tracing_opentelemetry::layer()
        .with_tracer(provider.tracer(SCOPE))
        .with_location(false)
        .with_threads(false)
        .with_tracked_inactivity(false)
        .with_target(false)
        .with_level(false)
        .with_filter(layers::trace_filter())
}

/// The resource of one service. The operator's attributes cannot replace the
/// version or the instance id.
fn resource(export: &ExportSettings, service_name: &str, instance: &str) -> Resource {
    let added = export
        .resource
        .iter()
        .filter(|(key, _)| key != "service.name")
        .map(|(key, value)| KeyValue::new(key.clone(), value.clone()));
    Resource::builder()
        .with_attributes(added)
        .with_service_name(service_name.to_owned())
        .with_attributes([
            KeyValue::new("service.version", env!("CARGO_PKG_VERSION")),
            KeyValue::new("service.instance.id", instance.to_owned()),
        ])
        .build()
}

/// The HTTP client of one signal.
///
/// The exporter reads header variables itself and lets them win over the ones it
/// is given, so this client removes them and sets the checked ones.
struct Sender {
    client: reqwest::blocking::Client,
    headers: HeaderMap,
}

impl std::fmt::Debug for Sender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sender").finish_non_exhaustive()
    }
}

impl Sender {
    /// The exporter's own content headers and the checked ones, nothing else.
    fn checked(&self, given: &HeaderMap) -> HeaderMap {
        let own = [
            header::CONTENT_TYPE,
            header::CONTENT_ENCODING,
            header::USER_AGENT,
        ];
        let mut headers = HeaderMap::new();
        for name in own {
            if let Some(value) = given.get(&name) {
                let _ = headers.insert(name, value.clone());
            }
        }
        headers.extend(self.headers.clone());
        headers
    }
}

#[async_trait]
impl HttpClient for Sender {
    // Keep branches out of this body: rustc can give an `async_trait` body branch
    // mappings with no code region, and `llvm-cov export -format=lcov` segfaults
    // on such a function (seen with nightly-2026-10-25).
    async fn send_bytes(&self, mut request: Request<Bytes>) -> Result<Response<Bytes>, HttpError> {
        *request.headers_mut() = self.checked(request.headers());
        self.client.send_bytes(request).await
    }
}

fn sender(signal: &SignalSettings) -> anyhow::Result<Sender> {
    // A redirect would carry the login header to another address.
    let mut client = reqwest::blocking::Client::builder()
        .timeout(signal.timeout)
        .redirect(reqwest::redirect::Policy::none());
    if let Some(pem) = &signal.ca_pem {
        let certificates = reqwest::Certificate::from_pem_bundle(pem)
            .context("reading the collector's certificate authority")?;
        client = client.tls_certs_merge(certificates);
    }
    let mut headers = HeaderMap::new();
    for (name, value) in &signal.headers {
        let name = HeaderName::from_bytes(name.as_bytes()).context("a header name")?;
        let mut value = HeaderValue::from_str(value.expose()).context("a header value")?;
        value.set_sensitive(true);
        let _ = headers.append(name, value);
    }
    Ok(Sender {
        client: client
            .build()
            .context("building the HTTP client of the export")?,
        headers,
    })
}

/// Sets everything of one signal on its exporter, so no variable is left for the
/// exporter to read.
fn configured<B>(builder: B, export: &ExportSettings, signal: &SignalSettings) -> anyhow::Result<B>
where
    B: WithExportConfig + WithHttpConfig,
{
    let mut builder = builder
        .with_protocol(Protocol::HttpBinary)
        .with_endpoint(signal.endpoint.as_str())
        .with_timeout(signal.timeout)
        .with_http_client(sender(signal)?);
    if signal.gzip {
        builder = builder.with_compression(Compression::Gzip);
    }
    if !export.retry {
        builder = builder.with_retry_policy(RetryPolicy::disabled());
    }
    Ok(builder)
}

fn span_exporter(export: &ExportSettings, signal: &SignalSettings) -> anyhow::Result<SpanExporter> {
    configured(SpanExporter::builder().with_http(), export, signal)?
        .build()
        .context("building the trace exporter")
}

fn log_exporter(export: &ExportSettings, signal: &SignalSettings) -> anyhow::Result<LogExporter> {
    configured(LogExporter::builder().with_http(), export, signal)?
        .build()
        .context("building the log exporter")
}

/// Admission to one span queue, until the batch leaves the exporter.
///
/// The SDK batch queue drops a span silently when its channel is full. This
/// counter reserves one place for each accepted span until its exported batch
/// finishes, so a full queue is refused here and counted in
/// `flakeradar.queue.dropped`; the SDK channel never receives more spans than
/// its own limit.
#[derive(Debug)]
struct SpanQueue {
    limit: usize,
    in_system: AtomicUsize,
    warned: AtomicBool,
    name: metrics::DroppedQueue,
}

impl SpanQueue {
    fn new(limit: usize, name: metrics::DroppedQueue) -> Self {
        Self {
            limit,
            in_system: AtomicUsize::new(0),
            warned: AtomicBool::new(false),
            name,
        }
    }

    /// Reserves a place for one span, or answers `false` when the queue is full.
    fn admit(&self) -> bool {
        self.in_system
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                (current < self.limit).then_some(current + 1)
            })
            .is_ok()
    }

    /// Releases the places of `count` spans whose batch left the exporter.
    fn release(&self, count: usize) {
        self.in_system.fetch_sub(count, Ordering::AcqRel);
    }

    /// Counts one span dropped because the queue is full.
    fn drop_span(&self) {
        metrics::dropped(self.name);
        if !self.warned.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                name: "BatchSpanProcessor.SpanDroppingStarted",
                target: "opentelemetry_sdk",
                name = "BatchSpanProcessor.SpanDroppingStarted",
                message = "BatchSpanProcessor dropped a Span due to queue full. No further log will be emitted for further drops until Shutdown.",
            );
        }
    }
}

/// Holds the queue places of one batch until it leaves the exporter.
#[derive(Debug)]
struct AdmissionGuard {
    queue: Arc<SpanQueue>,
    count: usize,
}

impl Drop for AdmissionGuard {
    fn drop(&mut self) {
        self.queue.release(self.count);
    }
}

/// The last step before the wire: only what the allow-list names is sent.
#[derive(Debug)]
struct Listed {
    exporter: SpanExporter,
    queue: Arc<SpanQueue>,
}

impl trace::SpanExporter for Listed {
    async fn export(&self, batch: Vec<SpanData>) -> OTelSdkResult {
        let _guard = AdmissionGuard {
            queue: Arc::clone(&self.queue),
            count: batch.len(),
        };
        let listed: Vec<SpanData> = batch.into_iter().filter_map(allow::filter_span).collect();
        if listed.is_empty() {
            return Ok(());
        }
        self.exporter.export(listed).await
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.exporter.shutdown_with_timeout(timeout)
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.exporter.set_resource(resource);
    }
}

/// One span queue with admission counted before the SDK enqueue.
#[derive(Debug)]
struct AdmittedSpans {
    inner: BatchSpanProcessor,
    queue: Arc<SpanQueue>,
}

impl SpanProcessor for AdmittedSpans {
    fn on_start(&self, span: &mut trace::Span, cx: &Context) {
        self.inner.on_start(span, cx);
    }

    fn on_end(&self, span: SpanData) {
        if self.queue.admit() {
            self.inner.on_end(span);
        } else {
            self.queue.drop_span();
        }
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.inner.force_flush()
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.inner.shutdown_with_timeout(timeout)
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.inner.set_resource(resource);
    }
}

/// The two span queues: SeaORM statements in their own, so they cannot push out
/// a request, Report or background span when a collector is slow.
#[derive(Debug)]
struct SplitSpans {
    main: AdmittedSpans,
    statements: AdmittedSpans,
}

/// Joins the two results of a processor call into one answer.
fn combine(first: OTelSdkResult, second: OTelSdkResult) -> OTelSdkResult {
    match (first, second) {
        (Ok(()), Ok(())) => Ok(()),
        (first, second) => Err(OTelSdkError::InternalFailure(format!(
            "a span processor failed: {first:?}, {second:?}"
        ))),
    }
}

/// Turns a joined worker result into its answer without panicking.
fn joined(result: Result<OTelSdkResult, Box<dyn std::any::Any + Send>>) -> OTelSdkResult {
    match result {
        Ok(answer) => answer,
        Err(_) => Err(OTelSdkError::InternalFailure(
            "a span processor panicked".to_owned(),
        )),
    }
}

impl SpanProcessor for SplitSpans {
    fn on_start(&self, span: &mut trace::Span, cx: &Context) {
        self.main.on_start(span, cx);
        self.statements.on_start(span, cx);
    }

    fn on_end(&self, span: SpanData) {
        if span.name.starts_with("sea_orm.") {
            self.statements.on_end(span);
        } else {
            self.main.on_end(span);
        }
    }

    fn force_flush(&self) -> OTelSdkResult {
        let (first, second) = std::thread::scope(|scope| {
            let first = scope.spawn(|| self.main.force_flush());
            let second = scope.spawn(|| self.statements.force_flush());
            (joined(first.join()), joined(second.join()))
        });
        combine(first, second)
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        let (first, second) = std::thread::scope(|scope| {
            let first = scope.spawn(|| self.main.shutdown_with_timeout(timeout));
            let second = scope.spawn(|| self.statements.shutdown_with_timeout(timeout));
            (joined(first.join()), joined(second.join()))
        });
        combine(first, second)
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.main.set_resource(resource);
        self.statements.set_resource(resource);
    }
}

/// The operator's sampler, which decides without a client's sampled flag.
///
/// A remote parent keeps its trace id and counts as no parent for the decision.
#[derive(Debug, Clone)]
struct OwnDecision(Sampler);

impl From<SamplerSetting> for OwnDecision {
    fn from(setting: SamplerSetting) -> Self {
        let parent_based = |root: Sampler| Sampler::ParentBased(Box::new(root));
        Self(match setting {
            SamplerSetting::AlwaysOn => Sampler::AlwaysOn,
            SamplerSetting::AlwaysOff => Sampler::AlwaysOff,
            SamplerSetting::Ratio(ratio) => Sampler::TraceIdRatioBased(ratio),
            SamplerSetting::ParentAlwaysOn => parent_based(Sampler::AlwaysOn),
            SamplerSetting::ParentAlwaysOff => parent_based(Sampler::AlwaysOff),
            SamplerSetting::ParentRatio(ratio) => parent_based(Sampler::TraceIdRatioBased(ratio)),
        })
    }
}

impl ShouldSample for OwnDecision {
    fn should_sample(
        &self,
        parent_context: Option<&Context>,
        trace_id: TraceId,
        name: &str,
        span_kind: &SpanKind,
        attributes: &[KeyValue],
        links: &[Link],
    ) -> SamplingResult {
        let local = parent_context.filter(|context| !context.span().span_context().is_remote());
        self.0
            .should_sample(local, trace_id, name, span_kind, attributes, links)
    }
}

/// One batch processor of `export`, with its own exporter and queue.
fn span_processor(
    export: &ExportSettings,
    signal: &SignalSettings,
    label: metrics::DroppedQueue,
) -> anyhow::Result<AdmittedSpans> {
    let limits = export.span_batch;
    let batch = trace::BatchConfigBuilder::default()
        .with_max_queue_size(limits.max_queue)
        .with_max_export_batch_size(limits.max_batch)
        .with_scheduled_delay(limits.delay)
        .build();
    let queue = Arc::new(SpanQueue::new(limits.max_queue, label));
    let listed = Listed {
        exporter: span_exporter(export, signal)?,
        queue: Arc::clone(&queue),
    };
    let inner = BatchSpanProcessor::builder(listed)
        .with_batch_config(batch)
        .build();
    Ok(AdmittedSpans { inner, queue })
}

fn tracer_provider(
    export: &ExportSettings,
    signal: &SignalSettings,
    resource: Resource,
) -> anyhow::Result<SdkTracerProvider> {
    let processor = SplitSpans {
        main: span_processor(export, signal, metrics::DroppedQueue::Spans)?,
        statements: span_processor(export, signal, metrics::DroppedQueue::StatementSpans)?,
    };
    Ok(SdkTracerProvider::builder()
        .with_resource(resource)
        .with_sampler(OwnDecision::from(export.sampler))
        .with_span_processor(processor)
        .build())
}

fn meter_provider(
    export: &ExportSettings,
    signal: &SignalSettings,
    resource: Resource,
) -> anyhow::Result<SdkMeterProvider> {
    let exporter = configured(MetricExporter::builder().with_http(), export, signal)?
        .build()
        .context("building the metric exporter")?;
    let reader = PeriodicReader::builder(exporter)
        .with_interval(export.metric_interval)
        .build();
    Ok(SdkMeterProvider::builder()
        .with_resource(resource)
        .with_reader(reader)
        .with_view(listed_labels)
        .build())
}

/// The metric side of the allow-list: an instrument keeps only its own labels.
fn listed_labels(instrument: &Instrument) -> Option<Stream> {
    let labels = allow::metric_labels(instrument.name());
    Stream::builder()
        .with_allowed_attribute_keys(labels.iter().copied().map(Key::from_static_str))
        .build()
        .ok()
}

fn logger_provider(
    export: &ExportSettings,
    signal: &SignalSettings,
    resource: Resource,
) -> anyhow::Result<SdkLoggerProvider> {
    let limits = export.log_batch;
    let batch = logs::BatchConfigBuilder::default()
        .with_max_queue_size(limits.max_queue)
        .with_max_export_batch_size(limits.max_batch)
        .with_scheduled_delay(limits.delay)
        .build();
    let processor = BatchLogProcessor::builder(log_exporter(export, signal)?)
        .with_batch_config(batch)
        .build();
    Ok(SdkLoggerProvider::builder()
        .with_resource(resource)
        .with_log_processor(processor)
        .build())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use axum::http::Request;
    use bytes::Bytes;
    use opentelemetry::Context;
    use opentelemetry::metrics::MeterProvider as _;
    use opentelemetry::trace::{
        SpanContext, SpanId, SpanKind, TraceContextExt as _, TraceFlags, TraceId, TraceState,
    };
    use opentelemetry_http::HttpClient as _;
    use opentelemetry_sdk::metrics::SdkMeterProvider;
    use opentelemetry_sdk::trace::SpanData;
    use opentelemetry_sdk::trace::{SamplingDecision, ShouldSample as _, SpanExporter as _};
    use tracing_subscriber::EnvFilter;

    use super::{
        ExportError, Listed, OwnDecision, SHUTDOWN_LIMIT, Telemetry, sender, span_exporter,
    };
    use crate::settings::Secret;
    use crate::settings::telemetry::{
        BatchSettings, ExportSettings, SamplerSetting, SignalSettings, TelemetrySettings,
    };
    use crate::telemetry::TelemetryHandle;
    use crate::telemetry::browser::{BrowserError, BrowserSink};

    /// A writer over a shared buffer.
    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// What one line at each of two levels writes through `telemetry`.
    fn stdout_of(telemetry: &Telemetry) -> String {
        let mut sink = Sink::default();
        let writer = sink.clone();
        let dispatch = telemetry.dispatch(EnvFilter::new("info"), move || writer.clone());
        tracing::dispatcher::with_default(&dispatch, || {
            tracing::info!(name: "test.shown", "shown line");
            tracing::debug!(name: "test.hidden", "hidden line");
        });
        std::io::Write::flush(&mut sink).expect("the test sink flushes");
        let bytes = sink.0.lock().expect("the sink").clone();
        String::from_utf8(bytes).expect("UTF-8")
    }

    fn assert_stdout_follows_the_filter(telemetry: &Telemetry) {
        let text = stdout_of(telemetry);
        assert!(text.contains("shown line"), "{text}");
        assert!(!text.contains("hidden line"), "{text}");
    }

    fn export_settings() -> TelemetrySettings {
        let batch = BatchSettings {
            max_queue: 8,
            max_batch: 4,
            delay: Duration::from_secs(1),
        };
        TelemetrySettings {
            export: Some(Box::new(ExportSettings {
                traces: None,
                metrics: None,
                logs: None,
                resource: Vec::new(),
                service_name: "flakeradar".to_owned(),
                sampler: SamplerSetting::ParentAlwaysOn,
                span_batch: batch,
                log_batch: batch,
                metric_interval: Duration::from_secs(60),
                retry: true,
            })),
            ..TelemetrySettings::default()
        }
    }

    /// The decision of `setting` for a span under a parent with `flags`.
    fn decision(setting: SamplerSetting, remote: bool, sampled: bool) -> SamplingDecision {
        let flags = if sampled {
            TraceFlags::SAMPLED
        } else {
            TraceFlags::default()
        };
        let parent = Context::new().with_remote_span_context(SpanContext::new(
            TraceId::from(7_u128),
            SpanId::from(9_u64),
            flags,
            remote,
            TraceState::default(),
        ));
        OwnDecision::from(setting)
            .should_sample(
                Some(&parent),
                TraceId::from(7_u128),
                "span",
                &SpanKind::Internal,
                &[],
                &[],
            )
            .decision
    }

    #[test]
    fn a_remote_parent_never_decides_and_a_local_one_does() {
        use SamplingDecision::{Drop, RecordAndSample};
        let never = SamplerSetting::ParentRatio(0.0);
        assert_eq!(decision(never, true, true), Drop);
        assert_eq!(
            decision(SamplerSetting::ParentAlwaysOn, true, false),
            RecordAndSample
        );
        assert_eq!(decision(never, false, true), RecordAndSample);
        assert_eq!(decision(SamplerSetting::ParentAlwaysOn, false, false), Drop);
        assert_eq!(decision(SamplerSetting::AlwaysOff, false, true), Drop);
        assert_eq!(
            decision(SamplerSetting::AlwaysOn, false, false),
            RecordAndSample
        );
        assert_eq!(
            decision(SamplerSetting::Ratio(1.0), true, false),
            RecordAndSample
        );
        assert_eq!(decision(SamplerSetting::ParentAlwaysOff, true, true), Drop);
    }

    /// The exporter reads header variables itself and hands them over with the
    /// request; only the checked headers may leave.
    #[tokio::test]
    async fn the_client_sends_only_the_checked_headers() {
        let collector = flakeradar_test_support::Collector::start();
        let url = format!("{}/v1/traces", collector.url());
        let signal = SignalSettings {
            endpoint: url.parse().expect("a URL"),
            headers: vec![("x-own".to_owned(), Secret::new("checked"))],
            timeout: Duration::from_secs(10),
            gzip: false,
            ca_pem: None,
        };
        let request = Request::post(&url)
            .header("content-type", "application/x-protobuf")
            .header("x-from-the-environment", "unchecked")
            .body(Bytes::new())
            .expect("a request");
        // The blocking client is built and used off the runtime.
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let sender = sender(&signal).expect("a client");
                    assert_eq!(format!("{sender:?}"), "Sender { .. }");
                    futures_util::FutureExt::now_or_never(sender.send_bytes(request))
                        .expect("a blocking client finishes at once")
                        .expect("the collector answers");
                })
                .join()
                .expect("the request is sent");
        });
        let requests = collector.requests();
        let names: Vec<&str> = requests[0]
            .headers
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert!(names.contains(&"x-own"), "{names:?}");
        assert!(names.contains(&"content-type"), "{names:?}");
        assert!(!names.contains(&"x-from-the-environment"), "{names:?}");
    }

    #[test]
    fn a_panicked_processor_thread_becomes_an_internal_failure() {
        let panicked = std::thread::spawn(|| -> opentelemetry_sdk::error::OTelSdkResult {
            panic!("the test span processor panicked");
        })
        .join();
        let error = super::joined(panicked).expect_err("the panic is an SDK failure");
        match error {
            opentelemetry_sdk::error::OTelSdkError::InternalFailure(reason) => {
                assert_eq!(reason, "a span processor panicked");
            }
            other => panic!("unexpected SDK error: {other:?}"),
        }
    }

    #[tokio::test]
    async fn telemetry_with_nothing_built_only_writes_stdout_by_the_filter() {
        for settings in [TelemetrySettings::default(), export_settings()] {
            let telemetry = Telemetry::start(&settings).expect("it starts");
            assert_stdout_follows_the_filter(&telemetry);
            assert!(telemetry.meter().is_none());
            assert!(telemetry.browser_sink().is_none());
            assert!(telemetry.handle().meter.is_none());
            telemetry.flush().expect("nothing to send");
            telemetry.shutdown(SHUTDOWN_LIMIT).await;
        }
    }

    /// Counts the calls that reach the dashboard's sink.
    #[derive(Debug, Default)]
    struct Calls(Mutex<Vec<&'static str>>);

    impl BrowserSink for Calls {
        fn send(&self, _spans: Vec<SpanData>, _errors: Vec<BrowserError>) {
            self.0.lock().expect("the calls").push("send");
        }

        fn flush(&self) -> Result<(), ExportError> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push("flush");
            Err(ExportError("refused".to_owned()))
        }

        fn shutdown(&self, _limit: Duration) {
            self.0.lock().expect("the calls").push("shutdown");
        }
    }

    #[tokio::test]
    async fn flush_and_shutdown_reach_the_dashboards_sink_and_a_meter_keeps_stdout() {
        let calls = Arc::new(Calls::default());
        let provider = SdkMeterProvider::builder().build();
        let telemetry = Telemetry {
            handle: Arc::new(TelemetryHandle {
                browser: Some(Arc::clone(&calls) as Arc<dyn BrowserSink>),
                meter: Some(provider.meter("test")),
            }),
            ..Telemetry::off()
        };
        assert_stdout_follows_the_filter(&telemetry);
        // What handlers are given reaches the sink.
        let sink = telemetry.browser_sink().expect("the sink");
        sink.send(Vec::new(), Vec::new());
        let refused = telemetry.flush().expect_err("the sink refused");
        assert_eq!(refused.to_string(), "the telemetry export failed: refused");
        telemetry.shutdown(SHUTDOWN_LIMIT).await;
        assert_eq!(
            *calls.0.lock().expect("the calls"),
            ["send", "flush", "shutdown"]
        );
    }

    #[test]
    fn an_empty_span_batch_is_not_sent_to_the_collector() {
        let collector = flakeradar_test_support::Collector::start();
        let mut settings = export_settings();
        let export = settings.export.as_mut().expect("export settings");
        let endpoint = format!("{}/v1/traces", collector.url());
        export.traces = Some(SignalSettings {
            endpoint: endpoint.parse().expect("a URL"),
            headers: Vec::new(),
            timeout: Duration::from_secs(10),
            gzip: false,
            ca_pem: None,
        });
        export.retry = false;
        let signal = export.traces.as_ref().expect("traces");
        let listed = Listed {
            exporter: span_exporter(export, signal).expect("the exporter builds"),
            queue: Arc::new(super::SpanQueue::new(
                8,
                super::metrics::DroppedQueue::Spans,
            )),
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        runtime
            .block_on(listed.export(Vec::new()))
            .expect("an empty batch succeeds");
        assert!(
            collector.requests().is_empty(),
            "an empty batch makes no request"
        );
    }
}
