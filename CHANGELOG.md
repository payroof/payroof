# Changelog

All notable changes to this project are documented in this file. The format is based
on Keep a Changelog, and this project adheres to Semantic Versioning.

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
