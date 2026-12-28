---
title: Architecture and security
description: 'How Payroof works inside: address lifecycle, reorgs, delivery, storage and what it can never do.'
---

# Architecture and security

Payroof holds **public derivation material only**: it can derive and watch a
merchant's addresses, but it never sees a key that can spend from them.

```text
Wallet  -- name + recovery public key + address source --> Payroof
App     -- pairing request --> Wallet approves explicitly --> one-time access credential
App     -- reference (e.g. an order) --> Payroof --> one address per chain
Payroof -- seen / confirmed / orphaned (HMAC-signed) --> app webhook
Wallet  <-- the addresses that were paid -- Payroof
```

## Design

- **Watch-only**: an extended public key (BIP-32), or CREATE2 terms ([contracts](contracts.md)). The
  Wallet computes every address itself and can check what Payroof says.
- **Not an archive**: Payroof hands out an address, watches it and reports payments. What can
  no longer matter is deleted; the shop keeps its history and the chain is the final truth.
- **Multichain scanning**: exactly the native coins and ERC-20 tokens configured for each
  `eip155` chain, with confirmation depths, reorg handling and durable state.
- **Signed webhooks**: `seen`, `confirmed` and `orphaned`; HMAC-signed, retried, SSRF-safe
  (HTTPS, public DNS, pinned). See the [webhook section](webhooks.md).
- **Scoped access**: per-project revocable credentials with four permissions
  (`references`, `addresses`, `webhooks`, `access`), delegated only through an explicit
  Wallet pairing.
- **Recovery**: an Ed25519 recovery key, derived in the Wallet, restores access.
- **Abuse resistance**: ALTCHA proof of work, quotas, a disk reserve, rate and concurrency
  limits, bounded bodies and request deadlines.
- **Small footprint**: one static binary and SQLite.

## Security notes

See also [Public errors and security](http-api.md#public-errors-and-security).

- Bearer tokens are opaque, hashed at rest, revocable and Project-scoped.
- Webhook secrets are encrypted at rest with per-webhook authenticated context.
- Production requires HTTPS origin and RPCs. Webhook targets require HTTPS on port 443
  and public DNS addresses; every attempt re-validates DNS and pins the connection.
- Only explicitly configured trusted proxy CIDRs can supply the client IP.

## Address lifecycle

```text
 PUT /references/ORDER-42
   new index -> record (watch_until = now + unpaid_watch_days) + watched address(es)
        |
        |  confirmed transfer >= retain_minimum            watch_until passes
        +------------------------> permanent               v
        |                          (listed in /addresses)  expired: quota freed, still watched,
        |                                                  a PUT brings it back
        |                                                  |
        |   every chain has a final block later than watch_until,
        |   and no transfer row of the record is left      v
        +------------------------------------------------ deleted; the same reference
                                                          gets a new index
```

Deletion waits for the slowest configured chain: a payment made in time on a lagging chain is
still found. The address itself is not stored in the record: it follows from the index and the
project's public keys. `watched` maps each distinct address to its record, and deleting a
record derives its addresses again, which is smaller than a second index.

## Chain start-up

Before a chain is scanned: its start height is saved (only then is it offered in `PUT`), the
deposit factory is verified on chain, and every existing record is watched on it, in batches
that resume after a restart.

## Scanning a window

The scanner checks the last committed block against a node that has reached its height.
A lower head or missing block is not evidence of a reorg. Only a different hash **at the
same height** can cause a rewind. While idle, the scanner reuses a successful check for
up to 30 seconds.

Block and log requests share the chain's concurrency limit. The scanner keeps the headers
and potential payments, not the full transaction lists. It follows `parentHash` from the
checkpoint, re-queries conflicting log ranges by block hash and looks up all recipients
in `watched` together. A native payment needs a receipt for that transaction in that block:
`0x1` succeeded, `0x0` failed. A missing or inconsistent receipt delays the scan rather
than losing the payment. The scanner checks the window's last hash again before committing.

## Transfers

```text
                 reorg removes the block
          +-----------------------------------+
          |                                   v
  (new) --+--> seen ------------------> orphaned
              ^  |                           |
              |  | enough confirmations      | the transaction is mined again
              |  v                           |
              |  confirmed (final)           |
              +------------------------------+
```

Each arrow is one event and one delivery per subscribed receiver. A confirmed transfer is
final: a reorg that reaches one stops the scanner (`/readyz` fails) for operator review. A row
is deleted once no reorg can reach its block and no delivery of it is owed. Native coins that a
contract sends (internal transfers) are not seen.

## Webhook delivery

```text
 scanner commit (one SQLite transaction)        delivery worker (every second)
 ---------------------------------------        ------------------------------
 transfer + event + one delivery per            receivers due, earliest first (<= 32)
 subscribed receiver; `orphaned` only           per receiver, <= 10 per tick:
 for receivers that may know the `seen`           2xx          -> delivered, next one
                                                  refused      -> this transfer backs off
                                                  unavailable  -> the receiver pauses and is
                                                                  probed with another event
                                                  14 days      -> given up
```

Events of one transfer reach a receiver in the order they happened: only the oldest unfinished
one is ever due. The schedule lives on the receiver, so a dead receiver with a deep queue costs
one attempt per pause, and an idle one is not indexed at all.

## Limits and storage

Rate limits are counted in memory, so no request writes to the database to be counted. Quotas
are kept in counters that change in the same transaction as the rows they count. A full disk
fails a whole transaction: the scanner does not advance and `PUT` returns no address.

Every per-block, per-request, per-tick and cleanup query is served by an index and does bounded
work (`tests/query_plans.rs`). SQLite runs in WAL mode with `synchronous=FULL`, a bounded pool and
page cache, incremental auto-vacuum and a size-limited WAL; see [`src/db.rs`](../src/db.rs).

## Source layout

| Path | Contents |
|---|---|
| `src/config` | the configuration file and its validation |
| `src/domain` | identifiers, assets, access permissions |
| `src/crypto` | BIP-32 and CREATE2 derivation, cursors, recovery message, webhook signing |
| `src/records` | address records: their keys and terms, watching, keeping, backfill |
| `src/security` | rate limits, trusted proxies, secrets |
| `src/http` | routes; `guard` is the middleware (limits, errors, headers), `health` the probes |
| `src/scanner` | `start` (chain start-up), `window` (one scan step), `fetch`, `parse`, `commit`, `rewind`, `events`, `state`, `rpc` |
| `src/delivery` | `queue` (what to send), `worker` (sending, back-off), `relay` (sending from another address), `ssrf` (target guard) |
| `relay/` | the relay as a Cloudflare Worker |
| `src/maintenance` | `lifecycle` (expiry and deletion), `stats`, retention |
| `src/workers` | scanner loop, delivery loop, maintenance loop, heartbeats |
| `src/startup.rs`, `src/storage.rs` | database preparation, the disk reserve |
| `contracts/` | the deposit contracts and the shared test vectors |
| `migrations/0001_initial.sql` | the whole SQLite schema, commented |
