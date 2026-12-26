# Architectural decision record (ADR) 0001: Store the queue in redb

## Status

Accepted. The power-loss property test in `tests/relay/durability.rs` passes,
and fails when commits are not synced.

## Date

2026-12-23.

## Context and problem statement

The relay answers `202` to GitHub only when a delivery is safe on disk. GitHub
does not retry automatically, so an acknowledged delivery that disappears in a
power failure is lost. The project prefers a component that already provides
durable commits and crash recovery to writing either itself.

## Decision drivers

- A commit must be synced to disk before it returns.
- Recovery after a crash must need no project code.
- The consumer may be offline for days without deliveries expiring.
- The host has 1 GiB of memory.

## Options considered

| Topic                   | Yaque 0.6.6                | RustQueue 0.3.0                      | redb 5.0.1                        |
| ----------------------- | -------------------------- | ------------------------------------ | --------------------------------- |
| Synced before returning | No; flushes to page cache  | Yes, through redb 2                  | Yes, with `Durability::Immediate` |
| Recovery after a crash  | Partial; needs repair code | Through redb                         | Automatic when opened             |
| Fit with receipts       | Good                       | Poor; retries, then dead-letters     | Good, with an ordered table       |
| Dependencies            | Few                        | About 320 crates, including a server | `libc`                            |

_Table 1: Comparison of storage options._

- **Yaque** is a queue, but its source shows no sync on send, and an
  interrupted metadata write can stop the receiver from opening.
- **RustQueue** is a job server. It treats an unanswered job as a failed one,
  and gives up after three attempts by default.
- **redb** is an embedded transactional database. It supplies the durability and
  recovery, and leaves the queue order to a small table.

SQLite would also satisfy the drivers. redb was preferred because it needs no C
library and its interface has no query language to embed.

## Decision outcome / proposed direction

Use redb, with deliveries keyed by an increasing sequence. The project writes
the ordering and receipt rules, which are specific to its protocol, and no
durability code.

## Known risks and limitations

- The relay owns the queue rules, so they need model-based tests.
- redb keeps its file at the largest size reached.
- redb's guarantees are taken from its documentation and source. Tests here
  simulate lost writes, not a real power failure.
