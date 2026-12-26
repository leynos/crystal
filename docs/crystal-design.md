# Crystal webhook relay design

- **Status:** Draft, under review with the first implementation.
- **Scope:** The relay service, its public contract and its deployment on one
  virtual private server (VPS).
- **Audience:** Implementers, client authors and operators.
- **Precedence:** The [OpenAPI description](../openapi/crystal.yaml) is
  normative for the HTTP contract.
  [ADR 0001](adrs/adr-0001-store-the-queue-in-redb.md) and
  [ADR 0002](adrs/adr-0002-terminate-mutual-tls-in-caddy.md) are normative for
  the decisions they record.

## 1. Problem

An application that reacts to GitHub activity needs webhooks, but its host does
not accept inbound connections from the internet. GitHub gives up on a delivery
after 10 seconds[^1] and does not retry it automatically[^2]. A plain
forwarding proxy therefore loses every delivery sent while the application is
stopped.

Crystal accepts deliveries on a small public host, stores them, and lets the
application collect them over a connection that the application opens.

## 2. Goals and non-goals

Goals:

- **G1:** Lose no delivery after answering `202`, including across process
  crashes, restarts and loss of power.
- **G2:** Release deliveries only to an allowlisted client certificate.
- **G3:** Preserve the signed bytes, so the consumer can verify them again.
- **G4:** Run within the 1 GiB of memory of a Scaleway STARDUST1-S.
- **G5:** Rebuild the host from a playbook.

Non-goals:

- Interpreting payloads, or calling the GitHub API. The relay holds the webhook
  secret and never a GitHub App private key.
- Several independent consumers, or several relay hosts.
- Recovering a delivery that never reached the relay. The consumer can find
  those through GitHub's delivery log[^2].
- Exactly-once delivery.

## 3. Constraints

- **C1:** The relay must answer GitHub within 10 seconds.
- **C2:** A GitHub payload can reach 25 MB[^3].
- **C3:** Caddy terminates transport layer security (TLS), including client
  certificates, unless it proves unable to.
- **C4:** Durability comes from an established component, not from code written
  for this project.

## 4. Architecture

Figure 1 shows the two request paths. GitHub and the consumer use different
ports, and each port leads to a different listener inside the relay.

```mermaid
flowchart LR
    GitHub -->|"HTTPS 443"| Public["Caddy public site"]
    Consumer -->|"mutual TLS 8443"| Private["Caddy consumer site"]
    subgraph VPS
        Public -->|"loopback 8080"| Ingress["Ingress adapter"]
        Private -->|"loopback 8081"| Stream["Consumer adapter"]
        Ingress --> Service["Relay service"]
        Stream --> Service
        Service --> Port["Queue port"]
        Port --> Store["redb adapter"]
        Store --> Volume[("Block volume")]
    end
```

_Figure 1: Request paths from GitHub and the consumer to durable storage._

The separation matters because the relay does not authenticate consumers
itself. A probe confirmed that a header forged on the public site reaches the
upstream, so no header can prove that a request passed certificate checks. The
listener it arrived on can. The ingress router contains no consumer route, and
the public site forwards only `/webhooks/github` and `/healthz`.

### 4.1 Trust boundaries

| Boundary                | Untrusted input         | Control                                                            |
| ----------------------- | ----------------------- | ------------------------------------------------------------------ |
| Internet to public site | Any request             | Size, time and concurrency limits, then HMAC-SHA256 over raw bytes |
| Internet to port 8443   | Any TLS client          | Client certificate authority (CA) check and certificate allowlist  |
| Host to consumer port   | Any process on the host | Loopback binding only; the host runs nothing else                  |
| Relay to consumer       | Relay compromise        | The consumer verifies `signature_256` again                        |

_Table 1: Trust boundaries and their controls._

Any local process can reach the consumer port. This is accepted because the
host is dedicated to the relay. The relay refuses to start if either listener
address is not a loopback address.

## 5. Components

The code follows ports and adapters. Domain modules import neither axum nor
redb.

- **Domain:** `Delivery`, `ReceiptId`, `Signature` and the rules for accepting
  a delivery.
- **Queue port:** `enqueue`, `head`, `acknowledge` and `depth`.
- **Relay service:** Verifies and enqueues deliveries, wakes the active stream,
  tracks which stream is active, and records whether the relay must stop.
- **Ingress adapter:** Applies limits and maps outcomes to status codes.
- **Consumer adapter:** Encodes events and acknowledgements.
- **redb adapter:** Implements the queue port. It owns the stored layout, as the
  consumer adapter owns the event's, so neither depends on domain field names.
