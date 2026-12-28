---
title: Configuration
description: 'The Payroof configuration file: chains, RPC endpoints, address quotas, limits and retention.'
---

# Configuration

Payroof reads one TOML file, passed as the only argument.
[`config/payroof.example.toml`](../config/payroof.example.toml) is a deployment that watches the
same networks, coins and tokens Payroof Wallet starts with (Ethereum, Base, Polygon,
Arbitrum, BNB Smart Chain: native coins, USDC, USDT, WETH). **Payroof watches exactly
the assets listed**; nothing can be added at runtime.
[`config/payroof.local.toml`](../config/payroof.local.toml) targets a local Anvil chain
(`http://127.0.0.1:8545`) in development mode.

## File keys

Unknown keys are rejected.

| Key | Purpose |
|---|---|
| `bind`, `origin` | Listen address and the public origin clients use |
| `origin_aliases` | Other origins this server is reached at; recovery signatures may name them |
| `database` | SQLite URL; its directory must be writable |
| `development` | Allows HTTP origins/RPCs and private webhook targets. **Never in production** |
| `trusted_proxies` | CIDRs whose forwarding headers set the client IP |
| `registration` | Who may create a project: `"open"` (default), `"invite"` or `"closed"`; see [Registration](#registration) |
| `invite_hashes` | SHA-256 (hex) of the one-time codes that `invite` accepts |
| `[[chains]]` | `id` (`eip155:<n>`), `name` (display, 1-40 chars), `rpc` (a URL or a list of URLs, see [RPC endpoints](#rpc-endpoints)), `confirmations`, optional `poll_interval_ms`, optional `max_concurrency`, optional `start_height` (default: the head at first run), optional `create2_factory` |
| `[[chains.assets]]` | `id` (`eip155:<n>/slip44:<coin>` or `eip155:<n>/erc20:<contract>`), `kind`, `symbol`, `decimals`, `retain_minimum`. At most one `native` asset per chain. |
| `[addresses]` | How long unpaid addresses are watched and how many there may be; see [Addresses](#addresses) |
| `[create2]` | The fee of deposit contracts; see [Deposit contracts](#deposit-contracts) |
| `[projects."prj_..."]` | Settings of one project; see [Projects](#projects) |
| `[limits]` | Rate, body, concurrency and capacity limits; omitted keys keep the defaults below |
| `[retention]` | How long delivery history and revoked credentials are kept; see [Retention](#retention) |

## Addresses

A confirmed transfer of at least the asset's `retain_minimum` keeps its address for good.
Every other address is watched for `unpaid_watch_days` after the last `PUT` and then deleted,
once every configured chain has moved past that time (see
[the lifetime of an address](http-api.md#the-lifetime-of-an-address)).

`retain_minimum` is required for every asset, in the asset's smallest unit (a decimal string
or an integer, above zero). The example configuration uses about one US dollar.

> [!WARNING]
> Permanent addresses are never deleted. A low `retain_minimum` lets anyone grow
> your database for good, cheaply: paying `retain_minimum` to their own project's address costs
> them only the fees, since the money stays theirs. Keep it high enough to hurt, and review it
> when prices change.

| Key in `[addresses]` | Default | Meaning |
|---|---|---|
| `unpaid_watch_days` | 7 | Days an unpaid address is watched after the last `PUT` (1-3650) |
| `project_unpaid` | 10000 | Unpaid addresses a project may have ... |
| `per_permanent` | 10 | ... plus this many per permanent address it has |
| `server_unpaid` | 5000000 | Unpaid addresses on the whole server, expired ones awaiting deletion included |
| `reserved_percent` | 20 | Share of `server_unpaid` that new projects cannot use (0-99) |
| `reserved_after_permanent` | 100 | Permanent addresses from which a project may use that share |
| `min_free_bytes` | 1073741824 | Below this much free disk, no address and no project is created (507 `storage_low`) |

An unpaid address takes roughly 140 bytes, so 5,000,000 of them are about 700 MB. The log
warns when a project or the server reaches 80% of its limit, and every 10 minutes reports the
counts, the oldest expired address and the chain that holds deletion back. **A chain that is
stopped or behind holds back every deletion**, so remove a dead chain from the configuration.

## Registration

`open` lets anyone who solves the proof of work create a project. `closed` refuses all of
them. With `invite`, run `payroof invite`: it prints a code and its hash. Give the code to one
person and add the hash to `invite_hashes`; each code creates one project, ever.

## Deposit contracts

`create2` projects are offered on the chains that have a `create2_factory`. The
[five deployments](contracts.md#mainnet-deployments) use the same address. Deployment is
separate from activation: **keep it disabled pending independent review**. See the
[remaining checks](contract-review.md#release-gates). Payroof checks the exact
factory runtime and the `DEPOSIT_CODE_HASH` getter before offering the chain, including after
a restart. It repeats this check on the first scan step after a minute. Verification expires
after twice the longer of a minute and the chain's polling interval.

```toml
[create2]
fee_recipient = "0x..."   # required when any fee is above 0
default_fee_bps = 0       # basis points, at most 500
```

- A changed fee or factory applies to new addresses only. Addresses already handed out keep
  their terms for good.
- While a new factory is pending, the old one stays in use **only** if it also passes the current
  checks. With no matching factory, new `create2` destinations on that chain are withheld.
  Existing watches are kept. A pending backfill that needs a stored factory waits for verification.
- A factory cannot be removed from a configured chain once addresses use it. Removing the
  whole chain is allowed.

## Projects

`[projects."prj_..."]` names a project by the `id` that its creation returned. An unknown id,
or `fee_bps` on a `bip32` project, stops the server at startup.

| Key | Meaning |
|---|---|
| `trusted` | May use the reserved share of `server_unpaid` (default `false`) |
| `unpaid_quota` | Replaces the computed quota |
| `fee_bps` | Fee of this `create2` project instead of `default_fee_bps` |

## Adding and removing chains

A new chain records its start height first, then watches every existing address on it, in
batches that survive restarts. It is offered in `PUT` once the height is saved. A chain that
gets its first `create2_factory` pauses scanning until the same is done. Nothing is deleted
while a chain is being filled in. A removed chain is no longer scanned or offered and no
longer holds back deletions; adding it again fills it in again.

## RPC endpoints

`rpc` is a single URL or a list in priority order, at most 8, all HTTPS
outside development:

```toml
[[chains]]
id = "eip155:1"
name = "Ethereum"
rpc = ["https://eth-provider.example/v2/YOUR_KEY", "https://ethereum.publicnode.com", "https://eth.drpc.org"]
poll_interval_ms = 6000   # optional
max_concurrency = 8       # optional
confirmations = 12
```

- Payroof uses the first healthy endpoint. A rate limit (HTTP 429, 403, 401, JSON-RPC
  `-32005`/`-32029` or an error mentioning "rate limit", "exceeded" or "capacity"), a 5xx
  response, a timeout or an invalid response puts that endpoint into a cooldown (5 s,
  doubling per consecutive failure up to 2 minutes, or longer if the server sends
  `Retry-After`) and the request is retried on the next endpoint. After the cooldown the
  earlier endpoint is preferred again. An endpoint that serves another chain id is rejected.
- Requests of one scan step stay on one endpoint unless it fails. A head more than 32
  blocks below the highest one seen is treated as a lagging node and ignored.
- When all endpoints are cooling down the chain waits for the first one to recover and
  `/readyz` reports not ready; the log shows one line per state change.
- Put a provider URL with an API key first and public endpoints after it. URLs are
  secrets: logs and errors show only `scheme://host`. Keep keys out of version control.
- `poll_interval_ms` (100-300000) is the pause between checks for a new block. Default by
  chain id: Ethereum (`eip155:1`) 6000, BNB Smart Chain (`eip155:56`) 1500, Arbitrum One
  (`eip155:42161`) 1000, anything else (including Base and Polygon) 2000. While the head is
  unchanged a poll is a single `eth_blockNumber`. A block near the head costs about four requests
  (parent check, block, one `eth_getLogs` for all tokens, canonical re-check) plus one
  receipt per transaction paying a watched address.
- `max_concurrency` (1-32, default 8) is the most requests in flight at once while catching
  up. A step then observes up to 100 blocks: they are fetched concurrently, token logs of
  the older blocks come from one `eth_getLogs` per block range, and the result is checked
  and committed in order. The scanner halves the concurrency itself while endpoints answer
  with rate limits or errors and raises it again afterwards, so the value is a ceiling.
  Lower it for a provider with a tight per-second quota; raise it (and list several
  endpoints) for a fast node. Expect roughly `max_concurrency / latency` blocks per second
  (about 30-50 per second on remote endpoints at the default).

## Webhook relay

By default webhooks go straight to their receivers, which therefore see this server's IP
address. `relay` sends them through a service of yours instead:

```toml
relay = "https://relay.example.com"
```

It must be HTTPS, and `PAYROOF_RELAY_TOKEN` must be set. [Hide the server
address](operations.md#hide-the-server-address) shows how to run one.

## Limits

Defaults (all validated at startup; a zero, negative or excessive value is rejected):

| Key in `[limits]` | Default | Meaning |
|---|---|---|
| `project_per_minute`, `pairing_per_minute`, `recovery_per_minute`, `challenge_per_minute` | 3, 5, 5, 10 | Per client: project creation, pairing creation, recovery routes, ALTCHA challenges |
| `public_per_day` | 30 | Per client: project and pairing creations per day |
| `reads_per_minute`, `mutations_per_minute`, `allocations_per_minute` | 300, 30, 120 | Per project (per client without a live credential): GET requests, POST/DELETE requests, PUT requests |
| `address_reads_per_minute` | 120 | Per project: requests of the address feed |
| `server_allocations_per_minute` | 6000 | New addresses over all projects; repeats do not count |
| `general_body`, `pairing_body`, `project_body` | 16384, 2048, 32768 | Maximum request body in bytes |
| `concurrency`, `project_concurrency`, `pairing_concurrency`, `allocation_concurrency` | 64, 8, 8, 32 | In-flight requests overall and for project creation, pairing creation and reference allocation |
| `pairing_capacity` | 10000 | Live pairing requests |
| `address_page` | 1000 | Maximum `limit` of the address feed (1-1000) |
| `rate_limit_entries` | 100000 | Clients counted at once; when full, new clients share one counter per route class |

A client is an IPv4 address or an IPv6 /64. Rate limits are kept **in memory**: they belong to
one server process and start again after a restart.

## Retention

A maintenance worker deletes in small batches, each walking an index, so cleanup never holds
the writer for long.

| Key in `[retention]` | Default | Meaning |
|---|---|---|
| `delivery_days` | 14 | A webhook event is retried until this many days after it happened, then given up. Finished deliveries and their events are deleted after the same time. |
| `revoked_access_days` | 30 | Revoked access credentials are deleted this many days after revocation. |

Always pruned, not configurable: unpaid addresses (above); transfers that are confirmed or
orphaned, older than the newest 1,024 blocks of their chain and owed to no receiver (orphaned
ones are kept at least a day); expired pairings and recovery challenges; proof-of-work replay
records; old block hashes. Projects, permanent addresses and their terms are kept for good.
Payroof is not a payment archive: keep your order and payment history in your own system.

## Environment

| Variable | Purpose |
|---|---|
| `PAYROOF_MASTER_KEY` | Encrypts webhook secrets at rest |
| `PAYROOF_CURSOR_KEY` | Authenticates pagination cursors |
| `PAYROOF_ALTCHA_KEY` | Signs proof-of-work challenges |
| `PAYROOF_RELAY_TOKEN` | The token shared with the relay. Set it only together with `relay` |
| `RUST_LOG` | Log filter, e.g. `info` (JSON logs on stdout) |

Each key is 32 random bytes in hex (`openssl rand -hex 32`). Keep them, and the
database, backed up together: losing a key makes encrypted webhook secrets
unrecoverable.
