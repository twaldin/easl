# Reads what a changes tile compares, after a Stage, Unstage, Discard or one's undo.
# The first line printed is the verdict. An action that changed something then says what it replaced.
# The sections after it are each led by the line $cut, which the caller makes up so that no file has it.
set -f
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_PREFIX GIT_OBJECT_DIRECTORY GIT_COMMON_DIR
export LC_ALL=C GIT_OPTIONAL_LOCKS=0
cut=$1 op=$2 how=$3 size=$4 root=$5 ref=$6 tree=$7 base=$8 path=$9
shift 9
old=$1 a=$2 b=$3 c=$4 d=$5
shift 5
tab=$(printf '\t')

say() { printf '%s\n' "$@"; }
quit() {
  say "$1"
  exit
}
g() { git --literal-pathspecs -c core.fsmonitor=false "$@"; }

cd -P -- "$root" 2>/dev/null || quit missing
prefix=$(g rev-parse --show-prefix 2>/dev/null) && top=$(g rev-parse --show-toplevel) || quit missing
if [ -n "$ref" ]; then
  cd -P -- "$tree" 2>/dev/null && top=$(g rev-parse --show-toplevel) || quit missing
  [ "$(g symbolic-ref -q HEAD)" = "refs/heads/${ref#refs/heads/}" ] || quit commits
fi
cd -P -- "$top" || quit missing
head=$(g rev-parse -q --verify 'HEAD^{commit}') || quit missing
case $base in
HEAD | head) base=$head ;;
merge-base)
  if at=$(g symbolic-ref -q refs/remotes/origin/HEAD); then
    at=${at#refs/remotes/}
  else
    for at in main master ''; do
      g show-ref -q --verify "refs/heads/$at" && break
    done
  fi
  base=$(g merge-base "$at" HEAD) || quit missing
  ;;
*) base=$(g rev-parse -q --verify --end-of-options "$base^{commit}") || quit missing ;;
esac

n=$#
for spec; do
  case $spec in
  '') continue ;;
  /*) ;;
  *) spec=$prefix$spec ;;
  esac
  set -- "$@" "$spec"
done
shift "$n"
[ $# -gt 0 ] || set -- "${prefix:-.}"

# As easld reads the diff that the tile shows: a configured filter never runs for it.
off=
for key in $(g config --name-only --get-regexp '^filter\..*\.(clean|process|required)$'); do
  case $key in
  *[!A-Za-z0-9._-]*) quit missing ;;
  *.required) off="$off -c $key=false" ;;
  *) off="$off -c $key=" ;;
  esac
done
args="$off -c diff.noprefix=false -c diff.mnemonicPrefix=false -c diff.relative=false -c diff.suppressBlankEmpty=false
  diff --no-ext-diff --no-textconv --color=never --no-relative -M -U3 --src-prefix=a/ --dst-prefix=b/
  --submodule=short --ignore-submodules=dirty --full-index"
export args
diffs() { g $args "$@"; }

list() {
  say "$cut" "$top" "$head" "$base" "$cut"
  diffs "$base" -- "$@" || return
  say "$cut"
  g ls-files -z --others --exclude-standard -- "$@" | xargs -0 -n 256 sh -c '
    n=0
    for file; do
      case $file in */) continue ;; -) file=./- ;; esac
      [ -f "$file" ] || [ -L "$file" ] || continue
      [ $n -lt 64 ] || break
      n=$((n + 1))
      git --literal-pathspecs -c core.fsmonitor=false $args --no-index -- /dev/null "$file"
    done
    exit 255' sh 2>/dev/null
  say "$cut"
  diffs --cached "$head" -- "$@" || return
  say "$cut"
  diffs -- "$@" || return
  say "$cut"
  [ "$base" = "$head" ] || diffs "$head" -- "$@" || return
  say "$cut" end
}