- **Composition root:** `src/main.rs` reads configuration, opens the store, and
  builds the routes for both listeners. `src/server.rs` runs them.

### 5.1 Accepting a delivery

1. Check that the GitHub headers are present, or answer `400`. A missing or
   malformed signature answers `401`.
2. Reserve memory for the declared length, or for 25 MiB when no length is
   declared. A longer declared length answers `413`.
3. Read the body, or answer `413` when it exceeds 25 MiB. Steps 2 and 3
   together may take 5 seconds, after which the answer is `408`.
4. Check in constant time that the signature covers the body, or answer `401`.
5. Commit the record, then answer `202`. A commit that takes longer than
   4 seconds answers `503 busy`, although it may still complete.

Reservations share a budget of 100 MiB. A body keeps its share until its commit
ends, even if the request was answered `503 busy` before that. A fixed number
of request slots would bound memory equally well, but would refuse a burst of
small deliveries that fits in memory easily. Slow requests that declare large
bodies can still occupy the budget for 5 seconds at a time. The relay has no
defence against a sustained attack of that kind. A repeated `X-GitHub-Delivery`
is queued again, because an operator may have requested the redelivery on
purpose.

### 5.2 Delivering an event

Figure 2 shows a connection lost before the acknowledgement arrives. The
consumer receives the same receipt again.

```mermaid
sequenceDiagram
    participant C as Consumer
    participant R as Relay
    participant Q as Queue
    C->>R: GET /v1/events
    R->>Q: head
    Q-->>R: delivery A
    R-->>C: event A
    Note over C,R: connection lost
    C->>R: GET /v1/events
    R->>Q: head
    Q-->>R: delivery A
    R-->>C: event A, same receipt
    C->>R: POST ack for A
    R->>Q: remove A and commit
    R-->>C: 204
    R-->>C: event B
```

_Figure 2: Redelivery after a lost connection._

An unacknowledged event has no timeout. Reconnecting is the only thing that
sends it again, so a slow consumer never sees a duplicate while connected.

A new stream replaces the old one. Rejecting the new stream instead would lock
the consumer out until a dead connection timed out. The replaced stream ends
with a `superseded` event, which tells a second consumer not to reconnect and
start a contest. Opening a stream uses `GET`, although it ends the earlier
stream, because the standard `EventSource` interface can send nothing else.

## 6. Storage

One redb database holds three tables. A single write transaction updates them
together.

| Table        | Key             | Value                                                          |
| ------------ | --------------- | -------------------------------------------------------------- |
| `deliveries` | Sequence, `u64` | Format version, JSON metadata and body                         |
| `receipts`   | Receipt, `u128` | Nothing; the key shows that the receipt is stored              |
| `state`      | Name            | Next sequence, pending bytes and the last acknowledged receipt |

_Table 2: Database tables._

- The head is the lowest sequence. Sequences are never reused.
- A receipt is a random UUID stored with its record. Sequences are not exposed,
  so a rebuilt queue cannot repeat an identifier the consumer has already seen.
- The queue refuses a receipt that is stored or was the last one removed,
  because release and acknowledgement rely on receipts to tell deliveries
  apart. It forgets older ones, so the table stays as small as the queue.
- Records carry a format version, and an unknown version stops startup. Startup
  checks the first and last record, not the bodies between them. No version
  opens a queue that holds a later version's records, so versions never
  decrease from head to tail.
- Every commit uses `Durability::Immediate`. Quick repair is enabled, trading
  some commit speed for a short restart after a crash.
- The page cache is limited to 64 MiB. The library default does not suit a
  1 GiB host.
- The queue holds at most 10,000 deliveries and 2 GiB of records. Beyond either
  limit the relay answers `503 queue_full`.

The database file does not shrink as records are removed. The 10 GB volume
leaves room for the file to exceed the record limit.

## 7. Failure behaviour

| Failure                     | Behaviour                                                                |
| --------------------------- | ------------------------------------------------------------------------ |
| Consumer offline            | Deliveries accumulate up to the limits                                   |
| Queue full                  | `503`; GitHub records a failed delivery that can be redelivered          |
| Crash before commit         | GitHub receives no `202`; nothing is stored                              |
| Crash after commit          | The delivery is kept, though GitHub may record a failure                 |
| Storage error               | The relay answers `503`, exits with an error, and systemd restarts it    |
| Volume missing at boot      | The service does not start, because its unit requires the mount          |
| Volume destroyed            | Queued deliveries are lost; the consumer recovers them from GitHub's log |
| Client certificate replaced | Both certificates are listed until the consumer has switched             |

