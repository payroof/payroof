# Changelog

All notable changes to this project are documented in this file. The format is based
on Keep a Changelog, and this project adheres to Semantic Versioning.

## [0.13.2] - 2026-12-29

The API, the webhook format and the database are unchanged.

### Added

- The guide, which the server carries at `/llms.txt`, explains how many small payments share one
  address, so that they are collected for one network fee.

## [0.13.1] - 2026-12-28

### Changed

- The container image is published as soon as the checks pass, without waiting for the macOS
  archives. 0.13.0 was tagged but never published: this is the first release with its changes.

## [0.13.0] - 2026-12-28

The API under `/v1`, the webhook format and the database schema are unchanged from 0.12.0.

### Added

- Webhooks can go through a relay, so that receivers do not learn the server's IP address. Set
  `relay` and `PAYROOF_RELAY_TOKEN`. The relay is a Cloudflare Worker (`relay/`) or the new
  command `payroof relay` on another machine. Without `relay`, webhooks are sent directly as
  before.

### Fixed

- A webhook receiver given as a public IPv6 address is reached. Its brackets were taken for a
  part of the name.

## [0.12.0] - 2026-12-28

The API under `/v1`, the webhook format and the database schema are unchanged from 0.11.0.

### Added

- The server has a home page. `/` shows it to browsers and gives the plain-text guide to
  curl and Wget; `/llms.txt` is the guide for coding agents. Both name the server's `origin`.

### Removed

- `site/build.sh`. The page and the API share one origin, so there is nothing to build or
  to host next to the server.

### Changed

- The example configurations call the database `payroof.db`. To keep yours, leave `database`
  as it is or rename the file while Payroof is stopped.

## [0.11.0] - 2026-12-27

The HTTP API, webhook format and database schema are unchanged from 0.10.0.
Keep your database and keys.

### Breaking

- Each chain can have at most one `native` asset. Previously, multiple native asset IDs
  caused one payment to be reported under each ID.
- The Rust scanner reads health with the checkpoint. `ScanState.healthy_marked` is gone.

### Fixed

- A node behind the checkpoint no longer causes false `orphaned` webhooks. The scanner
  checks block numbers and does not reuse a failed tip check on the next poll.
- A missing, malformed or mismatched native receipt stops the scan before the payment
  can be skipped. A removed log in a range triggers a fresh lookup by block hash.
- Block and log requests share `max_concurrency`. A late RPC success cannot cancel a
  newer cooldown or bypass chain verification, and concurrent failures respect `Retry-After`.
- Long polling intervals no longer cause healthy scanners to fail readiness checks.

### Changed

- The scanner decodes blocks as they arrive, keeps only headers and potential payments,
  and looks up native and token recipients together.

## [0.10.0] - 2026-12-27

A simpler HTTP API. There is no compatibility with 0.9: start with an empty database, and update
Wallet to 0.8.0 and Stor to 0.6.0.

### Breaking

- The token selects the project, and no route names it: `/v1/project`,
  `/v1/references/{reference}`, `/v1/addresses`, `/v1/access` and `/v1/webhooks` replace
  `/v1/projects/{project}` and the routes below it.
- `POST /v1/projects` takes `name`, `recovery_public_key` and one `address_source`: either
  `{"type":"bip32","xpub":"xpub..."}`, the standard BIP-32 text, or
  `{"type":"create2","namespace":"0x...","merchant":"0x..."}`. They replace `project`,
  `recovery_key`, `mode`, `watch_root` and `create2`.
- `GET /v1/project` answers with the same `name` and `address_source`. `quota.limit` is now
  `quota.unpaid_limit`, and the ranges in `terms` no longer repeat the merchant.
- Creation, pairing and recovery answer with the same two objects: `project` (`id`, `name`) and
  `access` (`id`, `name`, `permissions`, `created_at`, `token`).
- `POST /v1/pairings` answers with the pairing itself, plus `url`, `poll_secret` and
  `retry_after`. `POST /v1/recovery` takes `recovery_public_key` and answers with `expires_at`.
- Every list has its entries in `items`. Pages continue with `next_cursor`.
- Webhook bodies have `project_id` instead of `project`, and `block.height` is a number.
- `PUT /v1/references/{reference}` no longer returns `project`.
- Error codes: `invalid_address_source` replaces `invalid_watch_root`, `invalid_create2` and
  `unsupported_family`; `address_source_in_use` replaces `watch_root_in_use` and
  `namespace_in_use`; `invalid_name` replaces `invalid_project`; `forbidden` is gone.

