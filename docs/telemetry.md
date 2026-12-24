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

FlakeRadar records no metrics for OTLP yet. Use
[`/metrics`](monitoring.md#metrics) for metrics.

## Dashboard telemetry

The dashboard sends no telemetry.
