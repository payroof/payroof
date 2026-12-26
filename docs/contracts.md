---
title: Deposit contracts
description: 'The CREATE2 deposit contracts: addresses, sweeping, fees and the threat model.'
---

# Deposit contracts

A `create2` project receives payments on deposit contracts. The source is in
[`contracts/`](../contracts): `DepositFactory.sol` creates and sweeps deposits, `Deposit.sol` is one payment address.

> [!CAUTION]
> **Not independently audited.** The [internal review](contract-review.md) covers Payroof 0.8.0
> and Wallet 0.6.0. Deploying the factory does not activate payments. No mainnet factory is
> enabled by default; complete the [release gates](contract-review.md#release-gates) before use.

## Mainnet deployments

Factory on all five chains: **`0x614F5C0e496C08820d5e4db852F812429B8fe333`**.
The individual `Deposit` contracts are created on the first funded sweep, not at factory
deployment. Never send payments to the factory address itself.

| Chain | Chain ID | Deployment block and transaction | Total network fee |
|---|---:|---|---:|
| Ethereum | 1 | [26,715,448](https://etherscan.io/tx/0xfe253697220b94d1910ef04f856fbb585c99c5bad6568aedfbd103ae74cb31ed) | 0.000095393177460412 ETH |
| Base | 8453 | [75,544,044](https://basescan.org/tx/0xf540589b390c23d9374a114a4753bda6a0299e31bbbf3bc7b2b789baea2ccd7a) | 0.000007063088492349 ETH |
| Polygon | 137 | [99,729,161](https://polygonscan.com/tx/0x8b3f95cf4b81036bf941678959ba639749d50de445bca53623972f7aa7ec6329) | 0.323680656 POL |
| Arbitrum One | 42161 | [536,908,438](https://arbiscan.io/tx/0x0f131f34c5386eb79e0c3607ed90d149f586a223c1da3de551fdb47826303825) | 0.00002355953256 ETH |
| BNB Smart Chain | 56 | [141,625,277](https://bscscan.com/tx/0xc01c801936b6a935f2f1047ac6f058a5869e106dc2279db9adf35edf385e3482) | 0.0000586378 BNB |

Factory source and ABI:
[Etherscan](https://etherscan.io/address/0x614F5C0e496C08820d5e4db852F812429B8fe333#code) ·
[BaseScan](https://basescan.org/address/0x614F5C0e496C08820d5e4db852F812429B8fe333#code) ·
[PolygonScan](https://polygonscan.com/address/0x614F5C0e496C08820d5e4db852F812429B8fe333#code) ·
[Arbiscan](https://arbiscan.io/address/0x614F5C0e496C08820d5e4db852F812429B8fe333#code) ·
[BscScan](https://bscscan.com/address/0x614F5C0e496C08820d5e4db852F812429B8fe333#code).

All five transactions were mined on 26 December 2026 (UTC), with zero native value.
Fees include Base's L1 data charge. The [deployment manifest](../contracts/deployments.json)
records transaction hashes, canonical block hashes, the public deployer and fees in wei.
It contains no credentials. To verify from `contracts/`, set `ETH_RPC_URL` to a trusted
endpoint and `CHAIN_ID` to the expected decimal ID. No private key is required:

```sh
script/check-chain.sh "$CHAIN_ID" --recorded
```

This checks the runtime, deposit creation hash, exact proxy calldata, sender, receipt status,
inclusion in the recorded block and a deposit prediction against the shared vectors.
Use a second provider for an independent comparison.
Explorer verification compares source with bytecode; it is not a security audit.

## Addresses

```text
salt      = keccak256(abi.encode(keccak256("payroof.deposit.v1"), bytes32 namespace, uint256 index))
init code = Deposit creation code ++ abi.encode(address merchant, address feeRecipient, uint256 feeBps)
address   = keccak256(0xff ++ factory ++ salt ++ keccak256(init code))[12..]
```

The merchant, the fee recipient and the fee rate are constructor arguments, so the address commits to
them: other terms are another address. `namespace` is 32 bytes that the Wallet derives from its seed and
the account number. `feeRecipient` is the zero address exactly when `feeBps` is 0.
`depositAddress` and `initCodeHash` reject invalid terms before anyone funds the address.

[`contracts/vectors.json`](../contracts/vectors.json) holds test vectors and
[`contracts/deposit.creation.hex`](../contracts/deposit.creation.hex) the creation code. Payroof, the Wallet
and the Solidity tests all check against these files. The compiler and its settings are pinned
because any change to them changes every address.

## Behaviour

- **Receiving.** An address has no code until its first sweep; afterwards the contract stays, and an
  empty `receive` accepts plain transfers within 2300 gas. There is no proxy and no `SELFDESTRUCT`.
- **Sweeping.** `sweep(terms, namespace, asset, indexes)` deploys what is missing, then pays the
  merchant and the fee from every address with money. The zero address means the native coin. It can be repeated and batched. One
  failing address is reported as `Failed` and does not undo the others. Batch probes of
  undeployed addresses get 100,000 gas and each deposit sweep gets 1,000,000. Retry an
  expensive index alone to remove those caps. The whole call still needs sufficient gas
  and a working `balanceOf` for the merchant. Check results and events, not just receipt status.
- **Who can sweep.** Only the merchant in the terms (`msg.sender`). A deposit obeys only the factory that created it.
  A caller who names itself as the merchant computes another, empty address.
- **Fees.** `fee = available * feeBps / 10000`, rounded down. `MAX_FEE_BPS` is 500 (5%).
- **Deferred fees.** If the fee cannot be paid (the recipient reverts, burns gas or is blocked by a token issuer), the
  merchant is paid anyway and the fee is recorded per asset. `available = balance - deferred fee`,
  so it is never charged again and the merchant cannot sweep it. The fee recipient collects it with `claimFees`.
  Claims are atomic across the requested indexes and do not use the automatic fee gas caps.
- **`received`** is what the merchant's balance really grew by. It is lower than the sum of `net` for a token that
  charges for transfers.

## Threat model

| Threat | Answer |
|---|---|
| The operator redirects payments or raises the fee | The address commits to both. New terms apply to new addresses only, and the Wallet computes and compares every address itself |
| The operator names a factory that never deploys, or behaves differently | The Wallet accepts only factories it knows. The deploy script uses the [deterministic deployment proxy](https://github.com/Arachnid/deterministic-deployment-proxy), so the factory has one address on every chain and anyone can deploy it there |
| A stranger forces a merchant's payments together, linking them or mixing in tainted funds | Only the merchant can sweep, and it chooses the addresses |
| The fee recipient blocks the merchant | Automatic fee attempts run in a separate rollback frame bounded to 50,000 gas for native and 200,000 for tokens. Failure defers the fee |
| The merchant avoids the fee | It can make the fee payment fail, for example with little gas, but the fee is then deferred, not lost |
| Reentrancy | The fee is recorded before payout. Transient locks protect the entire factory batch and the deposit. Only the deposit itself can open the fee rollback frame |
| Tokens that return nothing or `false` | No return data counts as success if the token has code; `false` counts as failure |
| Tokens that charge for transfers | The merchant may receive less than `net`, but the exact amount sent must leave the deposit. No-op transfers and extra sender debits are refused |
| Rebasing tokens | If a balance falls below the deferred fee, nothing is available until it is covered again. Not recommended |
| A malicious token | It can only affect sweeps of itself. A sweep moves one asset per call |

Known limits:

- A payment to a deposit of a chain where the factory is not deployed stays there until somebody deploys the factory.
- The merchant address cannot be changed. If its key is lost, the deposits of the project are lost.
- A sweep reveals on-chain which deposits belong together, as any consolidation does.
- The chain must support Cancun, including transient storage. The factory constructor exercises the lock.
- Token issuers can pause or blacklist transfers. Only configure vetted assets with accurate balances and logs.
- Native coins that arrive through an internal call of another contract are swept like any other, but
  Payroof's scanner does not see them arrive.

## Development

[Foundry](https://getfoundry.sh) v1.5.1 selects Solidity 0.8.39 from `foundry.toml`.
Slither 0.11.6, `jq`, Docker and the pinned Rust toolchain are needed for the full checks.

```sh
cd contracts
forge fmt --check
forge lint --no-cache -D warnings
script/analyze.sh                       # all Slither detectors on src/
forge test --no-cache                    # unit, fuzz, invariants and artifact consistency
../tests/anvil.sh --matrix               # isolated local nodes; no key or real RPC
```

`forge script script/Vectors.s.sol` rewrites the three bytecode files and the vectors. Only run
it for an intentional, reviewed address change. Update Wallet's embedded bytecode, factory
address, runtime hash, test fixtures and Payroof's fixtures together.

## Reproducing the explorer build

The verification target is `src/DepositFactory.sol:DepositFactory`, with **no constructor
arguments**. The deployment proxy's 32-byte salt is not a constructor argument. The standard
JSON includes both `DepositFactory.sol` and `Deposit.sol`; it does not include tests, scripts,
configuration files or credentials. Individual deposits are separate deployments.

From the `v0.8.0` checkout, in `contracts/`, reproduce the input without an API key:

```sh
input=$(mktemp)
forge verify-contract "$(jq -r .factory deployments.json)" src/DepositFactory.sol:DepositFactory \
  --chain 1 --verifier etherscan --compiler-version 0.8.39+commit.ce47f2c8 \
  --show-standard-json-input > "$input"
echo "$input"
```

Use the same input on every network. Keep the [pinned build settings](../contracts/foundry.toml):
Cancun, via IR, optimizer enabled with one run, metadata hash `none` and no CBOR trailer.
Do not flatten the sources. For a new deployment, select its chain ID, supply
`ETHERSCAN_API_KEY` through the environment and replace `--show-standard-json-input` and the
output redirection with `--watch`. Source verification does not require a signing key.

## Deployment checks

The listed networks do not need another deployment. For a new chain work from `contracts/`.
Pick **one** chain and a trusted endpoint at a time. Set `CHAIN_ID` and `ETH_RPC_URL`
explicitly. The read-only check verifies the network, the deployment proxy's code, the constructor
on the node's EVM, and the predicted address or the actual runtime and deposit hash.

```sh
script/check-chain.sh "$CHAIN_ID"
forge script script/Deploy.s.sol --rpc-url "$ETH_RPC_URL"    # simulation only
```

The deployer only pays gas and has no admin rights. Use a dedicated, minimally funded account.
If the key is stored in `.env`, keep that file private, outside the Docker context, CI and
source control. Use `cast wallet import payroof-deployer --interactive` once to enter it at
a hidden prompt and encrypt it. Do not put a raw key in arguments, shell history, or Payroof's
environment. A hardware signer is preferable.

After deployment approval, repeat the preflight, run the script with `--account payroof-deployer --broadcast`
on that endpoint, and wait for finality. Verify with `script/check-chain.sh "$CHAIN_ID" --deployed`
on a second independent RPC. Record the receipt and publish matching source and compiler settings.
Rerunning the deployment checks existing code and sends no transaction if it matches.
Stop on any mismatch; do not substitute a different proxy.
