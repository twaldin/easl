#!/usr/bin/env bash
# Copies what terminals and the agents in them use to DIRECTORY, as scripts/bundle.sh puts it in the
# Mac app: the easl command, its clients, the shell integration, agents' hooks and skills.
set -euo pipefail

repo=$(cd -- "$(dirname -- "$0")/../../.." && pwd)
mkdir -p -- "$1"/clients/{python,ts}
cp -R -- "$repo"/{bin,cli,extensions,schema,skills} "$1"
cp -R -- "$repo/clients/python/easl_sdk" "$1/clients/python"
cp -R -- "$repo/clients/ts/src" "$1/clients/ts"
find "$1" \( -name '*.test.ts' -o -name __pycache__ \) -prune -exec rm -rf -- {} +
