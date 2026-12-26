#!/usr/bin/env bash
# Puts the zmx that Easl Desktop's Linux archive ships, and easld's tests run with, in DIRECTORY and
# prints its path. scripts/offload-setup.sh installs the same release on other machines.
set -euo pipefail

if [[ $# -ne 1 ]]; then
  echo "Usage: $0 DIRECTORY" >&2
  exit 2
fi

version=0.8.1
sha256=dfd75720b942466f28870731cc86dbc07afa72fb8f3bd5eeb4ff707e4eecebe8
name=zmx-$version-linux-x86_64.tar.gz
mkdir -p -- "$1"
archive=$(mktemp)
trap 'rm -f -- "$archive"' EXIT

curl -fsSL --retry 3 -o "$archive" "https://github.com/neurosnap/zmx/releases/download/v$version/$name"
printf '%s  %s\n' "$sha256" "$archive" | sha256sum --check --quiet
tar -xzf "$archive" -C "$1" zmx
printf '%s\n' "$1/zmx"
