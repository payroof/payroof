---
title: HTTP API
description: Every route, request, response and error code of the Payroof API.
---

# HTTP API

Every route, request and response of the Payroof API. New to it? Start with
[Getting started](getting-started.md).

## Contract at a glance

`P` means a Project-scoped `Authorization: Bearer <token>` header. `S` means
`Authorization: Bearer <poll_secret>`, **not** a Project token.

| Method | Route | Authorization | Success |
|---|---|---|---|
| GET | `/healthz` | none | 200 |
| GET | `/readyz` | none | 200 |
| GET | `/v1/altcha?purpose=project\|pairing\|recovery` | none | 200 |
| POST | `/v1/projects` | ALTCHA `project` | 201 |
| GET | `/v1/project` | P, any permission | 200 |
| PUT | `/v1/references/{reference}` | P, `references` | 201 new / 200 existing |
| GET | `/v1/addresses` | P, `addresses` | 200 |
| GET | `/v1/access` | P, `access` | 200 |
| POST | `/v1/access` | P, `access` | 201 |
| DELETE | `/v1/access/{id}` | P, `access` | 204 |
| GET | `/v1/webhooks` | P, `webhooks` | 200 |
| POST | `/v1/webhooks` | P, `webhooks` | 201 |
| DELETE | `/v1/webhooks/{id}` | P, `webhooks` | 204 |
| POST | `/v1/pairings` | ALTCHA `pairing` | 201 |
| GET | `/v1/pairings/{id}` | none: metadata | 200 |
| PUT | `/v1/pairings/{id}` | P, `access`, **empty body** | 204 |
| POST | `/v1/pairings/{id}/token` | S: one-use retrieval | 200 / 202 pending |
| POST | `/v1/recovery` | ALTCHA `recovery` | 200 |
| PUT | `/v1/recovery/{id}` | Ed25519 signature | 200 |

Exactly four immutable permissions exist: `references`, `addresses`, `webhooks`,
`access`. Initial and recovered credentials have all four. Delegated credentials
are issued through Pairing. A token belongs to one project, so no route names the project.

Payroof hands out an address, watches it and reports payments. It is not a payment archive:
the shop keeps the history of its orders and payments, and the blockchain is the final truth.

Every list is an object with `items`; a list that comes in pages also has `next_cursor` and
`has_more`. JSON bodies require `Content-Type: application/json`. Unknown request fields are
rejected. Examples use placeholders for generated values and abbreviate ALTCHA
`parameters` as `{}` in request examples: fill it with the entire issued object.
Binary keys and signatures
use base64url without padding. Dates use RFC3339 UTC, while durations are seconds.
Responses have `Cache-Control: no-store`, `X-Content-Type-Options: nosniff`, and
`X-Request-ID`. A 204 has no response body.

## Health and proof of work

`GET /healthz` → `{"alive":true}`. `GET /readyz` → `{"ready":true}` only when the
database, all configured scanners, and delivery worker are healthy and current;
otherwise 503 `worker_unready`. Liveness alone does not mean scanning is operational.

`GET /v1/altcha?purpose=project` returns an ALTCHA challenge, for example:

```json
{
  "parameters": {
    "algorithm": "PBKDF2/SHA-256",
    "cost": 5000,
    "data": {
      "purpose": "project"
    },
    "expiresAt": 1890000000,
    "keyLength": 32,
    "keyPrefix": "...",
    "nonce": "...",
    "salt": "..."
  },
  "signature": "..."
}
```

Use an ALTCHA-compatible solver and return the **unchanged challenge** and solution:

```json
{
  "challenge": {
    "parameters": {
      "...": "exact issued parameters"
    },
    "signature": "..."
  },
  "solution": {
    "counter": 42,
    "derivedKey": "..."
  }
}
```

This object is the `altcha` field below. Challenges expire in 120 seconds, are
purpose-bound and durably single-use. Optional ALTCHA fields must be preserved.
`solution.time` is optional.

