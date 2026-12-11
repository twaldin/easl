#!/bin/sh
set -eu
[ "${EASL_GUI_GUEST:-}" = agent-gui ]
h=$1
tag=$2
/bin/sh "$h/audit-prior.sh"
conf="$HOME/.config/agent-gui/ssh_config"
guest() { ssh -F "$conf" -o BatchMode=yes -o ConnectTimeout=8 agent-gui "$@"; }
g=$(guest 'nice -n 10 mktemp -d /private/tmp/easl-mac-cef-scene.XXXXXXXX')
case "$g" in /private/tmp/easl-mac-cef-scene.????????) ;; *) exit 65 ;; esac
cleanup() {
  guest "nice -n 10 /bin/sh -s -- '$g'" <<'GUEST'
set -eu
root=$1
owned() {
  processes=$(/bin/ps -axww -o pid=,comm=) || return 1
  printf '%s\n' "$processes" | awk -v path="$root/" -v alias="${root#/private}/" '
    index($2,path)==1 || index($2,alias)==1 {print $1}'
}
pids=$(owned)
if [ -n "$pids" ]; then
  printf 'still-owned executable PIDs before TERM: %s\n' "$pids"
  for pid in $pids; do
    executable=$(/bin/ps -ww -p "$pid" -o comm=) || continue
    case "$executable" in "$root"/*|"${root#/private}"/*) kill -TERM "$pid" 2>/dev/null || : ;; esac
  done
  for i in 1 2 3 4 5; do
    [ -n "$(owned)" ] || break
    sleep 1
  done
fi
pids=$(owned)
[ -z "$pids" ] || { printf 'owned processes still present; retaining exact scratch: %s\n' "$pids"; exit 1; }
printf 'owned guest processes=0 root=%s\n' "$root"
[ ! -L "$root" ] && [ -d "$root" ] && [ -O "$root" ] && [ "$(cd "$root" && pwd -P)" = "$root" ]
/bin/rm -rf "$root"
[ ! -e "$root" ] && [ ! -L "$root" ]
printf 'owned guest scratch absent: %s\n' "$root"
GUEST
}
trap 'rc=$?; trap - EXIT; cleanup || exit 1; exit "$rc"' EXIT
trap 'exit 130' HUP INT TERM
printf 'owned guest scratch: %s\n' "$g"
guest "nice -n 10 tar -xf - -C '$g'" < "$h/app.tar"
rc=0
guest "nice -n 10 /bin/sh -s -- '$g'" <<'GUEST' || rc=$?
set -eu
cd "$1"
root=$(pwd -P)
app="$root/EaslMacSandboxScene.app"
broker="$root/EaslCefProof.app"
exe="$app/Contents/MacOS/EaslMacSandboxScene"
out="$root/evidence"
mkdir "$out"
for id in dev.easl.sandboxscene dev.easl.sandboxscene.cef; do
  plist="$HOME/Library/Preferences/$id.plist"
  if [ -e "$plist" ] || [ -L "$plist" ]; then
    printf 'probe preference domain already exists: %s\n' "$id" > "$out/environment.log"
    exit 1
  fi
done
{
  sw_vers
  uname -m
  sysctl hw.ncpu hw.memsize
  uptime
  shasum -a 256 -c app.sha256
  codesign --verify --deep --strict --verbose=2 "$app"
  codesign --verify --deep --strict --verbose=2 "$broker"
} > "$out/environment.log" 2>&1
printf 'easl synthetic renderer sandbox sentinel\n' > "$root/sentinel"
EASL_GUI_GUEST=agent-gui EASL_SCENE_OUTPUT="$out" EASL_CEF_SENTINEL="$root/sentinel" \
  EASL_CEF_BROKER="$broker/Contents/MacOS/EaslCefProof" RUST_BACKTRACE=1 \
  /usr/bin/perl -e 'alarm shift; exec @ARGV or die $!;' 95 "$exe" > "$out/scene.log" 2>&1 &
pid=$!
printf 'owned_app_pid=%s\n' "$pid" >> "$out/environment.log"
trap 'kill -TERM "$pid" 2>/dev/null || :; wait "$pid" 2>/dev/null || :; exit 130' HUP INT TERM
rc=0
wait "$pid" || rc=$?
if [ -e "$HOME/Library/Preferences/dev.easl.sandboxscene.plist" ] ||
   [ -e "$HOME/Library/Preferences/dev.easl.sandboxscene.cef.plist" ]; then
  printf 'unexpected probe preference domain found\n' >> "$out/environment.log"
  rc=1
else
  printf 'probe preference domains absent before and after\n' >> "$out/environment.log"
fi
printf 'app_exit=%s\n' "$rc" >> "$out/environment.log"
if grep -q 'method=cua_driver\|CAPTURE_FALLBACK' "$out/scene.log" &&
   ! grep -Eq '^CUA_END_SESSION .* status=exit status: 0$' "$out/scene.log"; then
  /usr/bin/perl -e 'alarm shift; exec @ARGV or die $!;' 8 /Applications/CuaDriver.app/Contents/MacOS/cua-driver call end_session \
    "{\"session\":\"EaslMacSandboxScene-$pid\"}" > "$out/capture-cleanup.log" 2>&1 || rc=1
fi
exit "$rc"
GUEST
guest "nice -n 10 tar -cf - --exclude 'cache' --exclude 'cache/*' -C '$g' evidence" > "$h/$tag.tar"
exit "$rc"
