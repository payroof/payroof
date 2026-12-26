<p align="center">
  <img src="docs/assets/header.svg" alt="Payroof: an order gets a unique address, the chain is scanned, a signed webhook tells your app" width="900">
</p>

<p align="center">
  <a href="https://github.com/payroof/payroof/actions/workflows/ci.yml"><img src="https://github.com/payroof/payroof/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://crates.io/crates/payroof"><img src="https://img.shields.io/crates/v/payroof.svg" alt="crates.io"></a>
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" alt="License: MIT OR Apache-2.0"></a>
  <img src="https://img.shields.io/badge/version-0.8.0-informational" alt="Version 0.8.0">
</p>

**Accept crypto payments on EVM chains without ever handing over a spending key.**
Payroof gives each order its own payment address, watches the chains for money arriving and
tells your app with a signed webhook. It only knows public keys, so it can watch your
addresses but can never spend from them.

A public server runs at [`api.payroof.top`](https://payroof.top), ready for Payroof Wallet and
Stor. Or run your own: one static binary and SQLite, comfortable on a 1 vCPU / 1 GB VPS.

<p align="center">
  <img src="docs/assets/accept-payments.svg" alt="An AI agent is asked to accept crypto payments. It reads the guide, asks for access, gets an address per order and listens for the webhook. The same two calls then take payments in a store, a marketplace, an exchange and a game" width="900">
</p>

## Let your AI agent add it

Give your coding agent this prompt. You approve its access in the Wallet; it never sees a spending key.

```text
Read https://payroof.top/llms.txt and add crypto payments to this project with Payroof.
- Pair with the permissions "references" and "webhooks" only, and ask me to approve the link in Payroof Wallet. Keep the token and the webhook secret on the server.
- Create one reference for each order and show the buyer the address of the chain they pay on.
- Verify the signature of every webhook, ignore repeats, and deliver only on "confirmed".
```

## Payroof Wallet, the companion app

<p align="center">
  <img src="docs/screenshot.png" alt="Payroof Wallet" width="720">
</p>

## Features

| | |
|---|---|
| **Watch-only** | One address per reference, from a BIP-32 public key or as a CREATE2 deposit contract; only you can spend. |
| **Multichain** | Native coins and ERC-20 tokens on exactly the EVM chains and assets you configure. |
| **Reorg-aware** | Transfers are `seen`, then `confirmed` after the chain's depth, or `orphaned` if their block is replaced. |
| **Payer included** | Every webhook carries `from`, the payer's address, so you can screen who paid. |
| **Address feed** | A wallet asks which addresses were paid and finds its money without scanning them all. |
| **Signed webhooks** | HMAC-SHA256, ordered per transfer, retried for 14 days with back-off, SSRF-safe. |
| **Scoped access** | Revocable per-project credentials, handed out only through an explicit wallet pairing. |
| **Recoverable** | An Ed25519 recovery key restores access; abuse is limited by proof of work, quotas and rate limits. |
| **Small for good** | Unpaid addresses are deleted when they can no longer matter; only paid ones are kept. |

## How it works

```text
 your app              Payroof                       chain                    your app
 --------              -------                       -----                    --------
 PUT /references/      next index, address
   ORDER-42      --->  from your public keys ---> 0x7a3f...c91e (unique, yours to spend)
                                                      |
 customer pays  - - - - - - - - - - - - - - - - - - > |
                       scan blocks  <-----------------+
                       transfer seen   ---- webhook `seen` ---------------------->
                       ... N blocks ...
                       transfer confirmed -- webhook `confirmed` ---------------->
                       the address is kept and listed in GET /addresses
```

An address nobody paid is watched for 7 days after the last `PUT` (configurable), then
deleted. See [the lifetime of an address](docs/http-api.md#the-lifetime-of-an-address).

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
 event ---> queue ---> POST, signed ---> 2xx           delivered; the transfer's next event follows
                                          |
                                          +-- refused       this transfer waits: 10 s, 20 s ... 1 h
                                          +-- unavailable   the receiver pauses: 10 s, 20 s ... 1 h
                                          +-- 14 days       given up
```

Events of one transfer arrive in order; a dead receiver cannot delay another. See
[architecture](docs/architecture.md) for the details.

## Limits to know

- Native coins sent by a contract (an internal transfer) are not seen.
- A payment to an unpaid address that was already deleted causes no webhook. The money is
  still yours; the Wallet's full check finds it.
- Rate limits are kept in memory and start again after a restart.
- The [deposit factory](docs/contracts.md#mainnet-deployments) is deployed on all five supported
  networks, but the example keeps it disabled. The [internal review](docs/contract-review.md)
  does not replace an independent audit before accepting payments.

## Install

| | |
|---|---|
| Homebrew | `brew install payroof/tap/payroof` |
| Cargo | `cargo install payroof` |
| Docker | `docker pull ghcr.io/payroof/payroof:0.8.0` (see [`compose.yaml`](compose.yaml)) |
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
 "transaction":"0x...","amount":"1000000000000000000","index":17,
 "block":{"height":"12345","hash":"0x...","time":"2026-12-26T12:00:00Z"}}
```

## Configuration

One TOML file plus three secret keys in the environment. Payroof watches exactly the chains
and assets you list. See the [configuration guide](docs/configuration.md).

## Documentation

Read it at **[payroof.github.io/payroof](https://payroof.github.io/payroof/)**, or here:

| | |
|---|---|
| [Getting started](docs/getting-started.md) | from an API token to a verified webhook |
| [Webhooks](docs/webhooks.md) | events, signature, repeats and retries |
| [HTTP API reference](docs/http-api.md) | every route, field, event and error |
| [Configuration](docs/configuration.md) | chains, RPC failover, addresses, limits, retention |
| [Deposit contracts](docs/contracts.md) | the `create2` mode |
| [Operations](docs/operations.md) | Docker, health checks, database, backups, releases |
| [Architecture and security](docs/architecture.md) | lifecycle, states, delivery, scaling, source layout |
| [Development](docs/development.md) | building and the checks CI runs |
| [Changelog](CHANGELOG.md) | what changed in each release |

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your option.
