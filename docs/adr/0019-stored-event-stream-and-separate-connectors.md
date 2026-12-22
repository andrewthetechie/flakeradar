---
status: proposed
---

# Events are stored with the change, and Connectors are separate programs

Other systems need a reliable record of when a Test or Job becomes flaky, and a
Notification can be lost (ADR 0009). FlakeRadar now writes an **Event** in the same
transaction as each change of flaky or broken state. Callers read the **Event stream**
from the API with a **Cursor**. A **Connector** for a message broker is a separate
program that reads the same API with an API token. Our Connectors and other people's
adapters thus use one public contract. Events use the CloudEvents 1.0 format.

The Event stream is complete, and Notifications are not. A reader that keeps a list of
flaky Tests would get a wrong list if the stream left out a change. For that reason, a
Default branch change, a prune and an acknowledged Test or Job also record Events.

## Considered Options

- **Connectors inside the server:** rejected. The mature Kafka client needs a C library
  and OpenSSL. The server is one static binary that uses rustls.
- **Webhooks on the stored stream:** not now. It needs a delivery position for each
  URL, and a Slack channel would get old messages after an outage.
- **A delivery position in FlakeRadar for each reader:** rejected. A reader that never
  returns would need cleanup, and it could stop Events from being deleted.
- **The names `test.flaky` and `test.recovered`:** rejected for the stream. A flaky Test
  that becomes broken leaves the flaky state, but it has not recovered.

## Consequences

- The Event format is public. A breaking change needs a new version in the event type.
- Delivery is at least once. Readers use the Event ID to drop duplicates.
- Every transaction that records Events takes one shared lock as its last step before
  the commit. Without it, a reader could pass an Event that commits late.
- Events of a deleted Repo stay until retention removes them.
- An operator who uses a broker runs one more program and keeps its Cursor on a volume.
