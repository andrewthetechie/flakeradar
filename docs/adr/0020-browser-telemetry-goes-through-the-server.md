---
status: accepted
---

# Browser telemetry goes through the server, in a format of our own

FlakeRadar can export OpenTelemetry data to the operator's collector. The dashboard does
not use the OpenTelemetry browser packages and never contacts the collector. A small
module sends page load, API call and error records to FlakeRadar in a fixed JSON format.
The server checks each record, turns it into spans and logs, and exports them.

The format has no field for a URL, a search text or an error message, so the dashboard
cannot send them. The collector stays private, needs no CORS setup, and the Content
Security Policy keeps `connect-src 'self'`.

## Considered Options

- **The OpenTelemetry browser packages:** rejected for now. In December 2026 they are
  experimental, and the fetch instrumentation and web trace SDK are deprecated in favor
  of new packages. They add about 25 to 38 KB (gzip). By default they record URLs and error
  messages, which can hold Repo data.
- **Grafana Faro:** rejected. It is larger and sends its own format, which a plain OTLP
  collector does not accept.
- **The browser sends directly to a collector:** rejected. The collector would need to be
  reachable by every browser, and any credential in the page is readable by its user.

## Consequences

- We maintain the browser module and the translation on the server.
- FlakeRadar gains an endpoint that accepts data from browsers. It needs a session, a
  matching Origin, a size limit and a rate limit.
- The dashboard and the server join traces with the standard `traceparent` header. A later
  change to the official packages does not change the server's traces.
