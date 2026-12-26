#!/bin/sh
# Prints the Homebrew cask for a notarized release: homebrew-cask.sh <version> <sha256 of the macOS archive>.
# The Desktop release workflow writes it to twaldin/homebrew-tap's Casks/easl-desktop.rb.
set -eu

version="${1:-}"
sha256="${2:-}"
printf %s "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || { echo "usage: $0 <version> <sha256 of easl-desktop-macos-arm64.zip>" >&2; exit 2; }
printf %s "$sha256" | grep -Eq '^[0-9a-f]{64}$' || { echo "$0: '$sha256' isn't a SHA-256 (64 lowercase hex digits)" >&2; exit 2; }

cat <<EOF
# Written by twaldin/easl's Desktop release workflow (clients/desktop/packaging/homebrew-cask.sh).
cask "easl-desktop" do
  version "$version"
  sha256 "$sha256"

  url "https://github.com/twaldin/easl/releases/download/desktop-v#{version}/easl-desktop-macos-arm64.zip"
  name "Easl Desktop"
  desc "Board for coding agents: terminals, code, notes and browser tiles"
  homepage "https://easl.sh/"

  livecheck do
    url :url
    strategy :github_latest
  end

  auto_updates true
  depends_on arch: :arm64
  depends_on macos: :sonoma

  app "easl-desktop.app"

  # The archive is notarized and pinned by its sha256, so the flag would only ask for a confirmation.
  postflight_steps do
    run "/usr/bin/xattr", args: ["-dr", "com.apple.quarantine", "{{appdir}}/easl-desktop.app"], must_succeed: false
  end

  uninstall quit: "sh.easl.desktop"

  # Boards stay: they are in ~/Library/Application Support/Easl, which easl.app shares.
  zap trash: [
    "~/Library/Application Support/EaslDesktop",
    "~/Library/Preferences/sh.easl.desktop.plist",
    "~/Library/Saved Application State/sh.easl.desktop.savedState",
  ]
end
EOF
