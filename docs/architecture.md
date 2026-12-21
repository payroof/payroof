# Architecture and security

Payroof holds **public derivation material only**: it can derive and watch a
merchant's addresses, but it never sees a key that can spend from them.

```text
Wallet  -- project + recovery public key + watch root --> Payroof
App     -- pairing request --> Wallet approves explicitly --> one-time access credential
App     -- reference (e.g. an order) --> Payroof --> one derived address on every chain
Payroof -- seen / confirmed / orphaned (HMAC-signed) --> app webhook
Wallet  <-- new payment addresses and received payments -- Payroof
Wallet  <-- balance per asset and the addresses that hold funds (holdings) -- Payroof
```

## Design

- **Watch-only**: BIP-32 public watch roots; every reference maps to a deterministic
  address the merchant's Wallet can verify and spend from.
- **Multichain scanning**: exactly the native coins and ERC-20 tokens configured for
  each `eip155` chain, with confirmation depths, reorg handling and durable state.
- **Signed webhooks**: `seen`, `confirmed` and `orphaned` events with the transfer, address and
  amount; HMAC-signed, retried, SSRF-safe (HTTPS, public DNS, pinned). See the
  [webhook section](http-api.md#webhooks).
- **Holdings index**: the scanner also records what leaves the watched addresses and keeps
  a confirmed balance per address and a total per asset, so a wallet with millions of
  addresses lists the ones that hold funds ([holdings](http-api.md#holdings)).
- **Scoped access**: per-project revocable credentials with five permissions
  (`references`, `paths`, `webhooks`, `access`, `holdings`), delegated only through an explicit
  Wallet pairing.
- **Recovery**: an Ed25519 recovery key, derived in the Wallet, restores access.
- **Abuse resistance**: ALTCHA proof of work, rate and concurrency limits, bounded
  bodies and request deadlines.
- **Small footprint**: one static binary and SQLite.

## Security notes

See also [Public errors and security](http-api.md#public-errors-and-security).

- Bearer tokens are opaque, hashed at rest, revocable and Project-scoped.
- Webhook secrets are encrypted at rest with per-webhook authenticated context.
- Production requires HTTPS origin and RPCs. Webhook targets require HTTPS on port 443
  and public DNS addresses; every attempt re-validates DNS and pins the connection.
- Only explicitly configured trusted proxy CIDRs can supply the client IP.

## Reference lifecycle

```text
 PUT /references/ORDER-42                       scanner                          webhook
 ------------------------                       -------                          -------
 next index -> derive address  ---->  receive_mappings (indexed by address)
                                              |
        payer sends funds                     v
              |                   block N: payment to a watched address
              +------------------>  transfer ................ state: seen   --> `seen`
                                              |
                       N + confirmations - 1 blocks later
                                              v
                                       state: confirmed ...................--> `confirmed`
                                    (the reference gets its place in /paths)
```

## Transfer states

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

Each arrow is one event row and one webhook delivery per subscribed receiver. A confirmed
transfer is final: a reorg that reaches one stops the scanner (`/readyz` fails) for operator
review instead of rewriting history.

## Holdings

```text
 block pass (one SQLite transaction)                      HTTP (permission `holdings`)
 -----------------------------------                      ----------------------------
 payment to a watched address  --> transfers (seen)
 token Transfer / native tx FROM
 a watched address (+ receipt
 for gas, only for such txs)   --> movements (outgoing)
        |
        |  block is `confirmations` deep: in the SAME transaction, in block order
        v
 transfer -> confirmed, movement -> applied:  holdings (balance per address+asset, payers)
                                              holding_totals (sum + count per asset)
                                              chain_state.holdings_height  --> /holdings
                                              index holding_rank           --> /holdings/{asset}/addresses
```

Only confirmed movements change a balance, and each is applied exactly once, in the transaction
that also advances the checkpoint, so a crash replays the block and a reorg that has not reached
the confirmation depth never touches a balance (unapplied movements are simply dropped).
A reorg that reaches an applied movement stops the scanner for operator review, like a
confirmed transfer. The destination and sender lookups of a window are one indexed query
each, receipts are fetched only for transactions to or from a watched address, and applying
costs a few statements per movement of a watched address: nothing grows with the number of
addresses. A balance is a 32-byte big-endian blob, so the ranking index sorts numerically with
no parsing; the per-asset total is updated by the delta of each applied row, so reading
it never sums rows. Spending beyond the balance clamps to zero and flags the row `approximate`.

## Webhook delivery

```text
 scanner commit (one SQLite transaction)          delivery worker (every second)
 ---------------------------------------          ------------------------------
 transfer + event + one delivery per  --queue-->  receivers due, earliest first (<= 32)
 subscribed receiver; `orphaned` only             per receiver, <= 10 per tick, in order:
 for receivers with a live `seen`                   head of the queue --> POST (signed)
                                                      2xx   -> delivered, next one
                                                      else  -> receiver backs off
                                                               10 s, 20 s ... 48 min (+ jitter)
                                                      20 failures or 14 days -> given up,
                                                               the queue moves on
```

A receiver's deliveries are strictly ordered and sent one at a time, so a transfer's events
reach it in the order they happened. The schedule lives on the receiver (`webhooks.next_attempt_at`),
so a dead receiver with a million queued deliveries costs one attempt per back-off period and
cannot delay anyone else; an idle receiver is not indexed at all.

## Scaling and retention

Every per-block, per-request and per-tick query is served by an index and does bounded work
(`tests/query_plans.rs` asserts the plans). Per block the scanner does one lookup of the
window's destination addresses through an index on `receive_mappings(address)` (a million
unpaid references cost nothing extra), one indexed range read for unconfirmed transfers and
one insert; the confirmation order index and the per-address index are the only ones that grow
with references, and the confirmation index holds paid references only. Expired and finished
rows are deleted by a maintenance worker (see [Retention](configuration.md#retention)).
SQLite runs in WAL mode with `synchronous=NORMAL`, a bounded connection pool and page cache,
incremental auto-vacuum and a size-limited WAL; see [`src/db.rs`](../src/db.rs).

## Source layout

| Path | Contents |
|---|---|
| `src/domain` | identifiers, assets, watch roots, access permissions |
| `src/crypto` | BIP-32 derivation, cursors, recovery message, webhook signing |
| `src/security` | rate limits, trusted proxies, secrets |
| `src/http` | routes (`holdings` among them); `guard` is the middleware (limits, errors, headers), `health` the probes |
| `src/scanner` | `window` (one scan step), `fetch` (RPC reads), `parse` (RPC decoding), `commit`, `holdings` (applying confirmed movements), `rewind`, `events`, `state`, `rpc` |
| `src/delivery` | `queue` (what to send), `worker` (sending, back-off), `ssrf` (target guard) |
| `src/workers` | scanner loop, delivery loop, maintenance loop, heartbeats |
| `src/maintenance.rs` | retention |
| `migrations/0001_initial.sql` | the whole SQLite schema, commented |
