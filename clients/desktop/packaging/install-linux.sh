#!/usr/bin/env bash
# Installs or updates easl-desktop, and what boards on this machine need, for the current user from
# the archive this script is in, or removes it. Needs no root and changes nothing outside the user's
# own directories. It starts and stops nothing.
set -euo pipefail

usage="Usage: $0 [--quiet]
       $0 --uninstall"

data=${XDG_DATA_HOME:-}
[[ $data == /* ]] || data=$HOME/.local/share
root=$data/easl-desktop
bin=$HOME/.local/bin/easl-desktop
target=$root/current/easl-desktop
applications=$data/applications
entry=$applications/easl-desktop.desktop
icons=$data/icons/hicolor
# What boards on this machine need, each a link into the current version. The app, easld, and other
# machines look for them here, wherever XDG_DATA_HOME is.
declare -A companions=(
  ["$HOME/.local/bin/easld"]=$root/current/easld
  ["$HOME/.local/bin/zmx"]=$root/current/zmx
  ["$HOME/.local/bin/easl"]=$root/current/easl
  ["$HOME/.local/share/easl"]=$root/current/resources
)
# Marks the desktop entry as this script's, to remove.
mark=X-Easl-Installer=install-linux.sh
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
# An app that was only unpacked became a link to the installed one with its first update, which left
# the other files here as they were.
[[ ! -L $here/easl-desktop ]] || here=$(dirname -- "$(readlink -f -- "$here/easl-desktop")")
quiet=

say() { [[ -n $quiet ]] || printf '%s\n' "$*"; }
fail() {
  printf 'install-linux.sh: %s\n' "$*" >&2
  exit 1
}

# A package for apt, dnf and pacman, by what is missing.
declare -A packages=(
  [libxkbcommon.so.0]="libxkbcommon0 libxkbcommon libxkbcommon"
  [libxkbcommon-x11.so.0]="libxkbcommon-x11-0 libxkbcommon-x11 libxkbcommon-x11"
  [libxcb.so.1]="libxcb1 libxcb libxcb"
  [libgcc_s.so.1]="libgcc-s1 libgcc gcc-libs"
  [libfontconfig.so.1]="libfontconfig1 fontconfig fontconfig"
  [libwayland-client.so.0]="libwayland-client0 libwayland-client wayland"
  [libvulkan.so.1]="libvulkan1 vulkan-loader vulkan-icd-loader"
  [Vulkan driver]="mesa-vulkan-drivers mesa-vulkan-drivers vulkan-swrast"
  [wl-clipboard]="wl-clipboard wl-clipboard wl-clipboard"
  [Chrome or Chromium]="chromium chromium chromium"
)

# Arch has a package per GPU, and Ubuntu's Chromium another name.
name_local_packages() {
  local vendor
  for vendor in /sys/class/drm/card*/device/vendor; do
    [[ -r $vendor ]] || continue
    case $(<"$vendor") in
      0x1002) packages[Vulkan driver]="mesa-vulkan-drivers mesa-vulkan-drivers vulkan-radeon" ;;
      0x8086) packages[Vulkan driver]="mesa-vulkan-drivers mesa-vulkan-drivers vulkan-intel" ;;
      0x10de) packages[Vulkan driver]="mesa-vulkan-drivers mesa-vulkan-drivers nvidia-utils" ;;
      *) continue ;;
    esac
    break
  done
  if grep -qsE '^ID(_LIKE)?=.*ubuntu' /etc/os-release; then
    packages[Chrome or Chromium]="chromium-browser chromium chromium"
  fi
}

libraries=
has_library() {
  local dir
  [[ -n $libraries ]] || libraries=$(PATH=$PATH:/usr/sbin:/sbin ldconfig -p 2>/dev/null || true)
  grep -qF "$1 (libc6,x86-64" <<<"$libraries" && return
  local IFS=:
  for dir in ${LD_LIBRARY_PATH:-}; do
    [[ ! -e $dir/$1 ]] || return 0
  done
  return 1
}

