set -eu
mode=${1:-} instance=${2:-} session=${3:-}
fail() { printf '%s\n' "easl: $1" >&2; exit 2; }
component() {
  case $1 in ''|.*|*[!A-Za-z0-9._-]*) fail 'invalid staging name' ;; esac
}
case $mode in sweep) ;; *) component "$instance"; component "$session" ;; esac
case $mode in
  stage)
    [ "$#" = 5 ] || fail 'invalid stage arguments'
    name=$4 size=$5
    component "$name"
    case $size in ''|*[!0-9]*) fail 'invalid image size' ;; esac ;;
  discard) [ "$#" = 3 ] || fail 'invalid discard arguments' ;;
  sweep) [ "$#" = 1 ] || fail 'invalid sweep arguments' ;;
  *) fail 'invalid staging operation' ;;
esac
umask 077
base=${EASL_PASTE_BASE:-${TMPDIR:-/tmp}}
case $base in /*) ;; *) fail 'staging base is not absolute' ;; esac
base=$(CDPATH= cd -P -- "$base" && pwd -P) || fail 'staging base is unavailable'
uid=$(id -u)
root="${base%/}/easl-paste-$uid"
case $(uname -s) in Darwin) stat_owner() { stat -f '%u' "$1"; } ;; *) stat_owner() { stat -c '%u' "$1"; } ;; esac
private_directory() {
  [ ! -L "$1" ] && [ -d "$1" ] && [ "$(stat_owner "$1")" = "$uid" ] || fail 'unsafe staging directory'
  chmod 700 "$1" || fail 'cannot protect staging directory'
}
if [ ! -e "$root" ] && [ ! -L "$root" ]; then
  [ "$mode" = stage ] || exit 0
  mkdir "$root" 2>/dev/null || [ -d "$root" ] || fail 'cannot create staging root'
fi
private_directory "$root"
if ! find "$root" -mindepth 3 -maxdepth 3 -type f -mtime +6 -exec rm -f {} +; then
  [ "$mode" != sweep ] || fail 'cannot expire image copies'
fi
[ "$mode" != sweep ] || exit 0
instance_dir="$root/$instance"
dir="$instance_dir/$session"
for folder in "$instance_dir" "$dir"; do
  if [ ! -e "$folder" ] && [ ! -L "$folder" ]; then
    [ "$mode" != discard ] || exit 0
    mkdir "$folder" 2>/dev/null || [ -d "$folder" ] || fail 'cannot create staging directory'
  fi
  private_directory "$folder"
done
if [ "$mode" = discard ]; then
  rm -rf -- "$dir"
  exit 0
fi
part=$(mktemp "$dir/.part.XXXXXX") || fail 'cannot create image file'
trap 'rm -f -- "$part"' EXIT
trap 'exit 1' HUP INT TERM PIPE
cat > "$part" || fail 'image transfer failed'
actual=$(wc -c < "$part" | tr -d '[:space:]')
[ "$actual" = "$size" ] || fail 'image arrived incomplete'
chmod 600 "$part" || fail 'cannot protect image file'
dest="$dir/$name"
[ ! -e "$dest" ] && [ ! -L "$dest" ] || fail 'image name already exists'
ln "$part" "$dest" 2>/dev/null || fail 'image name already exists'
rm -f -- "$part"
trap - EXIT HUP INT TERM PIPE
printf '%s\n' "$dest"
