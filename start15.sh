set -x
mkdir -p shots; sw_vers | tee shots/versions.txt
gh run download "$GITHUB_RUN_ID" -R twaldin/easl -n easl-desktop-xcode-27 -D dl
clients/desktop/packaging/notarize-macos.sh --dry-run dl/easl-desktop-macos-arm64.zip signed.zip
ditto -x -k signed.zip /Applications
for f in easl-desktop easld zmx; do echo "$f $(vtool -show-build /Applications/easl-desktop.app/Contents/MacOS/$f | grep -E 'minos|sdk' | xargs)"; done | tee -a shots/versions.txt
start() { env -i HOME="$HOME" /usr/bin/open /Applications/easl-desktop.app; sleep 10; }
quit() { osascript -e 'quit app id "sh.easl.desktop"'; sleep 4; }
export EASL_SOCKET="$HOME/Library/Application Support/Easl/easl.sock"; EASL=~/.local/share/easl/bin/easl
start; screencapture -x shots/1-clean-start.png
mkdir -p ~/demo && echo hello > ~/demo/plan.txt
BOARD=$($EASL board.open --root "$HOME/demo" | python3 -c 'import json,sys; d=json.load(sys.stdin); print(d.get("result", d)["board"])')
$EASL object.create --board "$BOARD" --type note --props '{"markdown":"# Plan\n\nBuilt on macOS 26, started on 15."}' --frame '{"x":0,"y":0,"w":360,"h":240}'
$EASL object.create --board "$BOARD" --type terminal --props '{"command":["sh","-c","sw_vers; ls -la; easl system.ping"]}' --frame '{"x":400,"y":0,"w":720,"h":420}'
sleep 5; quit; start; screencapture -x shots/2-dark.png
printf '{"theme":"paper"}' > ~/Library/Application\ Support/EaslDesktop/settings.json
quit; start; screencapture -x shots/3-light.png
ps -axo pid,ppid,command | grep easl-desktop.app | grep -v grep | tee shots/processes.txt
ls ~/Library/Logs/DiagnosticReports | tee shots/crashes.txt
