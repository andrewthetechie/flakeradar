# OpenTelemetry

FlakeRadar can send data to an OpenTelemetry collector that you run. It uses
OTLP, the OpenTelemetry protocol, over HTTP. Without an endpoint, FlakeRadar
sends nothing and opens no connection.

Repo and Project names are part of the data. So is a Tracker name, as the
label of one metric. The Scopes of FlakeRadar do not apply in your monitoring
system. Anyone who can read the data there can read those names. Read
[What leaves the server](#what-leaves-the-server) before you turn the export
on.

## Export of traces, metrics and logs

### Turn on the export

Set the address of your collector, then restart the server:

```bash
OTEL_EXPORTER_OTLP_ENDPOINT=http://collector:4318
```

The server must be able to reach the address. In a container, `127.0.0.1` is
the container itself. [A sample collector](#a-sample-collector) shows a setup
for Docker Compose and for the binary.

FlakeRadar adds `/v1/traces`, `/v1/metrics` and `/v1/logs` to that address.
Only `flakeradar serve` exports. The `healthcheck`, `admin` and `tracker`
commands do not.

FlakeRadar reads these variables from the environment and from `.env`. It reads
no other `OTEL_` variable. An empty value counts as unset. When the export is
on, FlakeRadar logs a warning for each other `OTEL_` variable that is set, and a
value that it cannot use stops the start. The error names the variable. When the
export is off, there is no warning.

| Variable | Meaning |
|---|---|
| `OTEL_EXPORTER_OTLP_ENDPOINT` | Starts the export of all signals. |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, `..._METRICS_ENDPOINT`, `..._LOGS_ENDPOINT` | Starts the export of one signal, or gives it another address. FlakeRadar adds no path to this address. |
| `OTEL_SDK_DISABLED` | `true` turns all export off. |
| `OTEL_TRACES_EXPORTER`, `OTEL_METRICS_EXPORTER`, `OTEL_LOGS_EXPORTER` | `otlp` (default) or `none`. |
| `OTEL_EXPORTER_OTLP_PROTOCOL` | Only `http/protobuf`. |
| `OTEL_EXPORTER_OTLP_HEADERS` | Headers for each request, as `name=value,name=value`, with percent-encoded values. Use it for a login header. FlakeRadar never logs the values. |
| `OTEL_EXPORTER_OTLP_TIMEOUT` | Milliseconds for one export. The default is `10000`. |
| `OTEL_EXPORTER_OTLP_COMPRESSION` | `none` (default) or `gzip`. |
| `OTEL_EXPORTER_OTLP_CERTIFICATE` | A PEM file with a private certificate authority to trust. |
| `OTEL_TRACES_SAMPLER`, `OTEL_TRACES_SAMPLER_ARG` | The standard samplers. The default is `parentbased_always_on`. |
| `OTEL_SERVICE_NAME` | The default is `flakeradar`. |
| `OTEL_RESOURCE_ATTRIBUTES` | More attributes of the service, such as `deployment.environment=production`. |
| `OTEL_BSP_SCHEDULE_DELAY`, `OTEL_BSP_MAX_QUEUE_SIZE`, `OTEL_BSP_MAX_EXPORT_BATCH_SIZE` | The queue of spans. A queue holds at most `65536` records. |
| `OTEL_BLRP_SCHEDULE_DELAY`, `OTEL_BLRP_MAX_QUEUE_SIZE`, `OTEL_BLRP_MAX_EXPORT_BATCH_SIZE` | The queue of log records, with the same limit. |
| `OTEL_METRIC_EXPORT_INTERVAL` | Milliseconds between two metric exports, at least `1000`. The default is `60000`. |

The `PROTOCOL`, `HEADERS`, `TIMEOUT`, `COMPRESSION` and `CERTIFICATE` variables
also have a form for one signal, such as `OTEL_EXPORTER_OTLP_TRACES_HEADERS`.
The form for one signal replaces the general one.

One case is different. `OTEL_EXPORTER_OTLP_COMPRESSION=gzip` in the environment
also compresses a signal that only `.env` sets to `none`. To prevent this, set
the variable of that signal in the environment too.

Each process adds `service.version`, the FlakeRadar version, and a random
`service.instance.id`. The instance ID tells replicas apart.

The server uses the standard proxy variables, such as `HTTPS_PROXY`, for the
export. It does not follow a redirect from the collector.

### A sample collector

[`samples/otel/collector.yaml`](../samples/otel/collector.yaml) is a minimal
configuration of the OpenTelemetry Collector. It prints each span, metric and
log record that it receives. Replace its `debug` exporter with the exporter of
your monitoring system.

With Docker Compose,
[`samples/otel/docker-compose.yml`](../samples/otel/docker-compose.yml) adds the
collector as the `collector` service. It also sets
`OTEL_EXPORTER_OTLP_ENDPOINT=http://collector:4318` for FlakeRadar, over the
value in `.env`. Run this command from the root of the repository:

```bash
docker compose -f docker-compose.yml -f samples/otel/docker-compose.yml up -d
```

To read what the collector receives, run this command:

```bash
docker compose -f docker-compose.yml -f samples/otel/docker-compose.yml logs -f collector
```

For a FlakeRadar binary on the host, start the collector with this command:

```bash
docker run --rm -p 127.0.0.1:4318:4318 \
  -v "$PWD/samples/otel/collector.yaml:/etc/otelcol/config.yaml:ro" \
  otel/opentelemetry-collector:0.167.0
```

Then start FlakeRadar with `OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318`.

### Traces of requests

Each API and MCP request is one span, named by its method and route, such as
`GET /api/tests/{test_id}/history`. An unknown path has only the method. A
method that is not a standard one has the name `HTTP`. The time includes
authentication. The span leaves out `url.path`: a path can name a Repo before
the access check. It reports `url.scheme` as `http`, the scheme of the direct
connection: FlakeRadar serves plain HTTP behind its proxy and never trusts
`Forwarded` or `X-Forwarded-Proto`.

These requests have no span:

- health checks
- `/metrics`
- the files of the dashboard
- the endpoint for dashboard telemetry

A request joins the trace of the client (`traceparent`) only when FlakeRadar
knows the Caller. A request without a valid credential starts a new trace.
FlakeRadar never reads `baggage`.

The server decides which traces it keeps. It does not obey the sampled flag of a
client, so a client cannot force an export. An open dashboard tab sends requests
every 30 seconds. With many Users, keep a share of the traces:

```bash
OTEL_TRACES_SAMPLER=parentbased_traceidratio
OTEL_TRACES_SAMPLER_ARG=0.1
```

The `traceidratio` samplers decide from the trace ID. A known Caller that sends
`traceparent` chooses that ID, and so chooses whether that request is kept. This
rule keeps the two parts of one trace together. Such a Caller can also put many
requests into one trace.

A request whose handler panics has a span with no status and no error.

### Logs

The log records follow `RUST_LOG`, as stdout does. `RUST_LOG` does not change
traces. FlakeRadar exports only its log events. The events of libraries stay on
stdout. With a collector that works, the export adds no line to stdout at the
`info` level.

At `RUST_LOG=debug` or `trace`, the export library writes the address of the
collector and its error answers to stdout. Do not put a key in the address. Put
it in `OTEL_EXPORTER_OTLP_HEADERS`.

Some log records come from the handling of a request with a known Caller. Each
of them has the trace ID and span ID of that request. Records from
authentication, from start-up and from background work have no request trace.

### When the collector fails

A request never waits for an export. An unreachable collector does not stop the
start, the health checks or the uploads. Each queue has a limit. When a queue is
full, FlakeRadar drops new records and writes one warning to stdout. A
`RUST_LOG` value that hides warnings from `opentelemetry_sdk` also hides this
warning.

Start-up writes no line that says that the export is on or that the collector
answers. To check the export, look at the collector. When an export fails or a
queue is full, stdout has a line with one of these names:

| Level | Name | Meaning |
|---|---|---|
| `WARN` | `Export.Failed.Exhausted` | All retries failed. |
| `WARN` | `Export.Failed.NonRetryable` | The export failed with an error that FlakeRadar does not retry. |
| `WARN` | `Export.Failed.DeadlineExceeded` | The timeout ended before the export succeeded. |
| `ERROR` | `BatchSpanProcessor.ExportError`, `BatchLogProcessor.ExportError`, `PeriodicReader.ExportError` | One export of spans, log records or metrics is lost. |
| `WARN` | `BatchSpanProcessor.SpanDroppingStarted` | The span queue is full. |
| `WARN` | `BatchLogProcessor.LogDroppingStarted` | The log queue is full. |

The lost data of a failed export does not return.

FlakeRadar tries a failed export again. A collector that answers `503` or does
not answer can hold the export of one signal for four times the timeout. A
collector that sends `Retry-After` can add up to 30 seconds before each of the
three retries.

At a stop, FlakeRadar sends the queued records after the report processor
stops. All signals together have 5 seconds. A stop can then take more than 30
seconds, so give the process 40 seconds. See
[Stop the server](deployment.md#stop-the-server).

### What leaves the server

FlakeRadar has one list of the data that it can export. It drops each attribute
and each log field that is not on the list.

| Data | Exported |
|---|---|
| Route, method, status, MCP tool name | Yes |
| Repo and Project name | Yes, after the access check |
| Caller kind and number | Yes |
| Report number | Yes |
| Test and Job numbers | Yes, only in log records about issues |
| Repo number | Yes, only in one log record about dropped Notifications |
| CI run number | No |
| Tracker name | Yes, only as the `tracker` label of `flakeradar.tracker_failing` |
| Raw path, query string, headers, request and response bodies | No |
| Username, token name, client IP address | No |
| Test name, branch, search text | No |
| SQL text and values | No |
| Failure message, Failure details, passwords, tokens and other secrets | No |

A request span names a Repo when the request uploads to it, changes one of its
Tests or Jobs, or returns a Test, a Job or a CI run of it. A list names the Repo
only when the request asks for one Repo and the page is not empty. The summaries,
the list of Reports and the list of Repos name no Repo. A refused request names
no Repo.

A log record has the message of the event only when the message is a fixed
text. It never has the text of an error. A record of background work about a
Tracker can name the Repo path at the Tracker. A record about a webhook names
only the host of the webhook.

### Attribute and field names

A span and a log record carry only the attribute and field names in this table.
A name is present only when FlakeRadar has a value for it.
[Metrics](#metrics) lists the labels of the metrics.

| Where | Names |
|---|---|
| Resource of each signal | `service.name`, `service.version`, `service.instance.id`, `telemetry.sdk.name`, `telemetry.sdk.language`, `telemetry.sdk.version`, and the names in `OTEL_RESOURCE_ATTRIBUTES` |
| Request span | `http.request.method`, `http.route`, `http.response.status_code`, `url.scheme`, `error.type`, `mcp.tool.name`, `repo`, `project`, `caller.kind`, `caller.id` |
| Outbound `http.client` span | `http.request.method`, `http.response.status_code`, `error.type`, `peer.kind`, `server.address`, `server.port`, `url.scheme`, `url.template` |
| `report.process` span | `report.id`, `report.kind`, `report.queue_wait_seconds`, `report.outcome`, `repo`, `project` |
| Background span | `task`, `repo`, `project`, `error.type` |
| Database operation span | `db.operation.name` |
| `SeaORM` statement span | `db.system`, `db.operation` |
| Dashboard `page.load` span | `browser.ttfb_ms`, `browser.dom_ms`, `browser.fcp_ms` |
| Dashboard API call span | `http.request.method`, `http.route`, `http.response.status_code`, `error.type` |
| Server log record, identifiers and words | `repo`, `repo_id`, `report_id`, `entity`, `entity_id`, `target`, `endpoint`, `task`, `action`, `operation`, `setting`, `variables`, `slot`, `status`, `repair` |
| Server log record, counts and times | `affected`, `attempt`, `attempts`, `checked`, `closed`, `dropped`, `events`, `left`, `linked`, `millis`, `notifications`, `refused`, `seconds`, `skipped_repos`, `stopped`, `streak` |
| Dashboard error log record | `error.type`, `code.file.path`, `code.line.number`, `code.column.number` |

A log record also has a time, a severity, the event name and the module that
wrote it.

## Database, processing and background traces

### Database

A database operation is one span with a short fixed name, such as `list
tests`. Each statement that the operation runs sits under it as a `SeaORM`
span. FlakeRadar does not copy the statement text into its spans, and the
allow-list drops the database's error text, so neither leaves the process. A
statement has a span only inside another span of FlakeRadar; a query with no
parent span, such as the standby lock check, is not traced.

Statement spans have their own export queue, with the same size as the span
queue. When a collector is slow, statement spans can be dropped, but they never
push out a request, processing, background or outbound span. A Report of 40,000
Cases makes about 400 to 500 spans, most of them statement spans. For large
Reports, raise `OTEL_BSP_MAX_QUEUE_SIZE` (at most `65536`) and keep a share of
the traces with a sampler.

### Report processing

The processor starts a new trace when it claims a Report. The `report.process`
span has the Report's id, its kind, its Repo and Project, the time it waited in
the queue and its outcome: `processed`, `failed`, `requeued`, `error` or
`aborted` when the processor stopped or panicked before an outcome. Its spans
follow the steps: parse, store, rescore and finish. Each step is a named
database operation span, such as `store run`. The query that claims the Report
runs outside the trace, so an idle poll starts none.

The upload's trace context is stored on the Report in the
`reports.trace_context` column, so a Report links to its upload even when
another replica processes it. A Report whose upload trace was not sampled has
no link. A manual retry keeps the link of the original upload and does not
adopt the retry request. A poll that claims no Report starts no trace.

### Background work

Each run of the retention prune, the issue sync and the weekly digest is one
trace. Issue filing and webhook delivery run later from queues in memory, so
each of them starts its own trace and links it to the processing trace that
queued the work. A processed Report with no ready Tracker opens no filing trace.
A filing or webhook span names the Repo and Project when every piece of its work
belongs to one. A failed background root records `error.type`: the status code
of a refused delivery, `transport` when no answer arrived, or `database` when a
query failed.

### Outbound calls

Each try of an outbound call is one `http.client` span, with the method, the
status, the host and the port. An error status sets `error.type` to the status
code. A transport failure, a timeout, a cancellation, an invalid redirect or a
local request failure sets it to `transport`; a response over the size limit
sets it to `too_large`. FlakeRadar never sends `traceparent` to GitHub, a
Tracker, a webhook, the Identity provider or a metadata server.

The `peer.kind` attribute names the destination: `github`, `gitlab`, `forgejo`,
`plugin`, `webhook`, `oidc.discovery`, `oidc.jwks`, `oidc.token`,
`oidc.userinfo` or `oauth.metadata`.

A Tracker call also has `url.template`, which is a fixed path pattern for the
request. The pattern names no Repo or Project. A path that matches no pattern
has no template. A webhook span has only the host and no path or template. An
Identity provider span has the host and no path or query. A fetch of a client
metadata document has neither a destination nor a path.

The outbound spans of a Tracker retry or a webhook retry are one span for each
attempt.

## Metrics

Set the same endpoint to export traces, logs and metrics. Set only
`OTEL_EXPORTER_OTLP_METRICS_ENDPOINT` to export metrics alone, and set
`OTEL_METRICS_EXPORTER=none` to turn metrics off while the other signals keep
exporting. `OTEL_METRIC_EXPORT_INTERVAL` sets the time between two metric
exports, in milliseconds; the default is 60000.

FlakeRadar measures durations and counts from its spans. It does not record
these measurements when metric export is off. The trace sampler does not
change a metric: a span dropped from the trace still records its duration and
count.

### Measurements

These measurements are sent only over OTLP and are not in
[`/metrics`](monitoring.md#metrics).

| Metric | Type | Unit | Labels |
|---|---|---|---|
| `http.server.request.duration` | Histogram | `s` | `http.request.method`, `http.route`, `http.response.status_code`, `error.type`, `url.scheme` |
| `http.server.active_requests` | Up-down counter | `{request}` | `http.request.method` |
| `db.client.operation.duration` | Histogram | `s` | `db.operation.name` |
| `http.client.request.duration` | Histogram | `s` | `http.request.method`, `http.response.status_code`, `error.type`, `peer.kind`, `server.address`, `server.port`, `url.scheme` |
| `flakeradar.report.processing.duration` | Histogram | `s` | `report.kind`, `report.outcome` |
| `flakeradar.report.queue.wait` | Histogram | `s` | `report.kind` |
| `flakeradar.queue.dropped` | Counter | `{item}` | `queue` (`filing`, `webhook`, `spans` or `statement_spans`) |

`flakeradar.queue.dropped` counts work dropped by the in-memory filing and
webhook queues and spans dropped when either span export queue is full: `spans`
for request, Report, background and outbound spans, and `statement_spans` for
SeaORM statement spans.
`http.route` is absent for an unknown path. `url.template` and the Repo or
Project name are never metric labels. The `server.address` label of an outbound
call is a host only, never its path. The server's `url.scheme` is `http`, the
direct connection scheme; an outbound call reports the scheme of its URL.

`report.outcome` is one of `processed`, `failed`, `requeued`, `error` or
`aborted`. Background spans record `error.type`, but no background duration
metric exists, so that field is never a metric label.

`error.type` is the status code for a server 5xx response and for a client 4xx
or 5xx response. A server 4xx response has no `error.type`: the HTTP
conventions leave the span status of a server 4xx unset, so it is not an error
there. A cancelled request or one whose handler panics records its duration
with no `http.response.status_code` and no `error.type`.

The histograms use these bucket boundaries, in seconds:

- `http.server.request.duration` and `http.client.request.duration`: 0.005,
  0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1, 2.5, 5, 7.5, 10.
- `db.client.operation.duration`: 0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1,
  0.25, 0.5, 1, 2.5, 5, 10.
- `flakeradar.report.processing.duration` and `flakeradar.report.queue.wait`:
  0.1, 0.5, 1, 5, 15, 30, 60, 120, 300, 600, 1800, 3600.

The HTTP and database lists are the ones the OpenTelemetry semantic
conventions advise. The Report lists run from a fraction of a second to one
hour: processing takes seconds to minutes, and a queue backlog can hold a
Report for up to an hour.

### Operational gauges

The eight gauges of `/metrics` use one definition for both outputs. The OTLP
name is the OpenTelemetry style name; the standard translation to Prometheus
gives the `/metrics` name. FlakeRadar reads the gauges once at start-up and
then once each export interval on each replica.

| OTLP name | `/metrics` name | Unit | Label |
|---|---|---|---|
| `flakeradar.reports` | `flakeradar_reports` | `{report}` | `status` |
| `flakeradar.oldest_pending_report_age` | `flakeradar_oldest_pending_report_age_seconds` | `s` | none |
| `flakeradar.processor_leader` | `flakeradar_processor_leader` | none | none |
| `flakeradar.tests` | `flakeradar_tests` | `{test}` | `tier` |
| `flakeradar.jobs` | `flakeradar_jobs` | `{job}` | `tier` |
| `flakeradar.tracker_failing` | `flakeradar_tracker_failing` | none | `tracker` |
| `flakeradar.last_report_processed_timestamp` | `flakeradar_last_report_processed_timestamp_seconds` | `s` | none |
| `flakeradar.totp_unreadable_secrets` | `flakeradar_totp_unreadable_secrets` | `{user}` | none |

If a database read fails, that export leaves the gauges out and never repeats
an old value. A reading older than two export intervals is not sent. As with
`/metrics`, a failed read of the unreadable 2FA secret count omits only that
gauge. The first failed read logs one warning and the first successful read
after it logs one info; the database error text is never logged.

At a stop, the gauge reader is stopped within the 5-second shutdown limit before
the database pool closes, and the last export sends the last fresh reading even
when a read is waiting on a vanished database.

`flakeradar.tracker_failing` keeps the Tracker name as its `tracker` label, as
`/metrics` does. A Tracker name is often a host name, and it reaches your
monitoring system. No other metric carries a Tracker name, Repo name, Project
name, id or URL template.

Prometheus can receive these metrics over OTLP itself. See
[Metrics](monitoring.md#metrics).

## Dashboard telemetry

`FLAKERADAR_OTEL_DASHBOARD=true` turns on dashboard telemetry. It needs trace
export: without an endpoint or with `OTEL_TRACES_EXPORTER=none`, the setting has
no effect and start-up logs a warning. A value that is not a boolean stops
start-up and names the variable.

The dashboard asks `GET /api/auth/state` first. The answer has a `telemetry`
field. It is `true` only when a User is signed in and dashboard telemetry is on.
The dashboard loads its telemetry module only when the field is `true`, so the
login page sends nothing. A sign-out, an expired session or a 401 from the
endpoint stops the module and drops its queued records. A failed telemetry
request never changes the page.

### What the browser sends

The browser posts JSON to `POST /api/telemetry/browser` on this FlakeRadar
instance, never to the collector. The body has a version and a list of records:

| Field | Meaning |
|---|---|
| `v` | The format version, `1`. |
| `records` | Up to 100 records: `page_load`, `api` and `error`. |

| Record | Fields |
|---|---|
| `page_load` | `age_ms`, `duration_ms`, `ttfb_ms`, `dom_ms`, and `fcp_ms` when reported |
| `api` | `age_ms`, `trace_id`, `span_id`, `method`, route template `route`, `status` or `null` for a network error, `duration_ms` |
| `error` | `age_ms`, `error_type`, `script`, `line`, `column` |

The browser sends the records every 10 seconds when it has any, and when the
page is hidden. It never retries and it shows no error about telemetry. Each
`age_ms` is how long before the send the record happened. The server reads the
time from its clock, so a wrong browser clock changes nothing.

The dashboard creates a trace id and span id for each API call and sends the
standard `traceparent` header. The server joins its request span to that trace
for a known Caller. Calls before the login state is known are not joined.

### Checks on the server

The endpoint needs a User session and a matching `Origin`. An API token answers
`403`. The body is limited to 64 KiB, a batch to 100 records, and an age to one
hour. Each User has a limit of 12 batches at once and one more every 5
seconds, across all of that User's sessions. The process has a limit of 600
batches at once and one more every 100 milliseconds. A request over a limit
answers `429` with `Retry-After`. Every
accepted request answers `204`. When dashboard telemetry is off, the answer is
also `204` and the data is dropped, so an old tab gets no errors. The Audit log
does not record these requests.

Every value is checked on the server:

- A route template the server does not know becomes `other`.
- A script file the server does not serve becomes `other`.
- A standard JavaScript error type stays, and any other type becomes `other`.
- Unknown fields are dropped.
- A non-zero trace id, span id, standard method, status from 100 to 599, finite
  duration, and line and column within range are required. A record with a bad
  value is dropped and the other records stay.
- A record whose span id already appears earlier in the same batch is dropped.

### What reaches the collector

The dashboard's data has the resource `service.name=flakeradar-dashboard` and
uses the same collector, login header and certificate as the server's export. A
page load is a span named `page.load` with `browser.ttfb_ms`, `browser.dom_ms`
and `browser.fcp_ms`. An API call is a client span named by the method and route
template, with `http.request.method`, `http.route`, `http.response.status_code`
and `error.type` when it failed. An error is a log record with event name
`browser.error`, `error.type`, `code.file.path`, `code.line.number` and
`code.column.number`. Error records are not sampled: every checked error is
exported, bounded only by the intake limits.

The route, status and duration of a dashboard span are the browser's own
report, not verified against the server's records, so any signed-in User can
set off an alert built on them.

The browser format has no field for a URL, a query string, a search text or an
error message. No such value leaves the process. The server traces still carry
Repo and Project names, as the [configuration reference](configuration.md) and
the other telemetry sections describe. Repo and Project names are not in metric
labels, and they reach the monitoring system where Scopes do not apply.