_Table 3: Failures and their effects._

Exiting on a storage error is deliberate. After an input/output error redb
refuses further work until the database is reopened, and a restart reopens it
through the same recovery path as a crash. The relay also checks storage every
minute, so an idle relay finds a failure within about a minute instead of
waiting for GitHub's next delivery. A delivery that arrives before the check
still fails. `GET /metrics` only measures the queue: it reports a failure to
its client and stops nothing.

`GET /v1/events` is the one deliberate exception to the rule that a `GET`
changes nothing. Opening a stream ends the previous one, for the reason given in
[section 5.2](#52-delivering-an-event). Releasing deliveries on it is also
part of the relay's work, not a query, so a failed read of the head stops the
relay. That failure counts even if the consumer has gone.

Shutdown is bounded too. Connections have 10 seconds to finish, and storage
work has 5 more. A commit abandoned then has not been acknowledged.

## 8. Operation

Configuration comes from environment variables read once at startup. The
webhook secret comes from a file supplied through systemd's `LoadCredential`,
so it appears in neither the environment nor the unit.

Metrics are served on the consumer listener: queue depth, pending bytes, age of
the oldest delivery, accepted and rejected deliveries by reason,
acknowledgements and whether a stream is active. Labels never carry identifiers
or payload data. Logs record receipts and event names, and never bodies,
signatures or secrets.

## 9. Provisioning

A playbook in this repository creates and configures the host:

- `community.general` manages the instance, address and security group.
- A new `df12.scaleway` collection in `leynos/df12-ansible` supplies the missing
  piece: creating a block storage volume and attaching it to an instance.
- Local roles mount the volume, install the relay and configure Caddy.

The security group admits ports 80, 443 and 8443, and admits SSH only from
listed addresses. Port 80 serves certificate issuance and redirects. The
playbook never deletes a volume.

## 10. Verification

| ID   | Property                                                           | Method                                                                                    |
| ---- | ------------------------------------------------------------------ | ----------------------------------------------------------------------------------------- |
| INV1 | A `202` implies the record survives loss of all unsynced writes    | A redb storage backend that discards unsynced writes, then a reopen                       |
| INV2 | Events leave in acceptance order, one at a time                    | Property test comparing operation sequences, including reopening, with an in-memory model |
| INV3 | Only an acknowledgement of the head's receipt removes a record     | The same model test                                                                       |
| INV4 | The consumer receives exactly the bytes that were signed           | Property test over arbitrary bytes, through HTTP                                          |
| INV5 | No record is stored without a valid signature                      | Table of invalid signatures, asserting an unchanged depth                                 |
| INV6 | Consumer routes do not exist on the ingress listener               | Request every consumer route on that listener                                             |
| INV7 | An unlisted certificate from the trusted CA cannot reach the relay | Molecule scenario against the deployed Caddy configuration                                |

_Table 4: Properties and how each is checked._

The simulated disk keeps an arbitrary subset of unsynced writes, not only their
prefix. INV1 must also fail when commits use `Durability::None`; otherwise the
test proves nothing. It relies on the operating system and block storage
honouring a sync request, which is not tested here.

Molecule tests run the provisioning tasks against a fake Scaleway API. They do
not show that the real API accepts the same requests; only a real deployment
does.

## 11. Risks

- **Large events:** A 25 MB payload becomes one `data` line of about 33 MB. A
  client with a small line limit fails on it repeatedly, and the queue stops.
  The OpenAPI description states the size, and the oldest-delivery metric
  exposes the stall.
- **Poison delivery:** A consumer that cannot process an event must record it
  and acknowledge it. The relay offers no way to skip an event.
- **Secret rotation:** GitHub and the relay change secrets at different moments.
  Deliveries signed with the other secret in between are rejected and need
  redelivery. Deliveries queued before the change still carry the old
  signature, so the consumer must accept both secrets until it has processed
  them.

## 12. References

[^1]: GitHub,
      [Best practices for using webhooks](https://docs.github.com/en/webhooks/using-webhooks/best-practices-for-using-webhooks).

[^2]: GitHub,
      [Handling failed webhook deliveries](https://docs.github.com/en/webhooks/using-webhooks/handling-failed-webhook-deliveries).

[^3]: GitHub,
      [Webhook events and payloads](https://docs.github.com/en/webhooks/webhook-events-and-payloads#payload-cap).
