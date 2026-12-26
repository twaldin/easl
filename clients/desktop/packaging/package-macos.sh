#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 4 ]]; then
  echo "Usage: $0 EASL_DESKTOP EASLD ZMX OUTPUT_DIR" >&2
  exit 2
fi

packaging=$(cd -- "$(dirname -- "$0")" && pwd)
repo=$(cd -- "$packaging/../../.." && pwd)
version=$(python3 -c 'import sys, tomllib; print(tomllib.load(open(sys.argv[1], "rb"))["package"]["version"])' "$packaging/../Cargo.toml")
# Apple bundle versions use only the numeric part of the Cargo version.
version=${version%%[-+]*}
archive="$4/easl-desktop-macos-arm64.zip"
mkdir -p -- "$4"
stage=$(mktemp -d "${TMPDIR:-/tmp}/easl-desktop.XXXXXX")
trap 'rm -rf -- "$stage"' EXIT

# Programs alone go in MacOS. codesign would sign a script there too, in extended attributes, which
# the archive drops.
app="$stage/easl-desktop.app"
resources="$app/Contents/Resources"
mkdir -p "$app/Contents/MacOS" "$resources/licenses"
install -m 0755 "$1" "$app/Contents/MacOS/easl-desktop"
install -m 0755 "$2" "$app/Contents/MacOS/easld"
install -m 0755 "$3" "$app/Contents/MacOS/zmx"
cp "$packaging/Info.plist.in" "$app/Contents/Info.plist"
cp "$repo/LICENSE" "$repo/THIRD_PARTY_NOTICES.md" "$repo/resources/kit/vendor/THIRD_PARTY_LICENSES.txt" \
  "$packaging/icons/easl-desktop.icns" "$resources"
cp "$packaging"/../assets/fonts/LICENSE-* "$resources/licenses/"
"$packaging/agent-files.sh" "$resources/easl"
# Python would write bytecode beside the client, and a new file breaks the app's signature. A file by the
# name of the directory for it keeps Python from that.
find "$resources/easl/clients/python" -type d -exec touch {}/__pycache__ \;
plutil -replace CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
plutil -replace CFBundleVersion -string "$version" "$app/Contents/Info.plist"
codesign --force --sign - "$app"/Contents/MacOS/{easld,zmx}
codesign --force --sign - "$app"
ditto -c -k --norsrc --noextattr --noacl --keepParent "$app" "$archive"
printf '%s\n' "$archive"
