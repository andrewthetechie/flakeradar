# OpenTelemetry

FlakeRadar can send data to an OpenTelemetry collector that you run. It uses
OTLP, the OpenTelemetry protocol, over HTTP. Without an endpoint, FlakeRadar
sends nothing and opens no connection.

Repo and Project names are part of the data. The Scopes of FlakeRadar do not
apply in your monitoring system. Anyone who can read the data there can read
those names. Read [What leaves the server](#what-leaves-the-server) before you
turn the export on.

## Traces of requests, and logs

### Turn on the export

Set the address of your collector, then restart the server:

```bash
OTEL_EXPORTER_OTLP_ENDPOINT=http://collector:4318
```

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
configuration of the OpenTelemetry Collector. It prints what it receives.
Replace its `debug` exporter with the exporter of your monitoring system. The
file says how to run it.

### Traces of requests

Each API and MCP request is one span, named by its method and route, such as
`GET /api/tests/{test_id}/history`. An unknown path has only the method. A
method that is not a standard one has the name `HTTP`. The time includes
authentication.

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
| Report, Test, Job and CI run numbers | Yes |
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

## Database, processing and background traces

FlakeRadar exports no spans for database queries, report processing, background
work or outbound calls yet.

## Metrics

FlakeRadar records no metrics for OTLP yet. Use
[`/metrics`](monitoring.md#metrics) for metrics.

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