has_vulkan_driver() {
  [[ -z ${VK_DRIVER_FILES:-}${VK_ICD_FILENAMES:-} ]] || return 0
  local dir file
  local IFS=:
  for dir in "$data" ${XDG_DATA_DIRS:-/usr/local/share:/usr/share} /etc; do
    for file in "$dir"/vulkan/icd.d/*.json; do
      [[ ! -e $file || $file == *i686* ]] || return 0
    done
  done
  return 1
}

has_browser() {
  [[ -z ${EASL_BROWSER:-} ]] || return 0
  local name
  for name in google-chrome-stable google-chrome chromium chromium-browser microsoft-edge-stable brave brave-browser; do
    ! command -v "$name" >/dev/null || return 0
  done
  return 1
}

# Names what the app would miss on this system, and the command that installs it.
report_missing() {
  local missing=() library column command key names=()
  for library in libxkbcommon.so.0 libxcb.so.1 libgcc_s.so.1 libfontconfig.so.1 libvulkan.so.1; do
    has_library "$library" || missing+=("$library")
  done
  if [[ -n ${WAYLAND_DISPLAY:-} ]]; then
    has_library libwayland-client.so.0 || missing+=(libwayland-client.so.0)
    command -v wl-copy >/dev/null || missing+=(wl-clipboard)
  else
    has_library libxkbcommon-x11.so.0 || missing+=(libxkbcommon-x11.so.0)
  fi
  has_vulkan_driver || missing+=("Vulkan driver")
  has_browser || missing+=("Chrome or Chromium")
  [[ ${#missing[@]} -gt 0 ]] || return 0

  printf 'Missing:\n'
  printf '  %s\n' "${missing[@]}"
  if command -v pacman >/dev/null; then
    column=3 command="sudo pacman -S --needed"
  elif command -v dnf >/dev/null; then
    column=2 command="sudo dnf install"
  elif command -v apt >/dev/null; then
    column=1 command="sudo apt install"
  else
    return 0
  fi
  name_local_packages
  for key in "${missing[@]}"; do
    names+=("$(cut -d' ' -f"$column" <<<"${packages[$key]}")")
  done
  printf 'Install with:\n  %s %s\n' "$command" "${names[*]}"
}

# Prints each icon in the directory $1 with its place in the icon theme.
icon_places() {
  local file size
  for file in "$1"/icons/easl-desktop-*.png; do
    size=${file##*-}
    size=${size%.png}
    printf '%s\t%s\n' "$file" "$icons/${size}x$size/apps/easl-desktop.png"
  done
  printf '%s\t%s\n' "$1/icons/easl-desktop.svg" "$icons/scalable/apps/easl-desktop.svg"
}

refresh_desktop() {
  if [[ -f $icons/icon-theme.cache ]] && command -v gtk-update-icon-cache >/dev/null; then
    gtk-update-icon-cache -qtf "$icons" 2>/dev/null || true
  fi
  # A desktop reads the theme again when its directory changes.
  [[ ! -d $icons ]] || touch -c "$icons"
}

# Moves $1, which this script did not make, out of the way of $version.
move_aside() {
  local to=$1.before-$version count=1
  while [[ -e $to || -L $to ]]; do
    count=$((count + 1))
    to=$1.before-$version-$count
  done
  mv -T -- "$1" "$to"
  say "Moved $1 to $to"
}

# Whether the icon $1 is one that an installed version put there.
known_icon() {
  local icon
  for icon in "$root"/*/icons/"$2"; do
    ! cmp -s -- "$icon" "$1" || return 0
  done
  return 1
}

# Replaces $2 with the file $1 in one step, as mode $3.
put() {
  mkdir -p -- "$(dirname -- "$2")"
  install -m "$3" -- "$1" "$2.$$"
  mv -Tf -- "$2.$$" "$2"
}

# Points the link $2 at $1 in one step.
link() {
  ln -sfn -- "$1" "$2.$$"
  mv -Tf -- "$2.$$" "$2"
}

