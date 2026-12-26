#!/usr/bin/env bash
# Read-only preflight. No signing key, transactions, or explorer API required.
set -euo pipefail
cd "$(dirname "$0")/.."

die() { echo "$*" >&2; exit 1; }
mode=${2:---preflight}
[[ $# -ge 1 && $# -le 2 && $1 =~ ^[1-9][0-9]*$ && $mode =~ ^--(preflight|deployed|recorded)$ ]] ||
    die "usage: ETH_RPC_URL=... script/check-chain.sh CHAIN_ID [--deployed | --recorded]"
: "${ETH_RPC_URL:?set the RPC endpoint for this chain}"
[[ $(cast chain-id) == "$1" ]] || die "RPC chain ID mismatch"

proxy=0x4e59b44847b379578588920cA78FbF26c0B4956C
proxy_hash=0x2fa86add0aed31f33a762c9d88e807c475bd51d0f52bd0955754b2608f7e4989
factory=$(jq -er '.deployed_factory | ascii_downcase' vectors.json)
runtime=$(<factory.runtime.hex)
creation=$(<factory.creation.hex)
data="$(cast keccak payroof.factory.v1)${creation#0x}"
[[ $(cast keccak "$(cast code "$proxy")") == "$proxy_hash" ]] || die "missing or unknown deployment proxy"
[[ $(cast keccak "$runtime") == "$(jq -er .factory_runtime_hash vectors.json)" ]] || die "stale factory runtime"

# Execute the actual constructor (including its transient lock) on the RPC's EVM, not just
# the fork simulated by Forge. A network without EIP-1153 must not be used for deposits.
[[ $(cast call --create "$creation") == "$runtime" ]] || die "factory constructor failed or produced different code"
code=$(cast code "$factory")
if [[ $code == 0x ]]; then
    [[ $mode == --preflight ]] || die "factory not deployed"
    [[ $(cast call "$proxy" --data "$data") == "$factory" ]] || die "proxy did not predict the expected factory"
    echo "Chain $1: preflight passed, factory $factory not yet deployed"
else
    [[ $code == "$runtime" ]] || die "factory runtime mismatch"
    [[ $(cast call "$factory" 'DEPOSIT_CODE_HASH()(bytes32)') == "$(cast keccak "$(<deposit.creation.hex)")" ]] ||
        die "deposit creation code mismatch"
    echo "Chain $1: verified deployed factory $factory"
fi

# A local fork or an Anvil chain can have the same chain ID and runtime but a different history.
if [[ $mode == --recorded ]]; then
    [[ $(jq -er '.factory | ascii_downcase' deployments.json) == "$factory" ]] || die "recorded factory mismatch"
    record=$(jq -ce --arg id "$1" '.chains[$id]' deployments.json) || die "no recorded deployment for chain $1"
    hash=$(jq -er .transaction <<<"$record")
    block=$(printf '0x%x' "$(jq -er .block <<<"$record")")
    block_hash=$(jq -er .block_hash <<<"$record")
    deployer=$(jq -er '.deployer | ascii_downcase' deployments.json)
    cast rpc eth_getTransactionByHash "$hash" | jq -e --arg hash "$hash" --arg sender "$deployer" \
        --arg proxy "$proxy" --arg data "$data" --arg block "$block" --arg bh "$block_hash" '
        .hash == $hash and (.from | ascii_downcase) == $sender and
        (.to | ascii_downcase) == ($proxy | ascii_downcase) and .value == "0x0" and
        .input == $data and .blockNumber == $block and .blockHash == $bh
    ' >/dev/null || die "deployment transaction mismatch"
    cast rpc eth_getTransactionReceipt "$hash" | jq -e --arg hash "$hash" --arg bh "$block_hash" '
        .transactionHash == $hash and .blockHash == $bh and .status == "0x1"
    ' >/dev/null || die "missing or unsuccessful deployment receipt"
    cast rpc eth_getBlockByNumber "$block" false | jq -e --arg bh "$block_hash" --arg hash "$hash" '
        .hash == $bh and (.transactions | index($hash)) != null
    ' >/dev/null || die "deployment not in canonical block"
    # The fixture's address uses a test factory. Recompute it with the live deployer,
    # while retaining its independent known salt and init-code hash.
    read -r terms namespace index salt init_hash < <(jq -er '
        .vectors[1] | "(\(.merchant),\(.fee_recipient),\(.fee_bps)) \(.namespace) \(.index) \(.salt) \(.init_code_hash)"
    ' vectors.json)
    expected=$(cast create2 --deployer "$factory" --salt "$salt" --init-code-hash "$init_hash")
    actual=$(cast call "$factory" 'depositAddress((address,address,uint256),bytes32,uint256)(address)' \
        "$terms" "$namespace" "$index")
    [[ $actual == "$expected" ]] || die "on-chain deposit prediction mismatch"
    echo "Chain $1: confirmed deployment transaction $hash"
fi
