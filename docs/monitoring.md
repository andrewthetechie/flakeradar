# Monitoring

FlakeRadar has two health endpoints and a Prometheus endpoint. The health
endpoints are open. `/metrics` needs a credential. Create a dedicated **read**
API token with a Scope of all Repos, and give Prometheus its secret in a bearer
token file. No secret then sits in the scrape configuration. See
[Users, tokens and Scopes](access.md).

## OpenTelemetry

FlakeRadar can also send traces, metrics and logs to an OpenTelemetry collector.
See [OpenTelemetry](telemetry.md).

## Health checks

- `GET /api/health` is a liveness check.
- `GET /api/health/ready` checks the database. When `SELECT 1` succeeds, it
  answers `200` with
  `{database, processor_leader, pending_reports, oldest_pending_age_seconds}`.
  When the database is not available, it answers `503` with
  `{"database": false}`. A missing report processor leader shows in the body,
  not as `503`.

## Metrics

`GET /metrics` serves the Prometheus text format and needs an API token with
read access and a Scope of all Repos, sent as `Authorization: Bearer <token>`.
It has eight gauge families.
FlakeRadar reads each value from the database, so each replica returns the same
values.

| Gauge | Value |
|---|---|
| `flakeradar_reports{status}` | The number of reports for each status: `pending`, `processed` or `failed`. |
| `flakeradar_oldest_pending_report_age_seconds` | The age in seconds of the oldest pending report. It is 0 when the queue is empty. |
| `flakeradar_processor_leader` | 1 when any database session holds the advisory lock of the report processor, including a session that is not FlakeRadar. |
| `flakeradar_tests{tier}` | The number of tests in each tier: `flaky`, `suspect` or `stable`. |
| `flakeradar_jobs{tier}` | The number of jobs in each tier. |
| `flakeradar_tracker_failing` | 1 for each enabled failing Tracker, 0 for each enabled healthy Tracker, labeled by Tracker name. FlakeRadar omits disabled Trackers. |
| `flakeradar_totp_unreadable_secrets` | How many Users with 2FA enabled have a secret no configured key opens. |
| `flakeradar_last_report_processed_timestamp_seconds` | The Unix time of the last processed report that FlakeRadar still keeps. |

The last gauge is absent until FlakeRadar processes the first report. It can
move backwards, and it can disappear again, when retention deletes processed
reports. `FLAKERADAR_REPORT_RETENTION_DAYS` sets that retention, and the
default is 7 days.

`flakeradar_processor_leader 0` during a redeploy is normal. The lock moves
between processes, so this value alone is not a reason for an alert. Every
FlakeRadar connection carries the PostgreSQL `application_name` `flakeradar`.
This value overrides an `application_name` in `FLAKERADAR_DATABASE_URL` or in
`PGAPPNAME`.

The server logs a warning after 60 seconds when a session whose application
name is not `flakeradar` holds the lock. It logs once when the outage ends. It
does not log a warning when a `flakeradar` session holds the lock and processes
nothing. The database records when a Report finishes (`processed_at`). It does
not record when a worker claimed a Report. A stalled leader and a leader that
processes a long Report therefore look alike. Use the `FlakeRadarQueueStuck`
alert on `flakeradar_oldest_pending_report_age_seconds` to detect a queue that
does not drain.

A 0.5 server sets no application name. During an upgrade from 0.5, a 0.6
standby can therefore name a 0.5 leader as a session that is not FlakeRadar
after 60 seconds. Stop every 0.5 server before you start 0.6, as
[Upgrading to 0.6](upgrading-to-0.6.md) says.

These settings change the `/metrics` output:

- `FLAKERADAR_FLAKE_THRESHOLD` and `FLAKERADAR_RECOVER_THRESHOLD` drive the tier
  state (`flaky_since`) that the `flakeradar_tests{tier}` and
  `flakeradar_jobs{tier}` gauges count: a test or job whose `flaky_since` is set
  counts as flaky even once its score has fallen under the flake threshold
  ([ADR 0012](adr/0012-tier-hysteresis.md)).
- `FLAKERADAR_REPORT_RETENTION_DAYS` sets when FlakeRadar deletes the processed
  reports that give the last-processed timestamp.

A Prometheus scrape configuration. Create a read API token with a Scope of all
Repos on `/admin/tokens`. Put its secret in a file whose only job is to hold
it:

```yaml
scrape_configs:
  - job_name: flakeradar
    authorization:
      type: Bearer
      credentials_file: /etc/prometheus/flakeradar-token
    static_configs:
      - targets: ["localhost:8000"]
```

`GET /metrics` reports each enabled Tracker as
`flakeradar_tracker_failing{tracker="<name>"}` with `1` for failing and `0` for
healthy. FlakeRadar omits disabled Trackers. A Tracker with an unreadable credential
fails after start-up writes its error. A Tracker that never had a credential
entered is not failing. See [Trackers and Repos](trackers.md#tracker-health).

An alert for a queue that stops draining:

```yaml
- alert: FlakeRadarQueueStuck
  expr: flakeradar_oldest_pending_report_age_seconds > 600
```

When it fires, follow [Reports stay pending](runbooks/queue-stuck.md).

An alert for a failing Tracker:

```yaml
- alert: FlakeRadarTrackerFailing
  expr: flakeradar_tracker_failing == 1
```

When it fires, open `/admin/trackers` to see the error and test the connection.
See [Trackers and Repos](trackers.md#tracker-health).

### Metrics over OTLP

The OpenTelemetry export sends the same eight gauges, read from the same
queries. With the standard translation to Prometheus, their names are the names
in the table above. It also sends these measurements, which `/metrics` does not
carry:

| Metric | Type | Unit | Value |
|---|---|---|---|
| `http.server.request.duration` | Histogram | `s` | Duration of API and MCP requests. |
| `http.server.active_requests` | Up-down counter | `{request}` | Requests in progress. |
| `db.client.operation.duration` | Histogram | `s` | Duration of database operations. |
| `http.client.request.duration` | Histogram | `s` | Duration of outbound calls. |
| `flakeradar.report.processing.duration` | Histogram | `s` | Duration of Report processing. |
| `flakeradar.report.queue.wait` | Histogram | `s` | Time a Report waited in the queue. |
| `flakeradar.queue.dropped` | Counter | `{item}` | Work or spans dropped because a queue was full. |

The metrics are recorded from spans, so the trace sampler does not change them.
Their labels, and the labels of the gauges over OTLP, are listed in
[OpenTelemetry metrics](telemetry.md#metrics).

#### Prometheus receiver

Prometheus 3 can receive OTLP metrics itself. Start Prometheus with
`--web.enable-otlp-receiver`, then give FlakeRadar the full address of the
receiver:

```bash
OTEL_EXPORTER_OTLP_METRICS_ENDPOINT=http://prometheus:9090/api/v1/otlp/v1/metrics
```

FlakeRadar uses the address of a signal as given and adds no path. You can keep
the `/metrics` scrape or remove it. An OpenTelemetry Collector can also forward
the metrics to Prometheus; see
[samples/otel/collector.yaml](../samples/otel/collector.yaml).
