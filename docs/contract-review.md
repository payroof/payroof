---
title: Contract review
description: Scope, evidence, limitations and release checks for the Payroof CREATE2 contracts.
---

# Contract review

**26 December 2026 · Internal review · Factory deployed, customer activation pending.**
The [mainnet receipts](contracts.md#mainnet-deployments) establish deployment of the build
below, not an independent audit or a guarantee of safe operation.

## Scope and build identity

Reviewed [Deposit](../contracts/src/Deposit.sol), [DepositFactory](../contracts/src/DepositFactory.sol),
the [deployment script](../contracts/script/Deploy.s.sol), address derivation, factory verification
and the payment path through Payroof and Wallet. The contracts have no administrator, upgrade
mechanism or emergency withdrawal. A bad address cannot be fixed by the deployer.

| Item | Reviewed value |
|---|---|
| Solidity | `0.9.0+commit.e1c1dafd`, Cancun, via IR, optimizer runs 1, compiler-only CBOR trailer |
| Deployed factory | `0x8761e36e97d902EdAd5c0766558109B66aAA63E8` |
| Factory runtime Keccak-256 | `0x09ba931ce29f5bfa310264a50952b123b9f51223c94d4e04d3b283caa25f4ae5` |
| Deposit creation Keccak-256, without terms | `0x6cdd5190f04b482f47b0aba6415b8d7736d94b1e2bf2693c0033ef30349fbd2c` |
| Runtime size | Deposit 1,915 bytes; factory 5,138 bytes |

**Supported pair:** Payroof 0.9.0 and Wallet 0.7.0. Only this contract build is supported;
there is no backward compatibility or migration mode. The example configuration does not
enable any mainnet factory.

## Findings and changes

| Concern | Resolution and checks |
|---|---|
| Factory identity and stale configuration | A matching getter alone did not establish runtime identity. The deployment verifies the proxy and the existing or newly deployed runtime. Payroof checks deployed code plus the getter on startup and periodically, including fallback factories. Wallet checks its pinned runtime hash. Wrong code, restart, replacement and loss of deployment are tested. |
| Quoting invalid addresses | Prediction, sweep and constructor share term validation: nonzero merchant, at most 500 bps, and a nonzero recipient exactly when charging a fee. The constructor of the factory exercises EIP-1153 before funds are accepted. |
| Token fees and accounting | Each automatic fee runs in a bounded, isolated call. A failed attempt reverses the token's state changes and leaves a backed, claimable fee. Failed merchant payments roll back the entire deposit payout. Tests check false returns after debit, no-ops, extra debits, taxed receipts, repeated sweeps and atomic claims. |
| Rounding and overflow | Splitting the amount into quotient and remainder avoids a potentially overflowing intermediate product without changing the floor. Checked against small amounts, maximum balance, maximum rate and randomized values. |
| Batch isolation and reentry | The factory and deposits use transient locks. Failed and short token reads on undeployed deposits produce per-index failures. Batch gas caps allow single-index retries. Tests cover nested batches, repeated indexes, expensive receivers and rollback. |

## Static checks

Forge v1.5.1 resolved only 0.9.0; formatting and `forge lint --no-cache -D warnings` passed.
There is one scoped Forge lint annotation for the quotient/remainder formula. Forge also emits
advisory style, gas and file-cheatcode notes. Foundry file access is limited to the four generated files.

Slither Analyzer 0.11.6 ran 102 detectors on the production sources, including the interface
and guard, without test doubles. **0 high, 5 medium, 4 low and 5 informational** results:

- Medium: one `divide-before-multiply` and four `incorrect-equality` findings. For
  `amount = 10000q + r` and `0 ≤ r < 10000`, the fee is `q × rate + floor(r × rate / 10000)`.
  No remainder is discarded prematurely. Three zero checks skip empty transfers or calls; the
  fourth equality requires an exact sender debit. It intentionally rejects incompatible tokens.
- Low: two `missing-zero-check` reports on constructor assignments are covered by the shared
  validator. Two `calls-loop` reports are real gas and availability constraints: the caller
  selects the batch, must simulate it and split large batches. Fee claims intentionally revert as a unit.
- Informational: three `assembly` and two `too-many-digits` reports. Assembly handles CREATE2
  and bounded return copies; the long values are compiler-generated creation code.

[The analysis check](../contracts/script/analyze.sh) prints all findings. It fails for any
high finding or a medium finding absent from the [reviewed fingerprints](../contracts/script/slither-review.json).
Do not refresh fingerprints without reviewing changed expressions and tests.

Check the upstream [version registry](https://github.com/argotorg/solidity/blob/develop/docs/bugs_by_version.json)
and [compiler errata](https://github.com/argotorg/solidity/blob/develop/docs/bugs.json) again
at release. The nested subassembly offset and Yul store-elimination advisories warrant
review with these settings.
`type(...).runtimeCode` is used by scripts/tests, not the deployed contracts. The checked-in
bytecode was compared with compiler artifacts and the factory runtime returned by Anvil. This
is regression evidence for this build, not a general exclusion of optimizer bugs.

## Live verification

Before submission, two RPCs per network were checked for chain ID, proxy runtime and
constructor output. The deployer sent only zero-value factory-creation transactions. After
deployment, two providers agreed on the exact factory code and successful canonical receipts
at or beyond the configured confirmation depth: Ethereum 12, Base 20, Polygon 128, Arbitrum
One 20 and BNB Smart Chain 15. This is not a claim of rollup settlement on L1.

Read-only `eth_call` checks covered the deposit hash, salt, init code, address and empty
sweeps for every configured asset. A temporary native balance override simulated a funded
sweep with a fee and a duplicate index on each network. No real payment funds were sent.
These simulations are not a live test of funded ERC-20 transfers or proof of issuer behavior.

## Local evidence

- 28 Foundry tests, including three 1,000-run fuzz tests and 256 invariant sequences
  of 64 calls each (16,384 calls, no handler reverts). Conservation and fee coverage are
  checked after randomized payments, payout failures, claims and sweeps. The factory's
  packed constructor words are compared with standard ABI encoding across randomized terms.
- Payroof on macOS, Rust 1.100.1: all-target tests, the deployment manifest check, formatting
  and Clippy passed. The one opt-in Docker test was run separately and passed.
- [Docker Anvil matrix](../tests/anvil.sh): deterministic deployment and a zero-transaction
  rerun on fresh Cancun chains with IDs 1, 8453, 137, 42161, 56 and 31337. Pre-Cancun Shanghai
  rejected creation. These are **not forks** and do not reproduce rollup fees or network state.
- Separately, Docker Anvil forks of all five live chains exercised the deployed factory
  with local test balances. First and repeat native sweeps, duplicate indexes, exact merchant
  proceeds after gas and recipient fees passed on each fork. The Ethereum fork also passed
  first and repeat sweeps of the deployed WETH token.
- [Payroof integration](../tests/anvil.rs), chain 31337: API registration, reference allocation,
  comparison with on-chain prediction, native and token payments before deployment, confirmation,
  signed HTTP delivery, paid-address feed, merchant and fee balances, gas and a post-deployment
  payment. The read-only Payroof Docker image also reached readiness and verified the factory.
- Four Wallet CREATE2 tests and seven local Anvil sweep tests passed, including previews, repeated
  collections, transfer tax, deferred fees, partial failure and journal recovery.

See [development](development.md) for commands. `tests/anvil.sh --matrix` includes the Payroof
integration; `tests/anvil.sh --image LOCAL_IMAGE` separately checks the packaged service.

## Release gates

1. Freeze the exact source, settings and [vectors](../contracts/vectors.json). Obtain an
   independent audit, review compiler errata and resolve or explicitly accept the remaining risks.
2. Coordinate matching Payroof and Wallet releases. Rehearse recovery and confirm merchant
   and fee recipient control on **each** chain.
3. Repeat the [receipt checks](contracts.md#mainnet-deployments) against independent RPCs for
   each intended network. Rehearse on representative forks or testnets with the exact token
   implementations and merchant/recipient account types. Check finality, RPC limits, gas and log coverage.
4. Verify published source and runtime per chain. Only after approval, reconcile a minimal
   end-to-end payment and sweep before enabling general traffic. Monitor failed sweeps, deferred
   claims, scanner health and factory-verification errors. Stop new allocations on discrepancies;
   do not discard watches, keys or immutable historical terms.

RPC honesty and supported token semantics remain assumptions. A token can lie about balances
or logs, pause, rebase or block an account. Native internal transfers are sweepable but not
detected by Payroof. An account with code (including EIP-7702 delegation) can forward or
reject payouts; check the recipient's actual balance change, not only the nominal amount.
A lost merchant key has no recovery path in these contracts.
