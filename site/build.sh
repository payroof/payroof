#!/bin/sh
# Builds payroof.top into the directory given as the only argument: this folder plus the
# plain-text guide (`index.txt`, served to curl and as /llms.txt), made from docs/.
set -eu
out=${1:?usage: site/build.sh OUTPUT_DIR}
root=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$out/assets"
cp "$root/site/index.html" "$out/"
cp "$root"/site/assets/* "$root/docs/assets/accept-payments.svg" "$out/assets/"
{
  echo 'Payroof: watch-only crypto payments for EVM chains.'
  echo 'API: https://api.payroof.top'
  echo 'Docs: https://payroof.github.io/payroof/'
  for page in getting-started webhooks http-api contracts; do
    printf '\n\n'
    # Without the front matter; links between pages lead to the published docs.
    awk 'NR == 1 && /^---$/ { front = 1; next } front && /^---$/ { front = 0; next } !front' \
      "$root/docs/$page.md" |
      sed -E \
        -e '/^!\[/d' \
        -e 's#\]\(\.\./([^)]*)\)#](https://github.com/payroof/payroof/blob/main/\1)#g' \
        -e 's#\]\(([a-z-]+)\.md([^)]*)\)#](https://payroof.github.io/payroof/\1\2)#g' \
        -e "s,\]\(#,](https://payroof.github.io/payroof/$page#,g"
  done
} > "$out/index.txt"
