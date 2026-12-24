# Telemetry

FlakeRadar can export OpenTelemetry data over OTLP to a collector. The sections
below describe what FlakeRadar sends.

## Dashboard telemetry

`FLAKERADAR_OTEL_DASHBOARD=true` turns on dashboard telemetry. It needs trace
export: without an endpoint or with `OTEL_TRACES_EXPORTER=none`, the setting has
no effect and start-up logs a warning. A value that is not a boolean stops
start-up and names the variable.

The dashboard asks `GET /api/auth/state` first. The answer has a `telemetry`
field. It is `true` only when a User is signed in and dashboard telemetry is on.
The dashboard loads its telemetry module only when the field is `true`, so the
login page sends nothing. A failed telemetry request never changes the page.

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
`age_ms` is how long before the send the record happened. The server uses its
own clock, so a wrong browser clock changes nothing.

The dashboard creates a trace id and span id for each API call and sends the
standard `traceparent` header. The server joins its request span to that trace
for a known Caller. Calls before the login state is known are not joined.

### Checks on the server

The endpoint needs a User session and a matching `Origin`. An API token answers
`403`. The body is limited to 64 KiB, a batch to 100 records, and an age to one
hour. Each session has a limit of 12 batches at once and one more every 5
seconds. The process has a limit of 600 batches at once and one more every 100
milliseconds. A request over a limit answers `429` with `Retry-After`. Every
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

### What reaches the collector

The dashboard's data has the resource `service.name=flakeradar-dashboard` and
uses the same collector, login header and certificate as the server's export. A
page load is a span named `page.load` with `browser.ttfb_ms`, `browser.dom_ms`
and `browser.fcp_ms`. An API call is a client span named by the method and route
template, with `http.request.method`, `http.route`, `http.response.status_code`
and `error.type` when it failed. An error is a log record with event name
`browser.error`, `error.type`, `code.file.path`, `code.line.number` and
`code.column.number`.

The browser format has no field for a URL, a query string, a search text or an
error message, so none of them leaves the process. The server's own traces still
carry Repo and Project names, as the [configuration
reference](configuration.md) and the other telemetry sections describe. Repo and
Project names are not in metric labels, and they reach the monitoring system
where Scopes do not apply.
