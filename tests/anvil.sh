#!/usr/bin/env bash
# Starts only disposable, loopback-bound nodes. Never use an existing RPC or a signing key.
set -euo pipefail
cd "$(dirname "$0")/../contracts"
[[ $# == 0 || ( $# == 1 && $1 == --matrix ) || ( $# == 2 && $1 == --image ) ]] ||
    { echo "usage: tests/anvil.sh [--matrix | --image LOCAL_IMAGE]" >&2; exit 2; }
image=ghcr.io/foundry-rs/foundry:v1.5.1@sha256:3a70bfa9bd2c732a767bb60d12c8770b40e8f9b6cca28efc4b12b1be81c7f28e
scratch=$(mktemp -d)
node=
service=
stop() {
    if [[ -n $service ]]; then docker rm -f "$service" >/dev/null; service=; fi
    if [[ -n $node ]]; then docker rm -f "$node" >/dev/null; node=; fi
}
trap 'stop; rm -rf "$scratch"' EXIT
export FOUNDRY_BROADCAST="$scratch/broadcast" FOUNDRY_CACHE_PATH="$scratch/cache"
forge build --sizes

start() {
    stop
    node=$(docker run -d --rm -p 127.0.0.1::8545 --entrypoint anvil "$image" \
        --host 0.0.0.0 --chain-id "$1" --hardfork "$2" -q)
    local endpoint
    endpoint=$(docker port "$node" 8545/tcp)
    [[ $endpoint =~ ^127\.0\.0\.1:[0-9]+$ ]]
    export ETH_RPC_URL="http://$endpoint" PAYROOF_ANVIL_PORT="${endpoint##*:}"
    for _ in {1..30}; do
        if [[ $(cast chain-id 2>/dev/null) == "$1" ]]; then return; fi
        sleep 0.2
    done
    echo "Local Anvil did not start on chain $1" >&2
    exit 1
}

deploy() {
    start "$1" cancun
    script/check-chain.sh "$1"
    local sender nonce
    sender=$(cast rpc eth_accounts | jq -er '.[0]')
    local args=(script/Deploy.s.sol --rpc-url "$ETH_RPC_URL" --sender "$sender" --unlocked --broadcast --offline)
    forge script "${args[@]}"
    script/check-chain.sh "$1" --deployed
    nonce=$(cast nonce "$sender")
    [[ $nonce == 1 ]]
    forge script "${args[@]}"
    [[ $(cast nonce "$sender") == "$nonce" ]] || { echo "repeat deployment sent a transaction" >&2; exit 1; }
}

if [[ ${1:-} == --matrix ]]; then
    # These are fresh local chains with the example IDs, NOT mainnet forks.
    for id in 1 8453 137 42161 56; do deploy "$id"; done
    start 31337 shanghai
    # The same creation code must not deploy before Cancun.
    if cast call --create "$(<factory.creation.hex)" >"$scratch/shanghai" 2>&1; then
        echo "Factory unexpectedly deployed before Cancun" >&2
        exit 1
    fi
    grep -Eiq 'NotActivated|invalid opcode|not activated' "$scratch/shanghai" || { cat "$scratch/shanghai" >&2; exit 1; }
    echo "Pre-Cancun deployment rejected as expected"
fi
deploy 31337
cd ..
if [[ ${1:-} == --image ]]; then
    # Isolate the packaged binary alongside Anvil. Only the node's RPC port is published.
    # The config, database and three dummy worker secrets are disposable.
    factory=$(jq -er .deployed_factory contracts/vectors.json)
    sed "s/^# create2_factory = .*/create2_factory = \"$factory\"/" config/payroof.local.toml >"$scratch/local.toml"
    chmod 644 "$scratch/local.toml"
    service=$(docker run -d --pull=never --network "container:$node" --read-only --cap-drop ALL \
        --security-opt no-new-privileges:true --tmpfs /tmp --tmpfs /data:mode=1777 \
        --mount "type=bind,src=$scratch/local.toml,dst=/etc/payroof/payroof.toml,readonly" \
        -e "PAYROOF_ALTCHA_KEY=$(printf '11%.0s' {1..32})" \
        -e "PAYROOF_MASTER_KEY=$(printf '22%.0s' {1..32})" \
        -e "PAYROOF_CURSOR_KEY=$(printf '33%.0s' {1..32})" \
        -e RUST_LOG=info --health-interval=1s --health-start-period=1s "$2")
    for _ in {1..30}; do
        if [[ $(docker inspect -f '{{.State.Health.Status}}' "$service") == healthy ]] &&
            docker logs "$service" 2>&1 | grep -F 'create2 factory verified'; then
            echo "Payroof image ready with verified Anvil factory"
            exit 0
        fi
        [[ $(docker inspect -f '{{.State.Running}}' "$service") == true ]] || break
        sleep 1
    done
    docker logs "$service" >&2
    exit 1
fi
cargo test --locked --test anvil -- --ignored --exact create2_on_anvil
