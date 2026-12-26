#!/usr/bin/env bash
# Signs the app in the archive that package-macos.sh made with the project's Developer ID, has Apple
# notarize it, staples the ticket, and writes the archive for users.
#
#   notarize-macos.sh [--dry-run] ARCHIVE OUTPUT
#
# EASL_SIGN_IDENTITY is the "Developer ID Application: <Name> (<TEAMID>)" in the keychain. The notary
# service takes scripts/notarize.sh's credentials: EASL_NOTARY_KEY (the .p8 file), EASL_NOTARY_KEY_ID
# and EASL_NOTARY_ISSUER, or EASL_NOTARY_APPLE_ID, EASL_NOTARY_PASSWORD and EASL_NOTARY_TEAM_ID.
#
# --dry-run needs none of them and submits nothing. Without an identity it signs ad hoc, with the
# same hardened runtime and entitlements.
set -euo pipefail

dry=
[[ ${1:-} != --dry-run ]] || { dry=1; shift; }
if [[ $# -ne 2 ]]; then
  echo "Usage: $0 [--dry-run] ARCHIVE OUTPUT" >&2
  exit 2
fi
archive=$1 output=$2
fail() { printf 'notarize-macos.sh: %s\n' "$*" >&2; exit 1; }

identity=${EASL_SIGN_IDENTITY:-}
[[ -n $identity || -z $dry ]] || identity=-
[[ -n $dry || $identity == "Developer ID Application: "* ]] || fail "EASL_SIGN_IDENTITY names no Developer ID Application identity"
credentials=()
if [[ -n $dry ]]; then
  :
elif [[ -n ${EASL_NOTARY_KEY:-} ]]; then
  credentials=(--key "$EASL_NOTARY_KEY" --key-id "${EASL_NOTARY_KEY_ID:?}" --issuer "${EASL_NOTARY_ISSUER:?}")
elif [[ -n ${EASL_NOTARY_APPLE_ID:-} ]]; then
  credentials=(--apple-id "$EASL_NOTARY_APPLE_ID" --password "${EASL_NOTARY_PASSWORD:?}" --team-id "${EASL_NOTARY_TEAM_ID:?}")
else
  fail "no notary credentials"
fi

entitlements=$(cd -- "$(dirname -- "$0")/../../../scripts" && pwd)/easl.entitlements
work=$(mktemp -d "${TMPDIR:-/tmp}/easl-notarize.XXXXXX")
trap 'rm -rf -- "$work"' EXIT
pack() { rm -f -- "$2"; ditto -c -k --norsrc --noextattr --noacl --keepParent "$1" "$2"; }

ditto -x -k "$archive" "$work/signed"
app=$work/signed/easl-desktop.app
[[ -d $app ]] || fail "$archive holds no easl-desktop.app"

timestamp=--timestamp
[[ $identity != - ]] || timestamp=--timestamp=none
sign() { codesign --force --options runtime "$timestamp" --sign "$identity" "$@"; }
main=$app/Contents/MacOS/easl-desktop
code=$(find "$app/Contents" -type f -exec file -h {} + | sed -n 's/: *Mach-O.*//p')
# The app seals the programs in it, so they are signed first.
while IFS= read -r program; do
  [[ ${program%/*} == "$app/Contents/MacOS" ]] || fail "$program is not in Contents/MacOS"
  [[ $program == "$main" ]] || sign --prefix sh.easl.desktop. "$program"
done <<<"$code"
sign --entitlements "$entitlements" "$app"
codesign --verify --deep --strict --verbose=2 "$app"
while IFS= read -r program; do
  details=$(codesign -dvv "$program" 2>&1)
  grep -q '^CodeDirectory .*flags=0x[0-9a-f]*([^)]*runtime' <<<"$details" || fail "$program has no hardened runtime"
  [[ $identity == - || $details == *"Timestamp="* ]] || fail "the signature of $program has no secure timestamp"
done <<<"$code"

if [[ -n $dry ]]; then
  pack "$app" "$output"
  ditto -x -k "$output" "$work/unzipped"
  codesign --verify --deep --strict "$work/unzipped/easl-desktop.app"
  echo "notarize-macos.sh: dry run: signed ($identity) with the hardened runtime; nothing submitted" >&2
  printf '%s\n' "$output"
  exit 0
fi

# The service takes an archive, and the app gets its ticket afterwards.
pack "$app" "$work/upload.zip"
# A refused submission may exit non-zero. Its verdict and its log say why.
xcrun notarytool submit "$work/upload.zip" "${credentials[@]}" --wait --output-format json >"$work/submit.json" || true
id=$(plutil -extract id raw "$work/submit.json") || { cat "$work/submit.json" >&2; fail "nothing was submitted"; }
status=$(plutil -extract status raw "$work/submit.json")
xcrun notarytool log "$id" "${credentials[@]}" >&2 || true
[[ $status == Accepted ]] || fail "submission $id is $status"
xcrun stapler staple "$app"
pack "$app" "$output"

# What users get, as they unpack it.
ditto -x -k "$output" "$work/unzipped"
app=$work/unzipped/easl-desktop.app
codesign --verify --deep --strict "$app"
xcrun stapler validate "$app"
verdict=$(spctl --assess --type execute -vvv "$app" 2>&1) || fail "Gatekeeper refuses the app: $verdict"
[[ $verdict == *"source=Notarized Developer ID"* ]] || fail "Gatekeeper does not see the app as notarized: $verdict"
printf '%s\n' "$output"