# A path has no `..` and no `.git`, and none of its folders is a link, which could lead out.
inside() {
  case $1 in
  '' | /* | .. | ../* | */.. | */../* | .git | .git/* | */.git | */.git/*) return 1 ;;
  esac
  dir=$1
  while [ "$dir" != "${dir%/*}" ]; do
    dir=${dir%/*}
    [ ! -L "$dir" ] || return 1
  done
}

committed() {
  x=$(g ls-tree "$head" -- "$1")
  x=${x%%"$tab"*}
  if [ -n "$x" ]; then printf %s "${x%% *} ${x##* }"; else printf %s -; fi
}

# What the index has at a path; `ita` for `git add -N`, which has no text there yet.
indexed() {
  [ -n "$1" ] || {
    printf %s -
    return
  }
  x=$(g ls-files -s -- "$1")
  x=${x%%"$tab"*}
  x=${x% 0}
  if [ "${x#* }" = "$(git hash-object --stdin </dev/null)" ] && [ "$(committed "$1")" = - ] &&
    [ -z "$(g diff --cached --name-only "$head" -- "$1")" ]; then
    x=ita
  fi
  printf %s "${x:--}"
}

# What the working tree has at a path, hashed as the options say.
held() {
  file=$1
  shift
  if [ -L "$file" ]; then
    printf '120000 %s' "$(printf %s "$(readlink -- "$file")" | git hash-object "$@" --stdin)"
  elif [ -f "$file" ]; then
    x=100644
    [ ! -x "$file" ] || x=100755
    printf '%s %s' "$x" "$(g $off hash-object "$@" -- "$file")"
  elif [ -e "$file" ]; then
    printf other
  else
    printf %s -
  fi
}

# Whether the working tree still has what the tile showed, by Git's hash of it or its bytes' own.
shown() {
  x=$(held "$path")
  [ "${x#100??? }" = "$c" ] && return
  x=$(held "$path" --no-filters)
  [ "${x#100??? }" = "$c" ]
}

# Applies the patch on stdin, which stays open after it.
patch() {
  [ "$how" != reverse ] || set -- -R "$@"
  head -c "$size" | g -c apply.ignoreWhitespace=no apply --whitespace=nowarn "$@" -
}

point() {
  case $2 in
  -) g update-index --force-remove -- "$1" ;;
  ita) g update-index --force-remove -- "$1" && g add -N -- "$1" ;;
  *) g update-index --add --replace --cacheinfo "${2%% *},${2#* },$1" ;;
  esac
}

points() { point "$path" "$b" && { [ -z "$old" ] || point "$old" "$d"; }; }

stage() {
  if [ -n "$old" ] && [ "$(indexed "$old")" != - ]; then
    g add -A -- "$path" "$old"
  else
    g add -A -- "$path"
  fi
}

unstage() { g reset -q "$head" -- "$path" ${old:+"$old"}; }

# Writes a blob to a path by way of a new file beside it, so that no reader sees half of it.
put() {
  if [ "$1" = - ]; then
    rm -f -- "$path" || return
    dir=$path
    while [ "$dir" != "${dir%/*}" ]; do
      dir=${dir%/*}
      rmdir -- "$dir" 2>/dev/null || break
    done
    return 0
  fi
  new=.easl-$cut
  case $path in
  */*) mkdir -p -- "${path%/*}" && new=${path%/*}/$new || return ;;
  esac
  case $1 in
  120000*) ln -s -- "$(git cat-file blob "${1#* }")" "$new" ;;
  *)
    if [ "$2" = smudge ]; then
      g cat-file --filters "--path=$path" "${1#* }"
    else
      git cat-file blob "${1#* }"
    fi >"$new" && case $1 in 100755*) chmod +x "$new" ;; esac
    ;;
  esac && { [ ! -L "$path" ] || rm -f -- "$path"; } && mv -f -- "$new" "$path" && return
  rm -f -- "$new"
  return 1
}

broken() {
  case $why in
  *index.lock*) say locked ;;
  *'does not apply'* | *'does not match'* | *'does not exist'* | *'already exists'*) say stale ;;
  *) say failed ;;
  esac
}

to_index() {
  was=$(indexed "$path") old_was=$(indexed "$old")
  why=$("$@" 2>&1) || {
    broken
    return
  }
  say ok "index$tab$was$tab$(indexed "$path")$tab$old_was$tab$(indexed "$old")"
}

# The bytes it replaces are kept as a Git object first, for its undo.
to_tree() {
  was=$(held "$path" -w --no-filters)
  case $was in other | *' ')
    say failed
    return
    ;;
  esac
  if [ "$op" = discard ] && ! shown; then
    say stale
    return
  fi
  why=$("$@" 2>&1) || {
    broken
    return
  }
  say ok "tree$tab$was$tab$(held "$path" -w --no-filters)$tab-$tab-"
}

act() {
  if [ "$b" = = ]; then
    # Git prints no hash for a pure rename: the index still has what HEAD has at the old name.
    x=$(committed "$old")
    b=$(indexed "$path")
    [ "${b#* }" = "${x#* }" ] || b==
    c=${b#* }
  fi
  if ! inside "$path" || { [ -n "$old" ] && ! inside "$old"; }; then
    say outside
    return
  fi
  if [ -n "$(g ls-files -u -- "$path")" ]; then
    say unmerged
    return
  fi
  case $op in
  stage | unstage | discard)
    # Unstage only puts back HEAD's version, whatever the working tree has.
    if [ "$(committed "$path")" != "$a" ] || [ "$(indexed "$path")" != "$b" ] ||
      { [ "$op-$how" != unstage-file ] && ! shown; } ||
      { [ -n "$old" ] && { [ -e "$old" ] || [ -L "$old" ]; }; }; then
      say stale
      return
    fi
    if [ "$how" != file ]; then
      case $(g check-attr filter -- "$path") in
      *': filter: unspecified' | *': filter: unset') ;;
      *)
        say filtered
        return
        ;;
      esac
    fi
    ;;
  esac
  case $op-$how in
  stage-file) to_index stage ;;
  unstage-file) to_index unstage ;;
  stage-* | unstage-*) to_index patch --cached ;;
  discard-file) to_tree put "$a" smudge ;;
  discard-*) to_tree patch ;;
  index-*)
    if [ "$(indexed "$path")" = "$a" ] && { [ -z "$old" ] || [ "$(indexed "$old")" = "$c" ]; }; then
      to_index points
    elif [ "$how" != file ]; then
      to_index patch --cached
    else
      say stale
    fi
    ;;
  tree-*)
    if [ "$(held "$path" --no-filters)" = "$a" ]; then
      to_tree put "$b"
    elif [ "$how" != file ]; then
      to_tree patch
    else
      say stale
    fi
    ;;
  esac
}

if [ "$op" = list ]; then
  say ok
else
  act
fi
list "$@"
