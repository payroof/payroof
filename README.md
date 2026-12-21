<p align="center">
  <img src="docs/assets/header.svg" alt="Payroof: an order gets a unique address, the chain is scanned, a signed webhook tells your app" width="900">
</p>

<p align="center">
  <a href="https://github.com/payroof/payroof/actions/workflows/ci.yml"><img src="https://github.com/payroof/payroof/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://crates.io/crates/payroof"><img src="https://img.shields.io/crates/v/payroof.svg" alt="crates.io"></a>
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" alt="License: MIT OR Apache-2.0"></a>
  <img src="https://img.shields.io/badge/version-0.6.0-informational" alt="Version 0.6.0">
</p>

**Accept crypto payments on EVM chains without ever handing over a spending key.**
Payroof gives each order its own payment address, watches the chains for money arriving and
tells your app with a signed webhook. It only knows public keys, so it can watch your
addresses but can never spend from them.

A public server runs at [`api.payroof.top`](https://payroof.top), ready for Payroof Wallet and
Stor. Or run your own: one static binary and SQLite, comfortable on a 1 vCPU / 1 GB VPS.

<p align="center">
  <img src="docs/screenshot.png" alt="Payroof Wallet, the companion app" width="720">
</p>

## Features

| | |
|---|---|
| **Watch-only** | One deterministic address per reference from a BIP-32 public key; only your wallet can spend. |
| **Multichain** | Native coins and ERC-20 tokens on exactly the EVM chains and assets you configure. |
| **Reorg-aware** | Transfers are `seen`, then `confirmed` after the chain's depth, or `orphaned` if their block is replaced. |
| **Payer included** | Every transfer carries `from`, the payer's address, so a wallet can screen who paid. |
| **Holdings index** | A confirmed balance per address and a total per asset, so a wallet with millions of addresses finds the ones that hold funds. |
| **Signed webhooks** | HMAC-SHA256, ordered per receiver, retried with back-off, SSRF-safe. |
| **Scoped access** | Revocable per-project credentials, handed out only through an explicit wallet pairing. |
| **Recoverable** | An Ed25519 recovery key restores access; abuse is limited by proof of work and rate limits. |
| **Built to run forever** | Indexed hot paths, bounded work per tick, automatic retention, WAL SQLite. |

## How it works

```text
 your app              Payroof                       chain                    your app
 --------              -------                       -----                    --------
 PUT /references/      derive address from
   ORDER-42      --->  your public key     ---> 0x7a3f...c91e (unique, yours to spend)
                                                      |
 customer pays  - - - - - - - - - - - - - - - - - - > |
                       scan blocks  <-----------------+
                       transfer seen   ---- webhook `seen` ---------------------->
                       ... N blocks ...
                       transfer confirmed -- webhook `confirmed` ---------------->
                       + balances (holdings) updated: GET /holdings, /holdings/{asset}/addresses
```

### Transfer states

```text
                      reorg removes the block
              +---------------------------------+
              |                                 v
 payment --> seen ------------------------> orphaned
              ^  |                              |
              |  | enough confirmations         | mined again
              |  v                              |
              |  confirmed (final)              |
              +---------------------------------+
```

### Webhook delivery and retries

```text
 event ---> queue (per receiver, in order) ---> POST, signed ---> 2xx  delivered, next event
                                                    |
                                                    +-- else --> receiver backs off
                                                                 10 s, 20 s, ... 48 min (+ jitter)
                                                                 20 failures or 14 days: given up,
                                                                 the queue moves on
```

A receiver's events arrive strictly in order, one at a time; a dead receiver cannot delay
another. See [architecture](docs/architecture.md) for the details.

## Install

| | |
|---|---|
| Homebrew | `brew install payroof/tap/payroof` |
| Cargo | `cargo install payroof` |
| Docker | `docker pull ghcr.io/payroof/payroof:0.6.0` (see [`compose.yaml`](compose.yaml)) |
| Binaries | [GitHub Releases](https://github.com/payroof/payroof/releases) |

## Quick start

```sh
curl -O https://raw.githubusercontent.com/payroof/payroof/main/config/payroof.example.toml
cp payroof.example.toml payroof.toml          # then set `origin`
export PAYROOF_ALTCHA_KEY=$(openssl rand -hex 32) \
       PAYROOF_CURSOR_KEY=$(openssl rand -hex 32) \
       PAYROOF_MASTER_KEY=$(openssl rand -hex 32)
payroof payroof.toml
curl -fsS http://127.0.0.1:8080/readyz
```

With Docker, use `docker compose up -d` instead of the `payroof` command; see
[operations](docs/operations.md).

A webhook body (`from` is the payer):

```json
{"id":"evt_...","event":"confirmed","transfer":"tr_...","project":"my-store","reference":"ORDER-42",
 "chain":"eip155:1","asset":"eip155:1/slip44:60","address":"0x...","from":"0x...",
 "transaction":"0x...","amount":"1000000000000000000","block":{"height":"12345","hash":"0x..."}}
```

## Configuration

One TOML file plus three secret keys in the environment. Payroof watches exactly the chains
and assets you list. See the [configuration guide](docs/configuration.md).

## Documentation

| | |
|---|---|
| [HTTP API reference](docs/http-api.md) | every route, field, event and error |
| [Configuration](docs/configuration.md) | chains, RPC failover, limits, retention |
| [Operations](docs/operations.md) | Docker, health checks, database, backups, releases |
| [Architecture and security](docs/architecture.md) | lifecycle, states, delivery, scaling, source layout |
| [Development](docs/development.md) | building and the checks CI runs |
| [Changelog](CHANGELOG.md) | what changed in each release |

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your option.
