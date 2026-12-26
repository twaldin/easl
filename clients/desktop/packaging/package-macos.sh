#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 2 ]]; then
  echo "Usage: $0 BINARY OUTPUT_DIR" >&2
  exit 2
fi

packaging=$(cd -- "$(dirname -- "$0")" && pwd)
version=$(python3 -c 'import sys, tomllib; print(tomllib.load(open(sys.argv[1], "rb"))["package"]["version"])' "$packaging/../Cargo.toml")
# Apple bundle versions use only the numeric part of the Cargo version.
version=${version%%[-+]*}
archive="$2/easl-desktop-macos-arm64.zip"
mkdir -p -- "$2"
stage=$(mktemp -d "${TMPDIR:-/tmp}/easl-desktop.XXXXXX")
trap 'rm -rf -- "$stage"' EXIT

app="$stage/easl-desktop.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources/licenses"
install -m 0755 "$1" "$app/Contents/MacOS/easl-desktop"
cp "$packaging/Info.plist.in" "$app/Contents/Info.plist"
cp "$packaging/../../../resources/kit/vendor/THIRD_PARTY_LICENSES.txt" "$packaging/icons/easl-desktop.icns" \
  "$app/Contents/Resources/"
cp "$packaging"/../assets/fonts/LICENSE-* "$app/Contents/Resources/licenses/"
plutil -replace CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
plutil -replace CFBundleVersion -string "$version" "$app/Contents/Info.plist"
codesign --force --sign - "$app"
ditto -c -k --norsrc --noextattr --noacl --keepParent "$app" "$archive"
printf '%s\n' "$archive"