### Changed

- The `message` of a refused field names the field and the reason, for example
  `address_source.xpub: not Base58Check`.
- `POST /v1/webhooks` also returns `created_at`.

## [0.9.1] - 2026-12-26

The server, its API and the contracts are the same as in 0.9.0.

### Added

- The documentation site serves the plain-text guide for coding agents at
  <https://payroof.github.io/payroof/llms.txt>.

### Changed

- The documentation, the example prompts and the home page in `site/` name no particular
  server. `site/build.sh SITE_ORIGIN API_ORIGIN OUTPUT_DIR` builds the page for your domains.

## [0.9.0] - 2026-12-26

### Breaking

- Use only the Solidity 0.9.0 deployment with Wallet 0.7.0. Both compiled contracts include
  the compiler version in their CBOR trailer. See [current deployments](docs/contracts.md#mainnet-deployments).
- Share the bounded ERC-20 balance probe between deposits and merchant accounting.
  A missing or truncated merchant balance now reverts with `BalanceUnavailable()`.
  The payout and fee rules are unchanged.

## [0.8.0] - 2026-12-26

### Added

- Deployed the deterministic factory to Ethereum, Base, Polygon, Arbitrum One and BNB Smart
  Chain. [Receipts and verification](docs/contracts.md#mainnet-deployments) are available
  for each network. This does not enable customer payments in the example configuration.

### Breaking

- The `create2` factory and deposit addresses changed. Use Wallet 0.6.0 with this build.
  Only the current bytecode is supported. See the [contract review](docs/contract-review.md).
- Invalid terms now revert during prediction. Nested batches are rejected, and automatic
  fee attempts are bounded and isolated from the merchant payment.
- Rust callers of `records::offered` must pass the application handle instead of just the
  configuration, so it can check the current process's factory verification.

### Security

- Verify the factory runtime as well as the deposit hash, including after restart. Check the
  proxy and deployed runtime during deployment. Require transient storage at factory creation.
- Pin Solidity 0.8.39, check full-width fee arithmetic and exact token debits, and test the
  scanner and sweeps against Docker Anvil. Added Forge lint and Slither in CI.

## [0.7.0] - 2026-12-26

### Breaking

- The database is a new schema (one migration). A database of 0.6.x or older is not migrated: start with an empty one.
- Payroof is no longer an archive. An unpaid address is deleted after `unpaid_watch_days` (default 7) from the last `PUT`, once every chain has moved past that time; the same reference then gets a new index and new addresses. A payment to a deleted address causes no webhook. Transfers are deleted when no reorg can reach them and no webhook is owed.
- Removed routes: `.../paths`, `.../holdings`, `.../holdings/{asset}/addresses`, `.../references/{reference}/transfers`. Webhooks are the only source of payment events.
- Permissions are `references`, `addresses`, `webhooks`, `access`. `paths` and `holdings` are gone.
- `POST /v1/projects` takes `mode` (`bip32` or `create2`) and `watch_root` (one object) or `create2`. Project ids are `prj_...`. The project view changed: `mode`, `next_address_index`, `quota`, `retain_minimum` per asset.
- `PUT` returns `index`, `watch_until` and one destination per chain; addresses may differ between chains.
- Webhook payloads gained `index` and `block.time`. An event is retried for 14 days without an attempt limit; a refused event delays only its own transfer, and an unavailable receiver is paused (up to 1 hour).
- Configuration: `retain_minimum` is required for every asset. `limits.paths_per_minute` and `limits.path_page` are gone.

### Added

- A documentation site, <https://payroof.github.io/payroof/>, with new guides for getting started and webhooks.
- A home page for a server, with its source in `site/`, and a prompt that lets an AI agent add payments to a project.
- `create2` projects: every address is a deposit contract at a CREATE2 address, swept by the merchant, with an optional fee (`[create2]`, `create2_factory`). See `docs/contracts.md`. The contracts are not audited.
- `GET /v1/projects/{project}/addresses`: the (chain, index) pairs that were paid, with a cursor for later synchronisation.
- Quotas of unpaid addresses per project and server, a reserve for proven and trusted projects, `[projects."prj_..."]` settings, and `server_allocations_per_minute` and `address_reads_per_minute` limits.
- `registration = "open" | "invite" | "closed"` and `payroof invite`.
- A disk reserve (`min_free_bytes`, 507 `storage_low`); a full disk answers 507 `storage_full` and loses nothing.
- Adding a chain or a first factory fills in the existing addresses, resumably.
- `examples/loadtest.rs`, and contract tests in CI.

### Changed

- The example configuration lists new public RPC fallbacks, checked for full blocks, receipts and `Transfer` logs.
- SQLite commits are synced to disk (`synchronous=FULL`), so a power cut cannot give one address to two orders.
- Rate limits are counted in memory (per project, or per client address, IPv6 by /64) instead of in the database.

## [0.6.0] - 2026-12-21

Breaking: the database schema is one clean migration (`migrations/0001_initial.sql`); a database created by 0.5.x is not migrated and must be recreated. Webhook delivery semantics changed (see Fixed and Changed).

- Added the payer: every transfer records `from` (ERC-20: the `Transfer` log's first indexed topic; native: the transaction's `from`). It is a field of every webhook payload and of each item of the transfers listing.
- Added the holdings index (permission `holdings`, now also on initial and recovered credentials). The scanner records what leaves the watched addresses in the same block pass (token `Transfer`s out of them; native transactions they sent, as value plus `gasUsed * effectiveGasPrice` plus the OP-stack `l1Fee`, a reverted one costing only its fee; receipts only for transactions to or from a watched address) and applies incoming transfers and these movements to per-address balances only when the block is `confirmations` deep, in the transaction that advances the checkpoint, so a crash replays them and a reorg before confirmation never touches a balance (a reorg that reaches an applied movement stops the scanner like one that reaches a confirmed transfer). A per-asset aggregate is maintained with them. New `GET /v1/projects/{project}/holdings` (total, address count, applied height per asset, O(assets)) and `GET /v1/projects/{project}/holdings/{asset}/addresses` (positive balances, largest first, keyset-paged through the partial index `holding_rank`; address, derivation index, reference, exact balance, `approximate`, up to 8 payers). Balances are 32-byte big-endian blobs so the index sorts numerically; spending beyond what was seen clamps to zero and flags the row approximate. Cursors now carry an opaque position (paths cursors keep their values) and may be 512 bytes long. New error `invalid_asset`.
- Fixed: an `orphaned` retraction was queued only for webhooks that had been *sent* the latest `seen`. A receiver that was sent the first `seen`, whose transfer was orphaned, seen again (second `seen` still pending) and orphaned again never got the second retraction. `orphaned` is now queued for every webhook that has a `seen` delivery (delivered or pending, not given up) without an `orphaned` after it. A pending `seen` is no longer deleted on a reorg: the receiver gets it, then its `orphaned`, in order.
- Fixed: events could be delivered out of order, and a dead receiver with a deep queue starved the others (its due rows kept filling the batch). Deliveries to one webhook are now sent strictly in order, one at a time; a failed attempt backs the whole webhook off (10 s doubling to about 48 min, with jitter) and the schedule lives on the webhook (`webhooks.next_attempt_at`), so a tick serves at most 32 receivers and 10 deliveries each, however many are queued. A delivery given up (20 failed attempts, 14 days, or unreadable) stops blocking the ones behind it.
- Fixed (security): rate-limit buckets included the request path and the HTTP method as sent, so a client could spread requests over endless paths (`PUT /v1/recovery/<anything>`) or custom methods, never reach a limit and fill the counter table until every new client got 429. Buckets now come from a fixed set of route classes.
- Fixed: the capacity check of live pairings read every expired pairing waiting for retention.
- Added a per-project cap of 100 live access credentials (409 `access_limit`; recovery is exempt so the owner can always get back in), and deletion of credentials 30 days after revocation.
- Scaling: retention worker (`src/maintenance.rs`) deletes, in batches of 1,000 through age-ordered indexes, expired pairings, recovery challenges, proof-of-work records and rate-limit counters (previously a full-table `DELETE` of each every second), finished deliveries and their events after `retention.delivery_days` (default 14), and revoked credentials. Undelivered deliveries older than that are given up. New config section `[retention]`.
- Scaling: the scanner looks up all destination addresses of a window of blocks with one indexed query instead of one per transaction; a transfer is inserted and its id read back in one statement; confirmation is one `UPDATE ... RETURNING`; `confirmed_sequence` is indexed for paid references only; `allocated_sequence` (always `address_index + 1`) and its index are gone; indexes for access, webhooks, pairing, recovery and event ages were added. `tests/query_plans.rs` asserts the plan of every hot query on a populated database.
- SQLite: 6 pooled connections, 8 MiB page cache each, memory-mapped reads, WAL size limit, incremental auto-vacuum with bounded vacuuming after pruning, hourly `PRAGMA optimize`.
- Refactor: the scanner, delivery, workers and HTTP middleware are split into small modules (see `docs/architecture.md`). Behavior is unchanged apart from the items above.
- Dependencies updated to their latest releases: tokio 1.55.0, serde 1.0.230 (1.0.229 was yanked), serde_json 1.0.157, chrono 0.4.46, getrandom 0.4.4, tracing 0.1.45, tracing-subscriber 0.3.24. The container base image is `rust:1.100.1-alpine3.25`.
- Documentation: README rewritten with an animated header and diagrams; docs updated for the above.

## [0.5.0] - 2026-12-08

- Fixed: approving a pairing now requires the approving credential to hold every permission the pairing requests (403 `permission_denied` otherwise), as creating access directly already did. Before, a credential with only `access` could approve a pairing for `webhooks`, `paths` or `references`.
- Fixed: requests whose bearer token is not a live credential are rate limited by client IP. Before, every distinct `Authorization` value counted as its own identity, so one client could fill the rate-limit table (`rate_limit_entries`) and make every new client receive 429 for several minutes.
- Webhook delivery isolates receivers: up to 8 webhooks are served at once, each in order and at most 10 events per pass, and a receiver that fails is not tried again for its other events until the next pass. A slow or unreachable endpoint no longer delays other projects' webhooks. A stored delivery that cannot be read (corrupt payload or secret) is marked failed and logged instead of halting all deliveries.
- Indexes for the due-delivery query (run every second) and the unconfirmed-transfer query (run on every committed block), which scanned their whole tables. Applied automatically at startup.
- Added `GET /v1/projects/{project}/references/{reference}/transfers` (permission `references`): a reference's transfers with their state (`seen`, `confirmed`, `orphaned`), ordered by block height, at most 1000, so an order can be reconciled without webhooks.
- Added the `orphaned` webhook event. A reorg that removes a `seen` transfer now emits it, delivered to the webhooks that were actually sent that transfer's latest `seen`; it needs no separate subscription. A transfer observed again after a reorg emits a new `seen`. Migration `0003` rebuilds `transfer_events` (a transfer can now have several events of one kind) and adds the index for the listing; it runs outside a transaction, as SQLite requires for a table rebuild.

## [0.4.0] - 2026-12-04

- The container image is multi-architecture: `linux/amd64` and `linux/arm64` (Apple Silicon, ARM servers). The release and CI builds run each architecture natively, and the two are published as one manifest under the version tag and `latest`.
- Rust moves to 1.100.1 (toolchain, container base image and minimum supported Rust version, now 1.100).
- Dependencies are updated to their latest releases: altcha 1.1.0, tokio 1.54.1, sqlx 0.9.1, toml 1.2.3, sha2 0.11.3, anyhow 1.0.105, url 2.5.9, zeroize 1.9.2 and flate2 1.1.11 (dev). Transitive dependencies are refreshed in `Cargo.lock`.

## [0.3.2] - 2026-11-20

- Old block hashes are deleted. Earlier releases kept a row in `chain_blocks` for every block ever scanned, although only the newest ones are read (to detect a reorg), so an idle instance watching five chains grew by about 150 MB a day (2.8 GB in under three weeks). Each commit now keeps the newest 1024 hashes per chain (never fewer than the chain's `confirmations`) and deletes at most 5000 older ones, so an existing backlog drains in short transactions while scanning continues. The freed pages are reused; run `VACUUM` once with the service stopped to shrink an existing database file.
- Reorg handling, confirmations and the scan checkpoint are unchanged.

## [0.3.1] - 2026-10-28

- RPC responses are requested gzip-compressed (`Accept-Encoding: gzip`) and decompressed transparently. Full blocks, fetched whenever a native coin is watched, shrink about 3-10x on the wire (measured on public endpoints: Base 279 KiB to 67 KiB, Polygon 183 KiB to 30 KiB, BNB Smart Chain 72 KiB to 27 KiB per block); endpoints that do not compress are unaffected. The 8 MiB response limit applies to the decompressed body, so a small compressed reply cannot inflate past it.
- Webhook deliveries are unchanged: they do not advertise compression.

## [0.3.0] - 2026-10-26

- Much faster catch-up on remote RPC endpoints. A scan step now observes up to 100 blocks (was 20): the blocks are fetched concurrently (up to `max_concurrency` requests in flight, default 8, per chain, range 1-32), checked against each other by `parentHash` and against the last committed block, verified once against the canonical chain at the window's newest block, and committed in order in transactions of up to 25 blocks. Receipts of native transfers are fetched concurrently too. Measured against the public Arbitrum One endpoint: about 26-28 blocks/s (was about 2.7 blocks/s with the sequential scanner).
- Token logs for the older blocks of a window come from a single `eth_getLogs` over the block range; each log's `blockHash` must match the fetched block, otherwise that block's logs are asked for by block hash. A range the node refuses (result-count or block-range limits, including providers that report them with the rate-limit code -32005) is split and remembered, without cooling the endpoint down. The newest 4 blocks and single-block steps still use one `eth_getLogs` by block hash.
- When endpoints push back (429, timeouts, outages) the scanner halves its concurrency and grows it again by one request per clean step. A burst of concurrent failures on one endpoint counts as a single incident for its cooldown. Failover, redacted URLs and the idle path (one `eth_blockNumber`) are unchanged.
- Reorg handling, confirmations and the atomic commit of transfers, events, webhook deliveries and the checkpoint are unchanged. If a block of a window does not chain to the previous one or is not available yet, the blocks before it are committed and the rest is fetched again.

## [0.2.1] - 2026-10-26

- A block below the reported head that the node cannot return yet (load-balanced providers announce a head before every backend has it) is retried on the next poll, preferably on another endpoint, instead of marking the chain unhealthy and briefly failing `/readyz` with 503. It is reported as an error only if it stays unavailable for 60 s.

## [0.2.0] - 2026-10-26

- Several RPC endpoints per chain: `rpc` accepts a URL or a priority-ordered list. Rate limits (HTTP 429/403/401, JSON-RPC -32005/-32029 and "rate limit"/"exceeded"/"capacity" errors), 5xx and timeouts cool an endpoint down with exponential backoff (honouring `Retry-After`) and the request moves to the next endpoint; recovered endpoints are preferred again. Existing single-URL configs keep working.
- RPC URLs are redacted to scheme and host in logs, errors and `Debug` output, since they usually embed API keys.
- Far fewer RPC requests: per-chain `poll_interval_ms` (defaults near half the block time: Ethereum 6 s, BNB Smart Chain 1.5 s, Polygon and Base 2 s, Arbitrum 1 s, other chains 2 s) instead of polling every 500 ms; an unchanged head costs one `eth_blockNumber`; the chain id is verified once per endpoint; blocks are fetched with full transactions only when a native asset is watched; one `eth_getLogs` per block covers all watched tokens; catch-up observes up to 20 blocks per step.
- A head far below the highest one seen (a lagging node) is ignored instead of triggering reorg handling.
- When every endpoint is cooling down the chain loop waits for the first recovery; failures are logged once per state change instead of on every retry.
- Worker heartbeats are written at most every 20 seconds (immediately on a health change), cutting idle SQLite writes; `/readyz` accepts heartbeats up to 90 seconds old (was 60). The database now uses `PRAGMA synchronous=NORMAL` with WAL.

## [0.1.0] - 2026-10-25

- First public release.
- Watch-only payment addresses derived from public BIP-32 watch roots, one per reference.
- Multichain scanning of configured native coins and ERC-20 tokens on EVM chains, with confirmations and reorg handling.
- HMAC-signed `seen` and `confirmed` webhooks with retries and SSRF protection.
- Per-project scoped access credentials, Wallet pairing and Ed25519 recovery.
- ALTCHA proof of work, rate limits and request bounds.
- Single static binary with SQLite; Docker image, Homebrew tap and prebuilt binaries.