## Projects

A project chooses at creation where its addresses come from. The address source never changes.

| `address_source.type` | An address is | Spending |
|---|---|---|
| `bip32` | child `index` of an extended public key | the Wallet signs with the child's private key |
| `create2` | a deposit contract at a CREATE2 address computed from public terms | the merchant sweeps it through the factory ([contracts](contracts.md)) |

Both work on every configured EVM chain, for native coins and ERC-20 tokens. `create2`
is offered on a chain only when a factory is configured for it.

`POST /v1/projects`:

```json
{
  "name": "shop",
  "recovery_public_key": "<32-byte Ed25519 key, base64url>",
  "address_source": {
    "type": "bip32",
    "xpub": "xpub..."
  },
  "altcha": {
    "challenge": {
      "parameters": {},
      "signature": "..."
    },
    "solution": {
      "counter": 42,
      "derivedKey": "..."
    }
  }
}
```

With deposit contracts, `address_source` is:

```json
{
  "type": "create2",
  "namespace": "0x<32 bytes>",
  "merchant": "0x<20 bytes>"
}
```

The answer is the project and its first credential. Every request that ends with a new
credential for a project (creation, [pairing](#pairing-one-resource-two-actors),
[recovery](#recovery)) answers with the same two objects:

```json
{
  "project": {
    "id": "prj_...",
    "name": "shop"
  },
  "access": {
    "id": "acc_...",
    "name": "First wallet",
    "permissions": [
      "references",
      "addresses",
      "webhooks",
      "access"
    ],
    "created_at": "2026-12-27T00:00:00Z",
    "token": "prf_..."
  }
}
```

- `id` is unique on the server. A project's `name` is a label and **not** unique; server
  configuration for a project (`[projects.<id>]`) and webhooks refer to the `id`. No route takes
  either: **the bearer token selects the project**.
- `name` is 1–63 lowercase ASCII letters, digits and hyphens, with a letter or digit at both ends.
- `bip32`: `xpub` is the standard BIP-32 text (`xpub…`, mainnet version bytes) of
  `m/44'/60'/<account>'/1`, so any BIP-32 library can produce it. The address of index `i` is its
  non-hardened child `i`. The key must have depth 4 and child number 1: payment addresses get a
  branch of their own, apart from the account's addresses (`…'/0/<index>`).
- `create2`: `namespace` is 32 bytes the Wallet derives from its seed and account number;
  `merchant` is the only address that can sweep and that receives the money. It must not be zero.
- The recovery public key must be a nonweak Ed25519 key. Keep its private key offline.
- A recovery key and an address source belong to one project: using one again is 409
  `project_exists` or 409 `address_source_in_use`, also under another name.
- When the server's `registration` is `invite`, the body also needs `"invite":"inv_..."`, a
  one-time code from the operator (403 `invite_required`, 403 `invalid_invite`,
  409 `invite_used`). When it is `closed`, creation is 403 `registration_closed`. A code sent
  to an `open` server is refused as `invalid_invite` rather than silently ignored.

`GET /v1/project` returns the project of the token:

```json
{
  "id": "prj_...",
  "name": "shop",
  "address_source": {
    "type": "bip32",
    "fingerprint": "sha256:..."
  },
  "next_address_index": 18,
  "chains": [
    {
      "id": "eip155:1",
      "name": "Ethereum",
      "confirmations": 12,
      "assets": [
        {
          "id": "eip155:1/slip44:60",
          "symbol": "ETH",
          "decimals": 18,
          "retain_minimum": "1000000000000000"
        }
      ]
    }
  ],
  "quota": {
    "unpaid": 5,
    "unpaid_limit": 10130,
    "permanent": 13
  },
  "created_at": "2026-12-27T00:00:00Z"
}
```

The `address_source` of a `create2` project:

```json
{
  "type": "create2",
  "namespace": "0x...",
  "merchant": "0x...",
  "terms": [
    {
      "chain": "eip155:1",
      "from_index": 0,
      "factory": "0x...",
      "init_code_hash": "0x...",
      "fee_recipient": null,
      "fee_bps": 0
    },
    {
      "chain": "eip155:1",
      "from_index": 12,
      "factory": "0x...",
      "init_code_hash": "0x...",
      "fee_recipient": "0x...",
      "fee_bps": 100
    }
  ]
}
```

- `fingerprint` is the hex SHA-256 of the last 65 bytes of the serialized `xpub` (chain code, then
  public key), which is all the addresses follow from. It identifies the key without revealing the
  project's addresses to every credential.
- `next_address_index` is the first index never issued: every address the project ever had has a
  lower index. A Wallet can therefore check all of them without Payroof.
- `quota.unpaid` counts unpaid addresses whose `watch_until` has not passed, `quota.unpaid_limit`
  is how many the project may have, and `quota.permanent` the addresses kept for good.
- `terms` are immutable ranges, ordered by configured chain and then `from_index`. The terms of
  index `i` on a chain are those of the range with the highest `from_index` that is not above `i`. The first range of a chain starts
  at 0. When the operator changes the fee or the factory, the next new address opens a new range in the
  same transaction; addresses issued before keep their terms. `fee_recipient` is `null` exactly
  when `fee_bps` is 0.
- The address of index `i` is `keccak256(0xff ‖ factory ‖ salt ‖ init_code_hash)[12..]` with
  `salt = keccak256(abi.encode(keccak256("payroof.deposit.v1"), bytes32 namespace, uint256 i))`.
  [contracts.md](contracts.md) defines the init code. Clients must compute it themselves.
- `retain_minimum` is in the asset's smallest unit; see [the lifetime of an address](#the-lifetime-of-an-address).
- Projects cannot add chains or assets; the deployment configuration defines them.

Future address families (Bitcoin, Tron, TON) are not implemented. New `address_source` types,
namespaced chain and asset identifiers and `destinations[]` are the extension boundary.

## References

`PUT /v1/references/ORDER-42`, empty body:

```json
{
  "reference": "ORDER-42",
  "index": 17,
  "watch_until": "2027-01-02T12:00:00Z",
  "destinations": [
    {
      "chain": "eip155:1",
      "address": "0x..."
    }
  ]
}
```

- The first call answers 201 with a new `index`. While the record exists, every repeat answers
  200 with the same index and the same addresses, also under concurrent calls.
- **Addresses may differ between chains.** Always use the address listed for the chain.
- Every repeat moves `watch_until` of an unpaid address to now + `unpaid_watch_days`. It never
  moves back. `watch_until` is `null` once the address is permanent.
- The index is chosen by the server, never by the client, and is never used again, not even after
  the record is deleted. Indexes may have gaps.
- A chain added to the server later can add a destination to an existing order. An address already
  returned for a chain never changes. A new chain appears once Payroof has recorded the height it
  scans from, so a payment to a returned address is never missed.
- The reference is a case-sensitive opaque identifier (1–128 ASCII letters/digits or `-._~`).

### One address for many payments

A reference is any name of yours, not only an order's: one for a product or a customer has one address
that every payment to it shares. Many small payments are then collected at once, for one network fee,
where an address for each would cost more to collect than it received.

- Call `PUT` before each time you show the address: it is watched for longer, and once paid for good.
- Every transfer is a webhook of its own, told apart by `transfer`. Payroof doesn't know which order it
  is for. Ask each open order for an amount of its own (`0.1`, `0.100001`), and match `amount` with
  `chain` and `asset`.
- Credit a transfer once, and leave one that fits no order to a person.
- Everyone who knows the address sees all payments to it.

New references are refused, while repeats keep working, with:

| Error | Meaning |
|---|---|
| 409 `address_quota_exceeded` | The project has as many unpaid addresses as its quota allows |
| 503 `address_capacity` | The server's shared limit of unpaid addresses is reached |
| 507 `storage_low` | The server is short of disk space |
| 409 `derivation_exhausted` | No index below 2³¹ is left |
| 503 `chains_not_ready` | No chain can be offered yet (a server that just started for the first time) |

## The lifetime of an address

- **Unpaid** addresses are watched until `watch_until`. After that they are deleted, but only once
  every configured chain has a block with a later timestamp that is itself `confirmations` deep, and no
  transfer or webhook of the address is unfinished. Until the deletion the address is watched
  without gaps and `PUT` still returns it.
- **Permanent** addresses are watched for good, on every chain of the project. An address becomes permanent when one
  transfer of at least the asset's `retain_minimum` is confirmed. Smaller transfers are reported by webhook
  but do not keep the address.
- **After the deletion** the same reference gets a **new index and new addresses**. `PUT` is idempotent
  only while the record exists. A payment to the deleted address causes **no webhook**: the money is
  still controlled by the merchant, but only the Wallet's full check finds it. Show a buyer an
  address only while the order can be paid, and call `PUT` again before showing it later.

## Addresses

`GET /v1/addresses?limit=200&cursor=<opaque>` lists where the project was paid, so
a Wallet can find its money quickly:

```json
{
  "items": [
    {
      "chain": "eip155:1",
      "index": 17
    },
    {
      "chain": "eip155:8453",
      "index": 17
    }
  ],
  "next_cursor": "<opaque>",
  "has_more": false
}
```

- One item per (chain, index) on which a transfer of at least `retain_minimum` was confirmed, in the order
  this happened. An item never changes, moves or disappears.
- `next_cursor` is always returned, also with an empty page. Store it: passing it later as `cursor` returns only
  what was added since. It is authenticated and bound to the project (`invalid_cursor` otherwise).
- `limit` is 1–1000 (default 200, at most the server's `address_page`; else `invalid_page`). The route has its own rate limit.
- The list does not contain smaller payments or payments that arrived after an address was
  deleted. For those, check every index below `next_address_index` on-chain.

## Access

`GET /v1/access` lists the live credentials, ordered by creation:

```json
{
  "items": [
    {
      "id": "acc_...",
      "name": "First wallet",
      "permissions": [
        "references",
        "addresses",
        "webhooks",
        "access"
      ],
      "created_at": "2026-10-08T00:00:00Z"
    }
  ]
}
```

Revoked credentials are not listed and bearer secrets are never included (they are deleted
30 days after revocation). A Project holds at most 100 live credentials; creating or delegating (pairing) more is
409 `access_limit` until one is revoked. Recovery is exempt, so the owner can always get back
in to revoke.
`DELETE /v1/access/acc_...` permanently revokes that credential
(204, idempotent). Unknown IDs and IDs of other Projects return 404. Both routes
require `access`.

`POST /v1/access` with `{"name":"Cashier","permissions":["references","addresses"]}`
issues a credential (201):

```json
{
  "id": "acc_...",
  "name": "Cashier",
  "permissions": [
    "references",
    "addresses"
  ],
  "created_at": "2026-10-08T00:00:00Z",
  "token": "prf_..."
}
```

The `token` is returned only in this response and is never listed. `name` is
1-100 bytes with no control characters or surrounding whitespace.
`permissions` must be non-empty, duplicate-free, and a subset of the caller's own
permissions; otherwise 403 `permission_denied`. Malformed bodies, unknown fields
or unknown permissions return 400 `invalid_json`; invalid names or permission
sets return 400 `invalid_name` / `invalid_permissions`. Credentials are also
issued by Project creation, pairing retrieval, and recovery.

## Pairing: one resource, two actors

```text
Requester POST /v1/pairings → id + poll_secret + url
Wallet    GET  url         → inspect untrusted name + requested permissions
Wallet    PUT  url (P)     → explicitly approve for the token's Project, no body
Requester POST url/token (S) → pending, or retrieve exactly one requested token
```

`POST /v1/pairings`:

```json
{
  "name": "Store integration",
  "permissions": [
    "references",
    "webhooks"
  ],
  "altcha": {
    "challenge": {
      "parameters": {},
      "signature": "..."
    },
    "solution": {
      "counter": 42,
      "derivedKey": "..."
    }
  }
}
```

The answer:

```json
{
  "id": "pair_...",
  "name": "Store integration",
  "permissions": [
    "references",
    "webhooks"
  ],
  "status": "pending",
  "expires_at": "2026-10-08T00:05:00Z",
  "url": "https://api.example.com/v1/pairings/pair_...",
  "poll_secret": "pairsec_...",
  "retry_after": 5
}
```

Names follow the same rules as access credential names (1–100 bytes, no control
characters or surrounding whitespace). Permissions must be a nonempty, duplicate-free subset
of the four permissions. Treat the name as **untrusted text**, not an identity.
Viewing the URL does not approve or retrieve anything. `GET` returns the same object without
`url`, `poll_secret` and `retry_after`.

`PUT` requires a live Project credential with `access` that holds every requested
permission (otherwise 403 `permission_denied`), infers the Project from that
token, and accepts no body or Project selector. Only pending, unexpired requests
can be approved. Decline by not approving.

With the poll secret as bearer, `POST /v1/pairings/{id}/token` returns 202
`{"status":"pending","retry_after":5}` with `Retry-After: 5`, or 200:

```json
{
  "status": "approved",
  "project": {
    "id": "prj_...",
    "name": "shop"
  },
  "access": {
    "id": "acc_...",
    "name": "Store integration",
    "permissions": [
      "references",
      "webhooks"
    ],
    "created_at": "2026-10-08T00:01:00Z",
    "token": "prf_..."
  }
}
```

Poll no faster than every `retry_after` seconds. An invalid poll secret returns 401.
The poll secret is returned only at creation and stored hashed.
Retrieval is transactional and single-use, and the approving token must still
be live. Pairing issues **a credential with exactly the requested permissions**.
Metadata status may subsequently be `approved` or `consumed`.

## Recovery

`POST /v1/recovery` begins recovery for the Project of a recovery key. A key owns at
most one Project, so the key alone selects it; an unknown key is `404 not_found`:

```json
{
  "recovery_public_key": "<32-byte Ed25519 key, base64url>",
  "altcha": {
    "challenge": {
      "parameters": {},
      "signature": "..."
    },
    "solution": {
      "counter": 42,
      "derivedKey": "..."
    }
  }
}
```

→ `{"id":"rcv_...","challenge":"<random base64url nonce>","expires_at":"2026-10-08T00:02:00Z"}`

Sign these exact UTF-8 bytes with the corresponding Ed25519 private key, including
the final newline. Origin is the configured `origin`, or one of its configured
`origin_aliases`, **without trailing slash** (the one the client reached):

```text
payroof-recovery-v2\n<origin>\n<id>\n<challenge>\n
```

`PUT /v1/recovery/rcv_...` completes it (no bearer required):

```json
{"signature":"<64-byte Ed25519 signature>","name":"Recovered wallet"}
```

The answer is the project and a new credential with all four permissions, as in
[project creation](#projects).

Project and public key are loaded from the challenge, never selected at completion;
the Project's name is returned only here, after the signature proves the key.
Challenges are origin/Project-bound, expire after 120 seconds, and succeed once
even under concurrent requests. Existing credentials remain valid until revoked;
use the recovered token to inspect and revoke compromised access.

## Webhooks

`POST /v1/webhooks`:

```json
{"url":"https://receiver.example/payroof","events":["seen","confirmed"]}
```

The answer:

```json
{
  "id": "wh_...",
  "url": "https://receiver.example/payroof",
  "events": [
    "seen",
    "confirmed"
  ],
  "created_at": "2026-10-08T00:00:00Z",
  "secret": "whsec_..."
}
```

Store the secret immediately. It is returned once. Events must be nonempty and unique, drawn
from `seen` and `confirmed`; `orphaned` [comes with `seen`](webhooks.md#events). Maximum 10
webhooks per Project.

`GET /v1/webhooks`:

```json
{
  "items": [
    {
      "id": "wh_...",
      "url": "https://receiver.example/payroof",
      "events": [
        "seen",
        "confirmed"
      ],
      "created_at": "2026-10-08T00:00:00Z"
    }
  ]
}
```

`DELETE /v1/webhooks/wh_...` → 204. Unknown IDs → 404. To change
URL/events, create the replacement subscription, then delete the existing one.

The payload, the signature, the order of events and the retries are described in
[Webhooks](webhooks.md).

## Public errors and security

Errors are JSON, including unmatched routes and method failures:

```json
{"error":"invalid_address_source","message":"address_source.xpub: not Base58Check","request_id":"req_..."}
```

| HTTP | Public codes |
|---|---|
| 400 | `invalid_json`, `invalid_request`, `invalid_purpose`, `invalid_altcha`, `invalid_recovery_key`, `invalid_address_source`, `invalid_reference`, `invalid_permissions`, `invalid_name`, `invalid_page`, `invalid_cursor`, `invalid_events`, `invalid_webhook_url`, `unexpected_body` |
| 401 | `unauthorized`, `invalid_signature` |
| 403 | `permission_denied`, `registration_closed`, `invite_required`, `invalid_invite` |
| 404 | `not_found` |
| 405 | `invalid_request` (method not allowed) |
| 408 | `request_timeout` |
| 409 | `conflict`, `project_exists`, `address_source_in_use`, `invite_used`, `address_quota_exceeded`, `altcha_replayed`, `derivation_exhausted`, `pairing_unavailable`, `pairing_approver_revoked`, `webhook_limit`, `access_limit` |
| 410 | `pairing_expired`, `pairing_consumed`, `recovery_challenge_expired`, `recovery_consumed` |
| 413 | `body_too_large` |
| 429 | `rate_limited`, `slow_down` (with `Retry-After: 5`) |
| 500 | `internal`, `persisted_data_invalid` |
| 503 | `database_unavailable`, `worker_unready`, `pairing_capacity`, `address_capacity`, `chains_not_ready` |
| 507 | `storage_low` (creation is paused to keep a disk reserve), `storage_full` (nothing was written; retry) |

Framework query/path rejections retain their HTTP status and use `invalid_request`.
Branch on the status and `error`: `message` is for people. For a refused field it names the field
and the reason. Error responses never expose SQL, keys,
or stack traces. Request IDs support log correlation.

* Bearer tokens are opaque, hashed at rest, revocable, and Project-scoped. They
  alone select the project. Permission corruption fails closed.
* Webhook secrets are encrypted at rest with per-webhook authenticated context.
* Production requires HTTPS origin/RPCs. Webhooks require HTTPS on port 443,
  public DNS addresses, no credentials/fragments, no redirects/proxy inheritance;
  every attempt validates DNS and pins the connection addresses against rebinding.
  An operator may send webhooks through a relay, which applies the same rules.
* Only configured native/ERC20 assets are scanned. Worker state and observed transfers
  are durable in SQLite. Canonical block checks handle reorgs.
* Public proof-of-work, durable replay protection, bounded bodies/concurrency,
  rate/capacity limits, and 15-second HTTP request deadlines are enforced. Rate limits count per
  project for authenticated requests and per client address otherwise (IPv6: per /64), and per
  route class, never per request path or method text, so a client cannot mint counters.
* Only explicitly configured trusted proxy CIDRs can supply client IP forwarding.
  Do not log Authorization/poll secrets or expose untrusted names as HTML.
