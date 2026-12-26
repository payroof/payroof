#!/bin/sh
# Builds a home page for a Payroof server: this folder plus the plain-text guide
# (`index.txt`, to serve to curl and as /llms.txt).
#   site/build.sh https://pay.example.com https://api.pay.example.com OUTPUT_DIR
set -eu
usage='usage: site/build.sh SITE_ORIGIN API_ORIGIN OUTPUT_DIR'
site=${1:?$usage}
api=${2:?$usage}
out=${3:?$usage}
for origin in "$site" "$api"; do
  printf '%s\n' "$origin" | grep -Eqx 'https?://[a-z0-9.-]+(:[0-9]+)?' ||
    { echo "not an origin (scheme://host[:port], no path): $origin" >&2; exit 2; }
done
root=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$out/assets"
sed -e "s#@SITE_ORIGIN@#$site#g" -e "s#@API_ORIGIN@#$api#g" "$root/site/index.html" > "$out/index.html"
cp "$root"/site/assets/* "$root/docs/assets/accept-payments.svg" "$out/assets/"
sh "$root/docs/llms.sh" "$api" > "$out/index.txt"
