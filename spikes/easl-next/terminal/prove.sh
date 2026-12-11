#!/usr/bin/env bash
set -euo pipefail
if (( $# < 4 )); then
  echo "usage: bash prove.sh APP EASLD ZMX EVIDENCE [alacritty ghostty ...]" >&2
  exit 2
fi
app=$(realpath -e -- "$1")
daemon=$(realpath -e -- "$2")
zmx=$(realpath -e -- "$3")
evidence=$(realpath -e -- "$4")
shift 4
if (( $# == 0 )); then set -- alacritty ghostty; fi
source_dir=$(cd -- "$(dirname -- "$0")" && pwd)
if (( $(df -B1 --output=avail /tmp | tail -1) < 40 * 1024**3 )); then
  echo "stop: 40 GiB disk floor" >&2
  exit 1
fi
scratch=$(mktemp -d /tmp/easl-terminal.XXXXXXXX)
trap 'rm -rf -- "$scratch"' EXIT
mkdir -m 700 -- "$scratch/home" "$scratch/runtime"
lib=${LD_LIBRARY_PATH:-}
cd -- "$scratch"
env -i PATH=/usr/bin:/bin HOME="$scratch/home" SHELL=/bin/sh LANG=C.UTF-8 \
  XDG_RUNTIME_DIR="$scratch/runtime" XDG_STATE_HOME="$scratch/home/state" \
  TMPDIR="$scratch/runtime" DBUS_SYSTEM_BUS_ADDRESS="unix:path=$scratch/runtime/no-system-bus" \
  DBUS_SESSION_BUS_ADDRESS="unix:path=$scratch/runtime/no-session-bus" \
  LD_LIBRARY_PATH="$lib" XMODIFIERS=@im=none \
  EASL_SPIKE_PROFILE="${EASL_SPIKE_PROFILE:-0}" \
  VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json LP_NUM_THREADS=4 \
  xvfb-run -a -f "$scratch/runtime/Xauthority" -s '-screen 0 1200x860x24 -nolisten tcp' \
  /usr/bin/python3 -u "$source_dir/prove.py" "$app" "$daemon" "$zmx" "$evidence" "$@"
