#!/usr/bin/env bash
# Puts this machine's build of the zmx that Easl Desktop ships, and easld's tests run with, in DIRECTORY
# and prints its path. scripts/offload-setup.sh installs the same release on other machines.
set -euo pipefail

if [[ $# -ne 1 ]]; then
  echo "Usage: $0 DIRECTORY" >&2
  exit 2
fi

version=0.8.1
case "$(uname -sm)" in
  "Linux x86_64") platform=linux-x86_64 sha256=dfd75720b942466f28870731cc86dbc07afa72fb8f3bd5eeb4ff707e4eecebe8 ;;
  "Darwin arm64") platform=macos-aarch64 sha256=1d86b1c9fba47fa707a6f0e976b20510b07c1c26d0ed010b9414b2a2c5e6beef ;;
  *) echo "$0: no zmx for $(uname -sm)" >&2; exit 1 ;;
esac
name=zmx-$version-$platform.tar.gz
mkdir -p -- "$1"
archive=$(mktemp)
trap 'rm -f -- "$archive"' EXIT

curl -fsSL --retry 3 -o "$archive" "https://github.com/neurosnap/zmx/releases/download/v$version/$name"
printf '%s  %s\n' "$sha256" "$archive" | shasum -a 256 --check --quiet
tar -xzf "$archive" -C "$1" zmx
printf '%s\n' "$1/zmx"
