#!/bin/sh
# Prints the plain-text guide for coding agents (llms.txt), made from these docs.
# Pass a server's API origin to name it in the guide.
set -eu
api=${1:-}
docs=$(cd "$(dirname "$0")" && pwd)
echo 'Payroof: watch-only crypto payments for EVM chains.'
[ -z "$api" ] || echo "API: $api"
echo 'Docs: https://payroof.github.io/payroof/'
for page in getting-started webhooks http-api contracts; do
  printf '\n\n'
  # Without the front matter; links between pages lead to the published docs.
  awk 'NR == 1 && /^---$/ { front = 1; next } front && /^---$/ { front = 0; next } !front' \
    "$docs/$page.md" |
    sed -E \
      -e '/^!\[/d' \
      -e 's#\]\(\.\./([^)]*)\)#](https://github.com/payroof/payroof/blob/main/\1)#g' \
      -e 's#\]\(([a-z-]+)\.md([^)]*)\)#](https://payroof.github.io/payroof/\1\2)#g' \
      -e "s,\]\(#,](https://payroof.github.io/payroof/$page#,g"
done
