#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 4 ]]; then
  echo "Usage: $0 EASL_DESKTOP EASLD ZMX OUTPUT_DIR" >&2
  exit 2
fi

packaging=$(cd -- "$(dirname -- "$0")" && pwd)
repo=$(cd -- "$packaging/../../.." && pwd)
archive="$4/easl-desktop-linux-x64.tar.gz"
mkdir -p -- "$4"
stage=$(mktemp -d "${TMPDIR:-/tmp}/easl-desktop.XXXXXX")
trap 'rm -rf -- "$stage"' EXIT

install -m 0755 -- "$1" "$stage/easl-desktop"
install -m 0755 -- "$2" "$stage/easld"
install -m 0755 -- "$3" "$stage/zmx"
install -m 0755 -- "$packaging/easl" "$packaging/install-linux.sh" "$stage"
install -m 0644 -- "$packaging/easl-desktop.desktop" "$packaging/../README.md" "$repo/LICENSE" \
  "$repo/THIRD_PARTY_NOTICES.md" "$repo/resources/kit/vendor/THIRD_PARTY_LICENSES.txt" "$stage"
mkdir -- "$stage/icons" "$stage/licenses"
install -m 0644 -- "$packaging"/../assets/fonts/LICENSE-* "$stage/licenses"
install -m 0644 -- "$packaging"/icons/easl-desktop{.svg,-16.png,-32.png,-48.png,-128.png,-256.png} "$stage/icons"
# What terminals and the agents in them use, as scripts/bundle.sh puts it in the Mac app.
mkdir -p -- "$stage"/resources/clients/{python,ts}
cp -R -- "$repo"/{bin,cli,extensions,schema,skills} "$stage/resources"
cp -R -- "$repo/clients/python/easl_sdk" "$stage/resources/clients/python"
cp -R -- "$repo/clients/ts/src" "$stage/resources/clients/ts"
find "$stage/resources" \( -name '*.test.ts' -o -name __pycache__ \) -prune -exec rm -rf -- {} +
(cd -- "$stage" && tar -czf - --owner=0 --group=0 --mode=u=rwX,go=rX -- *) >"$archive"
printf '%s\n' "$archive"
