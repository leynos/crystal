# Architectural decision record (ADR) 0002: Terminate mutual TLS in Caddy

## Status

Accepted on 2026-12-23. Caddy authenticates consumers by client certificate,
and the relay listens only on loopback addresses.

## Date

2026-12-23.

## Context and problem statement

Consumers authenticate with mutual transport layer security (mTLS). Caddy
already terminates public TLS on the same host. Either Caddy or the relay can
check client certificates, provided that only listed certificates are accepted
and that Server-Sent Events (SSE) are not buffered.

## Options considered

### Option A: Caddy

Caddy verifies the issuing certificate authority (CA) and then compares the
certificate with a list. Certificate handling stays in one component.

### Option B: The relay

The relay terminates TLS with rustls. This adds certificate loading, reloading
and renewal to the project.

## Decision outcome / proposed direction

Choose option A. A probe of Caddy 2.10.2, the version packaged for the target
host, gave these results:

| Client certificate  | Result                                     |
| ------------------- | ------------------------------------------ |
| Listed              | Accepted; events arrived as they were sent |
| Same CA, not listed | Refused during the handshake               |
| Different CA        | Refused during the handshake               |
| None                | Refused during the handshake               |

_Table 1: Results of the client certificate probe._

The consumer site uses its own port and its own relay listener. Consumer
identity never travels in a header, because a client can forge one on the
public site.

## Known risks and limitations

- Any process on the host can reach the consumer listener. The host must stay
  dedicated to the relay.
- Replacing a client certificate means updating the list and reloading Caddy.
