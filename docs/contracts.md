---
title: Deposit contracts
description: 'The CREATE2 deposit contracts: addresses, sweeping, fees and the threat model.'
---

# Deposit contracts

A `create2` project receives payments on deposit contracts. The source is in
[`contracts/`](../contracts): `DepositFactory.sol` creates and sweeps deposits, `Deposit.sol` is one payment address.

> [!CAUTION]
> **Not audited.** No factory is deployed on any main network by this project, and the example
> configuration names none. Do not configure a factory on a main network before an external audit.

## Addresses

```text
salt      = keccak256(abi.encode(keccak256("payroof.deposit.v1"), bytes32 namespace, uint256 index))
init code = Deposit creation code ++ abi.encode(address merchant, address feeRecipient, uint256 feeBps)
address   = keccak256(0xff ++ factory ++ salt ++ keccak256(init code))[12..]
```

The merchant, the fee recipient and the fee rate are constructor arguments, so the address commits to
them: other terms are another address. `namespace` is 32 bytes that the Wallet derives from its seed and
the account number. `feeRecipient` is the zero address exactly when `feeBps` is 0.

[`contracts/vectors.json`](../contracts/vectors.json) holds test vectors and
[`contracts/deposit.creation.hex`](../contracts/deposit.creation.hex) the creation code. Payroof, the Wallet
and the Solidity tests all check against these files. The compiler and its settings are pinned
because any change to them changes every address.

## Behaviour

- **Receiving.** An address has no code until its first sweep; afterwards the contract stays, and an
  empty `receive` accepts plain transfers within 2300 gas. There is no proxy and no `SELFDESTRUCT`.
- **Sweeping.** `sweep(terms, namespace, asset, indexes)` deploys what is missing, then pays the
  merchant and the fee from every address with money. The zero address means the native coin. It can be repeated and batched. One
  failing address is reported as `Failed` and does not undo the others.
- **Who can sweep.** Only the merchant in the terms (`msg.sender`). A deposit obeys only the factory that created it.
  A caller who names itself as the merchant computes another, empty address.
- **Fees.** `fee = available * feeBps / 10000`, rounded down. `MAX_FEE_BPS` is 500 (5%).
- **Deferred fees.** If the fee cannot be paid (the recipient reverts, burns gas or is blocked by a token issuer), the
  merchant is paid anyway and the fee is recorded per asset. `available = balance - deferred fee`,
  so it is never charged again and the merchant cannot sweep it. The fee recipient collects it with `claimFees`.
- **`received`** is what the merchant's balance really grew by. It is lower than the sum of `net` for a token that
  charges for transfers.

## Threat model

| Threat | Answer |
|---|---|
| The operator redirects payments or raises the fee | The address commits to both. New terms apply to new addresses only, and the Wallet computes and compares every address itself |
| The operator names a factory that never deploys, or behaves differently | The Wallet accepts only factories it knows. The deploy script uses the [deterministic deployment proxy](https://github.com/Arachnid/deterministic-deployment-proxy), so the factory has one address on every chain and anyone can deploy it there |
| A stranger forces a merchant's payments together, linking them or mixing in tainted funds | Only the merchant can sweep, and it chooses the addresses |
| The fee recipient blocks the merchant | Fee payments get at most 50,000 gas for the native coin, copy at most one word of return data, and a failure only defers the fee |
| The merchant avoids the fee | It can make the fee payment fail, for example with little gas, but the fee is then deferred, not lost |
| Reentrancy | The fee is recorded as owed before any external call, and a transient lock guards every state-changing function |
| Tokens that return nothing or `false` | No return data counts as success if the token has code; `false` counts as failure |
| Tokens that charge for transfers | The payout is what the token delivers; the simulation shows it before signing |
| Rebasing tokens | If a balance falls below the deferred fee, nothing is available until it is covered again. Not recommended |
| A malicious token | It can only affect sweeps of itself. A sweep moves one asset per call |

Known limits:

- A payment to a deposit of a chain where the factory is not deployed stays there until somebody deploys the factory.
- The merchant address cannot be changed. If its key is lost, the deposits of the project are lost.
- A sweep reveals on-chain which deposits belong together, as any consolidation does.
- The chain must support the Cancun EVM version (transient storage).
- Native coins that arrive through an internal call of another contract are swept like any other, but
  Payroof's scanner does not see them arrive.

## Development

[Foundry](https://getfoundry.sh) is required.

```sh
cd contracts
forge test                               # unit, fuzz and invariant tests
forge script script/Vectors.s.sol        # rewrites the shared files after a change
forge script script/Deploy.s.sol --rpc-url http://127.0.0.1:8545 --broadcast --private-key <key>
```

`Deploy.s.sol` prints the factory address, and does nothing when the factory exists. Put the address into
`create2_factory` of the chain (see [Configuration](configuration.md)). Payroof compares the factory's
`DEPOSIT_CODE_HASH` with its own creation code before it offers an address.
