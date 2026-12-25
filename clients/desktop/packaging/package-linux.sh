#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 2 ]]; then
  echo "Usage: $0 BINARY OUTPUT_DIR" >&2
  exit 2
fi

packaging=$(cd -- "$(dirname -- "$0")" && pwd)
archive="$2/easl-desktop-linux-x64.tar.gz"
mkdir -p -- "$2"
stage=$(mktemp -d "${TMPDIR:-/tmp}/easl-desktop.XXXXXX")
trap 'rm -rf -- "$stage"' EXIT

install -m 0755 -- "$1" "$stage/easl-desktop"
install -m 0755 -- "$packaging/install-linux.sh" "$stage"
install -m 0644 -- "$packaging/easl-desktop.desktop" "$packaging/../README.md" \
  "$packaging/../../../resources/kit/vendor/THIRD_PARTY_LICENSES.txt" "$stage"
mkdir -- "$stage/icons"
install -m 0644 -- "$packaging"/icons/easl-desktop{.svg,-16.png,-32.png,-48.png,-128.png,-256.png} "$stage/icons"
tar -czf "$archive" --owner=0 --group=0 -C "$stage" easl-desktop easl-desktop.desktop install-linux.sh \
  icons/easl-desktop{.svg,-16.png,-32.png,-48.png,-128.png,-256.png} README.md THIRD_PARTY_LICENSES.txt
printf '%s\n' "$archive"
