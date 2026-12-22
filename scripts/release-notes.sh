#!/usr/bin/env bash
# Prints the CHANGELOG section of one version.
set -euo pipefail
cd "$(dirname "$0")/.."
awk -v v="${1:?version}" '$0 ~ "^## " v "( |$)" {on=1; next} /^## /{on=0} on' CHANGELOG.md | sed '1{/^$/d}'
