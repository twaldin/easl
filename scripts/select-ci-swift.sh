#!/bin/bash
set -euo pipefail

if [[ -n ${ImageOS:-} || -n ${ImageVersion:-} ]]; then
    printf 'Runner image: %s %s\n' "${ImageOS:-}" "${ImageVersion:-}"
fi
sudo xcode-select -s /Applications/Xcode_27.0.app/Contents/Developer
# Without SDKROOT, xcrun takes the SDK matching the runner's macOS. When that macOS is newer than Xcode 27.0's
# SDK, it is the Command Line Tools SDK, which Xcode 27.0 cannot locate. Pin Xcode's SDK for every later step.
raw_sdkroot=$(xcrun --sdk macosx --show-sdk-path && printf .)
raw_sdkroot=${raw_sdkroot%.}
SDKROOT=${raw_sdkroot%$'\n'}
if [[ -z $SDKROOT || $SDKROOT == *$'\n'* ]]; then
    echo 'Expected a single-line macOS SDK path from xcrun' >&2
    exit 1
fi
export SDKROOT
if [[ -n ${GITHUB_ENV:-} ]]; then
    printf 'SDKROOT=%s\n' "$SDKROOT" >> "$GITHUB_ENV"
fi
swift_version=$(swift --version)
printf '%s\n' "$swift_version"
if ! printf '%s\n' "$swift_version" | grep -Eq 'Swift version 6\.4(\.|[[:space:]])'; then
    echo 'Select the Swift 6.4 toolchain' >&2
    exit 1
fi
xcode_version=$(xcodebuild -version)
printf '%s\n' "$xcode_version"
if [ "$xcode_version" != $'Xcode 27.0\nBuild version 27A266a' ]; then
    echo 'Expected Xcode 27.0 build 27A266a' >&2
    exit 1
fi
xcrun --show-sdk-version
