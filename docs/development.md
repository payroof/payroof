---
title: Development
description: Build Payroof and run the checks that CI runs.
---

# Development

Requires the Rust toolchain pinned in [`rust-toolchain.toml`](../rust-toolchain.toml).

```sh
export PAYROOF_ALTCHA_KEY=$(openssl rand -hex 32) \
       PAYROOF_CURSOR_KEY=$(openssl rand -hex 32) \
       PAYROOF_MASTER_KEY=$(openssl rand -hex 32)
RUST_LOG=info cargo run --locked --release -- config/payroof.local.toml
```

The local config targets an Anvil chain at `http://127.0.0.1:8545` in development mode.

## Checks

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo build --locked --release
docker build -t payroof:dev .
tests/anvil.sh --image payroof:dev
(cd contracts && forge fmt --check && forge lint --no-cache -D warnings && script/analyze.sh && forge test --no-cache)
tests/anvil.sh
```

The last three checks use [Foundry](https://getfoundry.sh) v1.5.1, `jq`, `slither-analyzer==0.11.6`
in an isolated Python environment and Docker. The opt-in Anvil test is ignored by normal Cargo runs;
the wrapper deploys to a disposable node and runs it explicitly. See [contracts](contracts.md).

The tests cover the life of an address (`tests/lifecycle.rs`), deposit contracts and new chains
(`tests/create2.rs`), reorgs, webhook delivery, the HTTP API, a full disk
(`tests/storage_full.rs`), retention (`tests/maintenance.rs`) and the query plans
(`tests/query_plans.rs`, which fails when an index stops being used or when any query in
`src/` scans a large table).
`examples/loadtest.rs` measures a large database (see [operations](operations.md#load-test)).

## Documentation

This site is built from `docs/` with [VitePress](https://vitepress.dev) and published to GitHub
Pages when `main` changes.

```sh
cd docs && npm ci
npm run dev      # preview while writing
npm run build    # what CI runs; fails on a dead link
```

The build also writes [`llms.txt`](https://payroof.github.io/payroof/llms.txt), the plain-text guide for
coding agents, with `docs/llms.sh`.

The server has its own home page at `/`, compiled in from [`web/`](../web), and serves the same guide
at `/llms.txt`. After editing the docs, run `sh docs/llms.sh > web/llms.txt`: CI refuses an old copy.
