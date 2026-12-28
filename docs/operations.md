---
title: Operations
description: 'Run Payroof in production: Docker, health checks, database, disk space, load test and backups.'
---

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
- A receiver that is down does not make Payroof unready; its deliveries wait in the queue and
  are given up `delivery_days` after their event.
- `SIGTERM` turns readiness off, drains HTTP requests, then stops the workers.
- The schema is applied at startup from [`migrations/`](../migrations).

## Hide the server address

Anyone who can create a project can name a webhook receiver, and a receiver sees the address
that calls it. Behind a CDN or DDoS protection this gives away the address you hide. A **relay**
makes the calls from somewhere else. It is off by default; without a hidden address you do not
need one.

Make a token with `openssl rand -hex 32`, then run the relay in one of two places.

**Cloudflare Workers**, with no server to look after:

```sh
cd relay
npx wrangler deploy
npx wrangler secret put RELAY_TOKEN   # paste the token
```

**Another machine**, with the image you already use, behind a reverse proxy that adds HTTPS:

```sh
docker run -d --name payroof-relay --restart unless-stopped --read-only --cap-drop ALL \
  -p 127.0.0.1:8080:8080 -e PAYROOF_RELAY_TOKEN ghcr.io/payroof/payroof:<version> relay
```

Then set `relay` to its URL in the configuration and `PAYROOF_RELAY_TOKEN` in the environment of
the server, and restart it.

- Events, signatures, retries and their timing stay the same.
- If the relay fails, events wait and are retried. They are never sent directly instead. The log
  says `webhook relay failed`.
- The relay sees the bodies of webhooks, so run it yourself. It stores and logs none, and cannot
  forge an event: the signing secrets stay on the server.
- With a relay the server does not resolve receivers' names either. A name that leads to a
  private network is refused by the relay when it is called, not when the webhook is created.
- RPC providers still see the server's address. Only you choose them.
- An address that was public before stays in DNS archives and in the logs of earlier receivers.
  Change it after you turn the relay on.

Other programs can share the relay. `POST` to its URL with `Authorization: Bearer <token>`:

```json
{"url": "https://shop.example/hook", "headers": {"content-type": "application/json"}, "body": "{}"}
```

It answers `200` with `{"status": 204}`, the receiver's status, or `{"status": null}` if the
receiver cannot be reached or may not be. Any other status is a failure of the relay itself.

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

The SQLite database runs in WAL mode with `synchronous=FULL`: a commit is on disk before it is
answered, because an allocation lost to a power cut would hand the same address to another
order. The pool has 6 connections with an 8 MiB page cache each, memory-mapped reads
up to 256 MiB, a WAL truncated to 64 MiB, incremental auto-vacuum and hourly `PRAGMA optimize`.
Old rows are deleted automatically (see [Retention](configuration.md#retention)) and freed pages
are returned to the file, so the database follows the live data.

The schema is one migration, `migrations/0001_initial.sql`. A database of 0.6.x or older is
not migrated: start with an empty one.

## Disk space

- Below `addresses.min_free_bytes` of free space, new addresses and projects are refused
  (507 `storage_low`); scanning, repeats of `PUT` and webhooks go on. One log line marks the
  start and one the end.
- If the disk is full all the same, writes fail as a whole (507 `storage_full`): the scanner
  stays at its block and `PUT` returns no address. Everything resumes by itself when there is
  room again.

## Watching growth

Every 10 minutes the log reports the number of permanent, unpaid and expired addresses, the
growth of permanent ones, the age of the oldest expired address and the chain that holds
deletion back. A growing age means that chain is behind or stopped.

## Load test

```sh
cargo run --release --example loadtest -- seed /tmp/load.sqlite 4000000 1000000
cargo run --release --example loadtest -- run /tmp/load.sqlite
```

`seed` builds a database through the real schema; `run` changes it and prints one JSON object
with the size, `PUT` latencies, scanner lookup throughput, cleanup and report times.

Measured in a container with 1 CPU and 1 GB of memory (no swap), starting with a cold page
cache, on 5 million unpaid and 10 million permanent addresses:

| What | Result |
|---|---|
| Database | 2.05 GB, about 137 bytes per address |
| `PUT` of a new reference, p50 / p95 / p99 | 12 / 19 / 30 ms |
| `PUT` of a known reference, p50 / p95 / p99 | 10 / 13 / 31 ms |
| Scanner lookup, half of the addresses watched | 16,800 addresses per second |
| Deleting expired addresses | 0.6 s per 1,000, 250,000 in 154 s |
| Private memory; the rest is page cache | 48 MB |

The defaults of `[addresses]` come from this run: 5 million unpaid addresses that all expire
within a week are 8 deletions per second, against 1,600 the server manages. Only permanent
addresses grow without a limit: every million adds about 140 MB.

## Backups

Back up the SQLite database together with the three keys (see
[configuration](configuration.md#environment)). A restored backup has forgotten the addresses
given out after it was made and would give them out again, so use it to recover data, not to
keep serving existing projects: register new ones.

## Releases

Versions follow [SemVer](https://semver.org); changes are listed in
[CHANGELOG.md](../CHANGELOG.md). Pushing a tag `vX.Y.Z` that matches `Cargo.toml` runs
the release workflow. After the checks and binary builds, it creates the GitHub release
with the changelog section, then publishes [`payroof`](https://crates.io/crates/payroof)
and builds the container images in parallel. Wait for the multi-architecture manifest
`ghcr.io/payroof/payroof:X.Y.Z` before updating a deployment. Nothing is deployed automatically.