# Links what boards here need, but only where there is none: another easld or zmx may be running,
# and is its owner's to replace.
link_companions() {
  local at other
  for at in "${!companions[@]}"; do
    other=
    if [[ -e $at || -L $at ]]; then
      other=$at
    elif [[ $at == */bin/* ]]; then
      other=$(type -P "${at##*/}" || true)
    fi
    if [[ -z $other ]]; then
      mkdir -p -- "${at%/*}"
      link "${companions[$at]}" "$at"
    elif [[ $(readlink -- "$other" || true) != "${companions[$at]}" ]]; then
      say "Kept $other"
    fi
  done
}

install_app() {
  local previous new count=1 dir name from to exec running
  if ! version=$("$here/easl-desktop" --version); then
    report_missing >&2
    fail "easl-desktop does not run on this system. Nothing was installed."
  fi
  version=${version#easl-desktop }
  [[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.+-]+)?$ ]] || fail "unknown version: $version"

  [[ ! -e $root/current || -L $root/current ]] || fail "$root/current is not a link"
  mkdir -p -- "$root" "$applications" "$HOME/.local/bin"
  stage=$root/.install-$$
  trap 'rm -rf -- "$stage" "$stage.desktop"' EXIT
  # What an installer that was killed left.
  rm -rf -- "$root"/.install-*
  mkdir -- "$stage" "$stage/icons"
  install -m 0755 -- "$here"/{easl-desktop,easld,zmx,easl,install-linux.sh} "$stage"
  install -m 0644 -- "$here"/{easl-desktop.desktop,README.md,LICENSE,THIRD_PARTY_LICENSES.txt,THIRD_PARTY_NOTICES.md} "$stage"
  install -m 0644 -- "$here"/icons/easl-desktop* "$stage/icons"
  cp -R -- "$here"/{licenses,resources} "$stage"
  # A power cut must not leave the link leading to files without contents.
  find "$stage" -type f -exec sync -- {} +
  previous=$(readlink -- "$root/current" || true)
  # The app may run from the directory of this same version, so that one stays as it is, and
  # the link leads to a whole app at every moment.
  new=$version
  while [[ -e $root/$new || -L $root/$new ]]; do
    count=$((count + 1))
    new=$version.$count
  done
  mv -T -- "$stage" "$root/$new"
  link "$new" "$root/current"

  if [[ -e $bin || -L $bin ]] && [[ $(readlink -- "$bin" || true) != "$target" ]]; then
    move_aside "$bin"
  fi
  link "$target" "$bin"
  link_companions

  while IFS=$'\t' read -r from to; do
    [[ ! -e $to ]] || known_icon "$to" "${from##*/}" || move_aside "$to"
    put "$from" "$to" 0644
  done < <(icon_places "$root/$new")
  [[ ! -e $entry ]] || grep -qsxF "$mark" "$entry" || move_aside "$entry"
  # The entry's own quoting has no simple form for these characters: then PATH finds the app.
  exec="\"$bin\""
  [[ $bin != *[\"\`\$\\%]* ]] || exec=easl-desktop
  while IFS= read -r from; do
    [[ $from != Exec=* ]] || from="Exec=$exec"
    printf '%s\n' "$from"
  done <"$root/$new/easl-desktop.desktop" >"$stage.desktop"
  printf '%s\n' "$mark" >>"$stage.desktop"
  put "$stage.desktop" "$entry" 0644
  refresh_desktop

  # The app that this one replaced stays, to go back to, and so does each one that runs: an app
  # open since several updates, or a zmx that keeps a terminal. It needs its files.
  running=$(readlink -- /proc/[0-9]*/exe 2>/dev/null || true)
  for dir in "$(cd -- "$root" && pwd -P)"/*/; do
    name=$(basename -- "$dir")
    [[ $name != current && $name != "$new" && $name != "$previous" && -f $dir/install-linux.sh ]] || continue
    [[ $'\n'$running != *$'\n'"$dir"* ]] || continue
    rm -rf -- "${dir%/}"
  done

  say "Installed easl-desktop $version"
  [[ :$PATH: == *":$HOME/.local/bin:"* ]] || say "$HOME/.local/bin is not on PATH"
  [[ -z $quiet ]] || return 0
  report_missing
  command -v bun >/dev/null || [[ -x $HOME/.bun/bin/bun ]] || say "For agents on boards here: Bun, from https://bun.sh"
}

uninstall_app() {
  local dir from to at
  [[ -d $root || -L $bin || -e $entry ]] || fail "easl-desktop is not installed in $root"
  if [[ -d $root/current/icons ]]; then
    while IFS=$'\t' read -r from to; do
      ! cmp -s -- "$from" "$to" || rm -f -- "$to"
    done < <(icon_places "$root/current")
  fi
  ! grep -qsxF "$mark" "$entry" || rm -f -- "$entry"
  [[ $(readlink -- "$bin" || true) != "$target" ]] || rm -f -- "$bin"
  for at in "${!companions[@]}"; do
    [[ $(readlink -- "$at" || true) != "${companions[$at]}" ]] || rm -f -- "$at"
  done
  [[ ! -L $root/current ]] || rm -f -- "$root/current"
  for dir in "$root"/*/; do
    [[ ! -f $dir/install-linux.sh ]] || rm -rf -- "${dir%/}"
  done
  rm -rf -- "$root"/.install-* "$root/.easl-update"
  rmdir -- "$root" 2>/dev/null || true
  refresh_desktop
  say "Removed easl-desktop. Its settings stay in ${XDG_CONFIG_HOME:-$HOME/.config}/easl-desktop, and boards in ${XDG_STATE_HOME:-$HOME/.local/state}/easl."
}

case $#:${1:-} in
  0:) install_app ;;
  1:--quiet) quiet=1 && install_app ;;
  1:--uninstall) uninstall_app ;;
  *) printf '%s\n' "$usage" >&2 && exit 2 ;;
esac
