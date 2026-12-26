#!/usr/bin/env bash
# Run all Slither detectors against the exact production build, without stale test artifacts.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
forge build src --sizes --build-info --build-info-path "$tmp/build-info" --out "$tmp/out" --no-cache
slither . --foundry-ignore-compile --foundry-build-info-directory "$tmp/build-info" \
    --fail-high --json "$tmp/report.json"

# Report everything. A new medium finding needs review, even from an already seen detector.
jq -e --slurpfile review script/slither-review.json '
    .success and all(.results.detectors[]?;
        .impact != "High" and (.impact != "Medium" or (.id as $id | $review[0] | has($id))))
' "$tmp/report.json" >/dev/null || {
    echo "Slither failed or reported an unreviewed high/medium finding" >&2
    exit 1
}
jq -r '.results.detectors // [] | group_by(.impact)[] | "\(.[0].impact): \(length)"' "$tmp/report.json"
