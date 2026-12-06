#!/bin/sh
set -eu
h=$1
tag=$2
[ "${EASL_GUI_GUEST:-}" = agent-gui ]
conf="$HOME/.config/agent-gui/ssh_config"
guest() { ssh -F "$conf" -o BatchMode=yes -o ConnectTimeout=8 agent-gui "$@"; }
g=$(guest 'nice -n 10 mktemp -d /tmp/easl-cef-guest.XXXXXXXX')
case "$g" in /tmp/easl-cef-guest.*) ;; *) exit 65 ;; esac
trap 'guest "nice -n 10 rm -rf \"$g\" && test ! -e \"$g\""' EXIT
trap 'exit 130' HUP INT TERM
guest "nice -n 10 tar -xf - -C '$g'" < "$h/app.tar"
set +e
guest "nice -n 10 /bin/sh -s -- '$g'" <<'GUEST'
set -eu
cd "$1"
root=$(pwd -P)
app="$root/EaslCefProof.app"
out="$root/evidence"
mkdir "$out"
{
  sw_vers
  uname -m
  xcode-select -p
  xcrun --sdk macosx --show-sdk-version
  shasum -a256 "$app/Contents/MacOS/EaslCefProof"
  codesign --verify --deep --strict --verbose=2 "$app"
} > "$out/environment.log" 2>&1
printf 'easl synthetic sandbox sentinel\n' > "$root/sentinel"
chmod 644 "$root/sentinel"
EASL_GUI_GUEST=agent-gui EASL_CEF_OUTPUT="$out" EASL_CEF_SENTINEL="$root/sentinel" \
  /usr/bin/perl -e 'alarm shift; exec @ARGV or die $!;' 35 "$app/Contents/MacOS/EaslCefProof" > "$out/scene.log" 2>&1 &
pid=$!
printf 'owned_app_pid=%s\n' "$pid" >> "$out/environment.log"
owned_processes() {
  ps -ax -o pid=,ppid=,comm= | awk -v prefix="$app/Contents/" 'index($0, prefix) > 0'
}
stop_remaining() {
  owned_processes > "$out/remaining-processes.log"
  while read -r owned parent executable; do
    case "$executable" in "$app"/Contents/*) kill -TERM "$owned" 2>/dev/null || : ;; esac
  done < "$out/remaining-processes.log"
}
trap 'kill -TERM "$pid" 2>/dev/null || :; stop_remaining; exit 130' HUP INT TERM
cua=/Applications/CuaDriver.app/Contents/MacOS/cua-driver
session="EaslCefProof-$pid"
for n in $(jot 54); do
  window=$(awk -v own="pid=$pid" '$1=="own_window" && $2==own && $4=="visible=1" && $5=="key=0" && $6=="active=0" {sub(/^id=/,"",$3); print $3}' "$out/scene.log")
  if [ "${window:-0}" -gt 0 ]; then
    owned_processes > "$out/owned-processes.log"
    if ! /usr/sbin/screencapture -x -o -l "$window" "$out/panel.png" > "$out/capture.log" 2>&1; then
      /usr/bin/perl -e 'alarm shift; exec @ARGV or die $!;' 8 "$cua" call get_window_state \
        "{\"pid\":$pid,\"window_id\":$window,\"include_accessibility_tree\":false,\"max_image_dimension\":0,\"screenshot_out_file\":\"$out/panel.png\",\"session\":\"$session\"}" \
        > "$out/capture.json" 2>> "$out/capture.log" || :
      /usr/bin/perl -e 'alarm shift; exec @ARGV or die $!;' 4 "$cua" call end_session \
        "{\"session\":\"$session\"}" > "$out/capture-cleanup.log" 2>&1 || :
    fi
    break
  fi
  kill -0 "$pid" 2>/dev/null || break
  sleep .4
done
rc=0
wait "$pid" || rc=$?
printf 'app_exit=%s\n' "$rc" >> "$out/environment.log"
stop_remaining
exit "$rc"
GUEST
result=$?
set -e
guest "nice -n 10 tar --exclude evidence/cache -cf - -C '$g' evidence" > "$h/$tag.tar"
exit "$result"
