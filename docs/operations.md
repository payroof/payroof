# Operations

## Docker

```sh
cp config/payroof.example.toml payroof.toml   # then set origin; review RPCs and assets
export PAYROOF_ALTCHA_KEY=$(openssl rand -hex 32) \
       PAYROOF_CURSOR_KEY=$(openssl rand -hex 32) \
       PAYROOF_MASTER_KEY=$(openssl rand -hex 32)
docker compose up -d        # pulls ghcr.io/payroof/payroof:<version>, or add --build
curl -fsS http://127.0.0.1:8080/readyz
```

[`compose.yaml`](../compose.yaml) runs the image read-only, without capabilities or
privilege escalation, as UID 10001, with the database on a named volume. The image is
a `scratch` image holding only the static binary and CA certificates. The config is
mounted at `/etc/payroof/payroof.toml`.

## Health and shutdown

- `GET /healthz` reports liveness; `GET /readyz` reports readiness, which requires
  the database, every chain scanner and the delivery worker to be current: healthy
  with a heartbeat younger than 90 seconds. Workers write heartbeats about every 20
  seconds (immediately when health changes), not on every poll.
- The binary's `healthcheck [URL]` command probes readiness; the image uses it.
- A receiver that is down does not make Payroof unready; its deliveries wait in the queue (and
  are given up after 20 attempts or `delivery_days`).
- `SIGTERM` turns readiness off, drains HTTP requests, then stops the workers.
- The schema is applied at startup from [`migrations/`](../migrations).

## RPC providers and rate limits

Public RPCs rate limit shared clients. List several endpoints per chain (see
[RPC endpoints](configuration.md#rpc-endpoints)), preferably your own provider first.
Log lines to expect: `RPC endpoint cooling down` (warning, once per outage, with the
host only), `RPC endpoint recovered`, and one `scanner unavailable` error per state or
error change while a chain is unready. Persistent `all RPC endpoints unavailable` means
every listed endpoint is limiting or down: add endpoints, raise `poll_interval_ms`, or
use a paid plan.

Catch-up: a chain that is far behind fetches up to 100 blocks per step with up to
`max_concurrency` requests in flight (see [RPC endpoints](configuration.md#rpc-endpoints)),
so the backlog shrinks at tens of blocks per second on remote endpoints. Rate limits make the
scanner slow itself down (visible as `RPC endpoint cooling down` warnings); if they persist,
add endpoints or lower `max_concurrency`. Every block is still chained by `parentHash` and
committed in order, and reorgs are handled exactly as at the head.

## Database

The SQLite database runs in WAL mode with `synchronous=NORMAL`; after a power loss the newest
commits may be lost, in which case the scanner re-observes those blocks (webhooks are
at-least-once). The pool has 6 connections with an 8 MiB page cache each, memory-mapped reads
up to 256 MiB, a WAL truncated to 64 MiB, incremental auto-vacuum and hourly `PRAGMA optimize`.
Expired and old rows are deleted automatically (see [Retention](configuration.md#retention)),
and freed pages are returned to the file, so the database follows the live data. The schema is
one migration, `migrations/0001_initial.sql`; a database created by an older release (0.5.x) is
not migrated and must be recreated.

Measured on the schema with random-looking data: a million references take about 170 MB
(about 170 bytes each, indexes included) and a million transfers about 770 MB, so a million
unpaid references cost far less than the transfers they will eventually produce. Queued
deliveries are bounded by the retention window.

## Backups

Back up the SQLite database together with the three keys (see
[configuration](configuration.md#environment)).

## Releases

Versions follow [SemVer](https://semver.org); changes are listed in
[CHANGELOG.md](../CHANGELOG.md). Pushing a tag `vX.Y.Z` that matches `Cargo.toml` runs
the release workflow: checks, crates.io [`payroof`](https://crates.io/crates/payroof),
`ghcr.io/payroof/payroof:X.Y.Z`, then a GitHub release with the changelog section.
Nothing is deployed automatically.
