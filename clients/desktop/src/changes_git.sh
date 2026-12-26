# Reads what a changes tile compares (`list`), looks whether that may have changed (`look`), or does a Stage,
# Unstage or Discard, or takes one back (`undo`).
# The first line printed is the verdict. An action first prepares everything it writes. Then it looks once
# more that nothing changed, and publishes it in one step. What it replaced stays in $keep for its undo.
set -f
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_PREFIX GIT_OBJECT_DIRECTORY GIT_COMMON_DIR
export LC_ALL=C GIT_OPTIONAL_LOCKS=0
cut=$1 op=$2 root=$3 ref=$4 base=$5 tip=$6
shift 6
tab=$(printf '\t') nl='
'

say() { printf '%s\n' "$@"; }
quit() {
  say "$1"
  exit
}
g() { git --literal-pathspecs -c core.fsmonitor=false "$@"; }

# The dot keeps a line break that a name ends in, which `$(...)` drops. Such a repository is refused.
cd -P -- "$root" 2>/dev/null || quit missing
prefix=$(g rev-parse --show-prefix 2>/dev/null) && top=$(g rev-parse --show-toplevel && echo .) || quit missing
if [ -n "$ref" ]; then
  # The worktree that has the branch checked out. Without one, only its commits are left to compare.
  tree=$(g worktree list --porcelain | while IFS=' ' read -r word rest; do
    # In `$(...)`, the shell of macOS needs the pattern's first parenthesis.
    case $word in
    (worktree) at=$rest ;;
    (branch) [ "$rest" != "refs/heads/${ref#refs/heads/}" ] || say "$at" ;;
    esac
  done)
  if [ -n "$tree" ]; then
    cd -P -- "$tree" 2>/dev/null && top=$(g rev-parse --show-toplevel && echo .) || quit missing
  else
    case $op in list | look) tip=$ref ;; *) quit missing ;; esac
  fi
fi
top=${top%"$nl".}
cd -P -- "$top" && dir=$(g rev-parse --absolute-git-dir && echo .) || quit missing
dir=${dir%"$nl".}
case $top$dir in *"$nl"*) quit missing ;; esac
head=$(g rev-parse -q --verify 'HEAD^{commit}') || quit missing

# As easld reads the diff that the tile shows: a configured filter never runs for it.
off=
for key in $(g config --name-only --get-regexp '^filter\..*\.(clean|process|required)$'); do
  case $key in
  *[!A-Za-z0-9._-]*) quit missing ;;
  *.required) off="$off -c $key=false" ;;
  *) off="$off -c $key=" ;;
  esac
done

# Prints the same for as long as `list` would. The times of files can move without a change.
look() {
  how='-c %n:%y:%s'
  stat $how / >/dev/null 2>&1 || how='-f %N:%Fm:%z'
  {
    g for-each-ref
    g symbolic-ref -q HEAD
    say "$head"
    if [ -z "$tip" ]; then
      stat $how -- "$dir/index"
      g $off -c diff.relative=false diff --no-ext-diff --ignore-submodules=dirty --name-only -z -- "$@" | xargs -0 stat $how --
      g ls-files -z --others --exclude-standard -- "$@" | xargs -0 -n 256 sh -c 'stat "$@"; exit 255' sh $how --
    fi
  } 2>&1 | cksum
}

list() {
  # The branch that others go into.
  if main=$(g symbolic-ref -q refs/remotes/origin/HEAD); then
    main=${main#refs/remotes/}
  else
    for main in main master ''; do
      g show-ref -q --verify "refs/heads/$main" && break
    done
  fi
  case $base in
  HEAD | head) at=HEAD ;;
  merge-base) at=$main ;;
  *) at=$base ;;
  esac
  from=$(g rev-parse -q --verify --end-of-options "$at^{commit}") || quit missing
  to=$head named=$tip
  if [ -n "$tip" ]; then
    to=$(g rev-parse -q --verify --end-of-options "$tip^{commit}") || quit missing
  else
    named=$(g symbolic-ref -q --short HEAD)
  fi
  if [ -n "$tip" ] || [ "$base" = merge-base ]; then
    from=$(g merge-base "$from" "$to") || quit missing
  fi

  # A file over 1 MiB shows as a binary one does, by its name alone.
  args="$off -c diff.noprefix=false -c diff.mnemonicPrefix=false -c diff.relative=false -c diff.suppressBlankEmpty=false
    -c core.bigFileThreshold=1m
    diff --no-ext-diff --no-textconv --color=never --no-relative -M -U3 --src-prefix=a/ --dst-prefix=b/
    --submodule=short --ignore-submodules=dirty --full-index"
  export args
  seen=$(look "$@") loose=0
  [ -n "$tip" ] || loose=$(g ls-files -z --others --exclude-standard -- "$@" | tr '\000' '\n' | grep -vc '/$')
  # Each section is led by the line $cut, which the caller makes up so that no file has it.
  verdict=ok
  [ -z "$tip" ] || verdict=commits
  say $verdict "$cut" "$top" "$prefix" "$dir" "$to" "$from" "$named" "$at" "$main" "$seen" "$loose" "$cut"
  if [ -n "$tip" ]; then
    g $args "$from" "$to" -- "$@" || return
    say "$cut" "$cut" "$cut" "$cut" "$cut" end
    return
  fi
  g $args "$from" -- "$@" || return
  say "$cut"
  g ls-files -z --others --exclude-standard -- "$@" | xargs -0 -n 256 sh -c '
    n=0
    for file; do
      case $file in */) continue ;; -) file=./- ;; esac
      [ -f "$file" ] || [ -L "$file" ] || continue
      [ $n -lt 200 ] || break
      n=$((n + 1))
      git --literal-pathspecs -c core.fsmonitor=false $args --no-index -- /dev/null "$file"
    done
    exit 255' sh 2>/dev/null
  say "$cut"
  g $args --raw --no-abbrev --cached "$head" -- "$@" || return
  say "$cut"
  g $args --raw --no-abbrev --no-renames -- "$@" || return
  say "$cut"
  [ "$from" = "$head" ] || g $args "$head" -- "$@" || return
  say "$cut" end
}

case $op in
list | look)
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
  "$op" "$@"
  exit
  ;;
esac

began=$(date +%s)
limit=$1 size=$2 place=$3 path=$4 old=$5
shift 5
# What HEAD, the index and the working tree must have at the path, then HEAD and the index at its old name.
at_head=$1 at_index=$2 at_work=$3 old_head=$4 old_index=$5
shift 5
case $op in
undo) token=$1 to_index=$2 to_old=$3 to_work=$4 how=file ;;
*)
  exec=$1 edits=$2 how=file
  [ -z "$edits" ] || how=hunk
  ;;
esac

# A path has no `..` and no `.git`, and none of its folders is a link, which could lead out.
inside() {
  case $1 in
  '' | /* | .. | ../* | */.. | */../* | .git | .git/* | */.git | */.git/*) return 1 ;;
  esac
  x=$1
  while [ "$x" != "${x%/*}" ]; do
    x=${x%/*}
    [ ! -L "$x" ] || return 1
  done
}

committed() {
  x=$(g ls-tree "$head" -- "$1")
  x=${x%%"$tab"*}
  # A folder there is no file.
  case $x in '' | 040000*) printf %s - ;; *) printf %s "${x%% *} ${x##* }" ;; esac
}

# The index's mode and blob of exactly this path, `-` for none, or `ita` for `git add -N`, which has no
# text there yet. Anything else is `other`: a conflict, a flag such as sparse checkout's, or a folder
# where the path has a file or the other way round.
indexed() {
  x=$(g ls-files -sv -- "$1")
  case $x in
  '')
    x=$1
    while [ "$x" != "${x%/*}" ]; do
      x=${x%/*}
      if g rev-parse -q --verify ":0:$x" >/dev/null 2>&1; then
        printf other
        return
      fi
    done
    printf %s -
    return
    ;;
  'H '*) ;;
  *)
    printf other
    return
    ;;
  esac
  x=${x%%"$tab"*}
  x=${x#H }
  x=${x% 0}
  if [ "$(g rev-parse -q --verify ":0:$1" 2>/dev/null)" != "${x#* }" ]; then
    x=other
  elif [ "${x#* }" = "$(git hash-object --stdin </dev/null)" ] && [ "$(committed "$1")" = - ] &&
    [ -z "$(g diff --cached --name-only "$head" -- "$1")" ]; then
    x=ita
  fi
  printf %s "$x"
}

# A file's kind, the hash of its very bytes and its permissions as `ls` has them, `-` for no file, or
# `other` for a folder and the like.
held() {
  if [ -L "$1" ]; then
    x="120000 $(readlink -n -- "$1" | git hash-object --stdin)"
  elif [ -f "$1" ]; then
    x=100644
    [ ! -x "$1" ] || x=100755
    x="$x $(git hash-object --stdin <"$1")"
    case $x in *' ') ;; *) x="$x $(printf %.10s "$(ls -ld -- "$1")")" ;; esac
  elif [ -e "$1" ]; then
    x=other
  else
    x=-
  fi
  case $x in *' ') x=other ;; esac
  printf %s "$x"
}

# Whether HEAD and the index still have what the tile showed, or for an undo of a Stage or Unstage, the index
# what that left. A Discard changes only the file, and so does its undo.
unmoved() {
  [ "$op" != undo ] || [ -n "$index_only" ] || return 0
  [ "$(indexed "$path")" = "$at_index" ] || return
  [ -z "$old" ] || [ "$(indexed "$old")" = "$old_index" ] || return
  [ "$op" != undo ] || return 0
  [ "$(g rev-parse -q --verify 'HEAD^{commit}')" = "$head" ] &&
    [ "$(committed "$path")" = "$at_head" ] && { [ -z "$old" ] || [ "$(committed "$old")" = "$old_head" ]; }
}

filtered() {
  case $(g check-attr filter -- "$path") in
  *': filter: unspecified' | *': filter: unset') return 1 ;;
  esac
}

# Nobody would hear of an action that ends once the viewer has given up on it.
in_time() { [ $(($(date +%s) - began)) -lt "$limit" ] || quit slow; }

# Gives the file $1 the name $name, unless something has taken it.
settle() {
  [ ! -e "$name" ] && [ ! -L "$name" ] || return
  if [ ! -L "$1" ] && ln -- "$1" "$name" 2>/dev/null; then
    rm -f -- "$1"
    return
  fi
  mv -n -- "$1" "$name" 2>/dev/null
  [ ! -e "$1" ] && [ ! -L "$1" ]
}

keep=$dir/easl/$cut lock= fresh= aside= kept=
# Moved and not copied: what a program still writes to the file it has open is there too.
stow() {
  if mv -f -- "$aside" "$keep/moved" 2>/dev/null; then
    mv -f -- "$keep/moved" "$keep/work"
  else
    rm -f -- "$keep/moved"
    [ "$(held "$aside")" != "$was" ] || rm -f -- "$aside"
  fi
}
clean() {
  trap '' HUP INT TERM
  if [ -n "$aside" ] && { [ -e "$aside" ] || [ -L "$aside" ]; }; then
    if settle "$aside"; then kept=; else stow; fi
  fi
  [ -z "$fresh" ] || rm -f -- "$fresh"
  [ -z "$lock" ] || rm -f -- "$lock"
  [ -n "$kept" ] || rm -rf -- "$keep"
}

[ "$dir" = "$place" ] || quit stale
if [ "$op" = undo ]; then
  # A receipt still asked for is not an old one.
  { [ -d "$dir/easl/$token" ] && touch -- "$dir/easl/$token"; } 2>/dev/null || quit stale
fi
# To undo a Stage or an Unstage changes only the index. The file may have gone on since.
index_only=
[ "$op" != undo ] || [ "$to_work" != "$at_work" ] || index_only=1
was=$at_work converted=
if [ -z "$index_only" ]; then
  inside "$path" && { [ -z "$old" ] || inside "$old"; } || quit outside
  was=$(held "$path")
fi
# Without the permissions, which Git does not show.
seen=${was% -*}
if [ "$op" = undo ]; then
  [ "$was" = "$at_work" ] || quit stale
else
  [ -z "$old" ] || { [ ! -e "$old" ] && [ ! -L "$old" ]; } || quit stale
  if [ "${seen#100??? }" != "${at_work#100??? }" ]; then
    # Git shows a file with converted line endings as it would store it, by the hash of that.
    case $seen in 100*) ;; *) quit stale ;; esac
    converted=1
    [ "$(g $off hash-object "--path=$path" --stdin <"$path")" = "${at_work#100??? }" ] || quit stale
  fi
  [ "${seen%% *}" = "${at_work%% *}" ] || [ "$(g config --type=bool core.fileMode)" = false ] || quit stale
fi
unmoved || quit stale

trap clean EXIT
trap 'exit 1' HUP INT TERM
(umask 077 && mkdir -p -- "$dir/easl" && mkdir -- "$keep") || quit failed

# The lines of $keep/from, from line $1 on, $2 of them.
lines() { [ "$2" -eq 0 ] || tail -n "+$1" "$keep/from" | head -n "$2"; }
# The bytes of stdin, which stays open after them, from byte $1 on, $2 of them.
bytes() { [ "$2" -eq 0 ] || tail -c "+$1" "$keep/edits" | head -c "$2"; }
count() { echo $(($(wc -c <"$1"))); }
# Makes $keep/new out of $keep/from. An edit names a line, how many lines go, and how many bytes of stdin
# those lines must have and how many take their place.
splice() {
  [ -z "$converted" ] || [ "$op" != discard ] || quit converted
  ! filtered || quit converted
  # The link may end before all of it is here.
  head -c "$size" >"$keep/edits"
  [ "$(count "$keep/edits")" -eq "$size" ] || quit failed
  from=1 at=1 length=$(count "$keep/from")
  set -- $edits
  while [ $# -gt 0 ]; do
    lines "$from" $(($1 - from)) >>"$keep/new"
    lines "$1" "$2" >"$keep/there"
    bytes "$at" "$3" | cmp -s - "$keep/there" || quit stale
    bytes $((at + $3)) "$4" >>"$keep/new"
    from=$(($1 + $2)) at=$((at + $3 + $4)) length=$((length - $3 + $4))
    shift 4
  done
  tail -n "+$from" "$keep/from" >>"$keep/new"
  # Nor may a full disk cut it short.
  [ "$(count "$keep/new")" -eq "$length" ] || quit failed
}

# Git on the new index. The variable leads the command itself: before a function, old shells keep it set.
n() { GIT_INDEX_FILE=$keep/next git --literal-pathspecs -c core.fsmonitor=false "$@"; }

# What the index is to have, whose text is in Git before the index is touched.
prepare_index() {
  want_old=$old_index
  case $op-$how in
  stage-file)
    [ -z "$old" ] || want_old=-
    if [ "$at_work" = - ]; then
      want=-
      return
    fi
    [ ! -e "$dir/index" ] || cp -p -- "$dir/index" "$keep/next" || quit failed
    n update-index --add -- "$path" 2>/dev/null || quit failed
    want=$(GIT_INDEX_FILE=$keep/next && export GIT_INDEX_FILE && indexed "$path")
    rm -f -- "$keep/next"
    # Unless a filter has its say, Git stores just what the tile showed.
    [ "${want#* }" = "${at_work#* }" ] || filtered || quit stale
    ;;
  unstage-file)
    want=$at_head
    [ -z "$old" ] || want_old=$old_head
    ;;
  undo-*)
    want=$to_index want_old=$to_old
    stored "$want" index && stored "$want_old" old || quit stale
    ;;
  *)
    git cat-file blob "${at_index#* }" >"$keep/from" || quit failed
    splice
    want="${at_index%% *} $(git hash-object -w --stdin <"$keep/new")"
    ;;
  esac
}

# Git may have let go of the text of an entry since the action took it out of the index.
stored() {
  case $1 in
  - | ita | '') return 0 ;;
  esac
  [ "$(git hash-object -w --stdin <"$dir/easl/$token/$2")" = "${1#* }" ]
}

point() {
  case $2 in
  -) n update-index --force-remove -- "$1" ;;
  ita)
    n update-index --force-remove -- "$1" &&
      n add -N -f -- "$1"
    ;;
  *) n update-index --add --cacheinfo "${2%% *},${2#* },$1" ;;
  esac
}

# Under Git's own lock, a copy of the index takes the place of the index. The copy keeps its time, by which
# Git knows the files that may have changed just after it was written.
publish_index() {
  if [ "$want" = "$at_index" ] && [ "$want_old" = "$old_index" ]; then quit same; fi
  case $at_index in - | ita) ;; *) git cat-file blob "${at_index#* }" >"$keep/index" || quit failed ;; esac
  case $old_index in - | '') ;; *) git cat-file blob "${old_index#* }" >"$keep/old" || quit failed ;; esac
  in_time
  [ ! -L "$dir/index" ] || quit failed
  # Even a `git diff`, such as the tile's own, holds the lock for a moment to note the times of files.
  tries=10
  until (set -C && : >"$dir/index.lock") 2>/dev/null; do
    tries=$((tries - 1))
    if [ $tries = 0 ]; then
      [ -e "$dir/index.lock" ] && quit locked
      quit failed
    fi
    sleep 0.1
  done
  lock=$dir/index.lock
  unmoved && { [ -n "$index_only" ] || [ "$(held "$path")" = "$was" ]; } || quit stale
  [ ! -e "$dir/index" ] || cp -p -- "$dir/index" "$keep/next" || quit failed
  # A name goes first: the other one may be a folder where it was a file.
  if [ -n "$old" ] && [ "$want_old" = - ]; then
    point "$old" - && point "$path" "$want"
  else
    point "$path" "$want" && { [ -z "$old" ] || point "$old" "$want_old"; }
  fi 2>/dev/null || quit failed
  (
    GIT_INDEX_FILE=$keep/next
    export GIT_INDEX_FILE
    [ "$(indexed "$path")" = "$want" ] && { [ -z "$old" ] || [ "$(indexed "$old")" = "$want_old" ]; }
  ) || quit failed
  kept=1
  if ! mv -f -- "$keep/next" "$lock" || ! mv -f -- "$lock" "$dir/index"; then
    kept=
    quit failed
  fi
  lock= now=$was
}

# What the file is to have, in $keep/new, and as what kind of file. Nothing of it is in the working tree yet.
prepare_file() {
  want=$at_head
  [ -z "$old" ] || want=$old_head
  case $op-$how in
  undo-*)
    want=$to_work
    case $want in
    -) ;;
    120000*) readlink -n -- "$dir/easl/$token/work" >"$keep/new" || quit stale ;;
    *) cat -- "$dir/easl/$token/work" >"$keep/new" || quit stale ;;
    esac
    ;;
  discard-hunk)
    want=$was
    cat -- "$path" >"$keep/from" && [ "$(git hash-object --stdin <"$keep/from")" = "${seen#* }" ] || quit stale
    splice
    ;;
  *)
    case $want in
    -) ;;
    120000*) git cat-file blob "${want#* }" >"$keep/new" || quit failed ;;
    *) g cat-file --filters "--path=$path" "${want#* }" >"$keep/new" 2>/dev/null || quit failed ;;
    esac
    ;;
  esac
}

# The new file, whole, beside the one it replaces, whose permissions it takes. Only a change of the
# executable bit that is part of the action changes them.
build() {
  case $want in
  -) return ;;
  120000*)
    x=$(cat -- "$keep/new" && echo .)
    ln -s -- "${x%.}" "$fresh"
    return
    ;;
  esac
  case $op-${was%% *} in
  undo-"${want%% *}" | discard-100*) cp -p -- "$name" "$fresh" ;;
  undo-*) cp -p -- "$dir/easl/$token/work" "$fresh" ;;
  *) true >"$fresh" ;;
  esac || return
  if [ -w "$fresh" ]; then
    cat -- "$keep/new" >"$fresh"
  else
    # On a Mac, `--` after the mode would be a file. $fresh starts with `./`.
    chmod u+w "$fresh" && cat -- "$keep/new" >"$fresh" && chmod u-w "$fresh"
  fi || return
  case $op$exec in
  discard+)
    # Those who may read it may run it, and nobody else.
    x=$(ls -ld -- "$fresh") who=u
    case $x in ????r*) who=${who}g ;; esac
    case $x in ???????r*) who=${who}o ;; esac
    chmod "$who+x" "$fresh"
    ;;
  discard-) chmod a-x "$fresh" ;;
  esac
}

# Moves the old file aside, looks at it there, and only then puts the new one in its place. So a save that
# came in between is either the file aside, which goes back, or a file that is in the new one's way. A copy
# is in $keep before the file moves, should all of this end halfway.
publish_file() {
  name=./${path##*/}
  case $path in
  */*)
    [ "$want" = - ] || mkdir -p -- "${path%/*}" || quit failed
    here=$(pwd -P)
    cd -P -- "./${path%/*}" 2>/dev/null && [ "$(pwd -P && echo .)" = "$here/${path%/*}$nl." ] || quit outside
    ;;
  esac
  [ "$(held "$name")" = "$was" ] || quit stale
  fresh=./.easl-$cut
  build || quit failed
  now=$(held "$fresh")
  # HEAD's text, as Git writes it out here, may be the text that it calls changed.
  [ "$op" = undo ] || [ "$now" != "$was" ] || quit unchanged
  in_time
  (cd -P -- "$top" && unmoved) && [ "$(held "$name")" = "$was" ] || quit stale
  if [ "$was" != - ]; then
    cp -pRP -- "$name" "$keep/work" || quit failed
    x=$(held "$keep/work")
    [ "${x% -*}" = "$seen" ] || quit stale
    aside=$fresh.was kept=1
    mv -f -- "$name" "$aside" || quit failed
    [ "$(held "$aside")" = "$was" ] || quit stale
  fi
  [ "$now" = - ] || settle "$fresh" || quit stale
  kept=1
  [ -z "$aside" ] || stow
  aside= fresh=
}

if [ "$op" = discard ] || { [ "$op" = undo ] && [ -z "$index_only" ]; }; then
  prepare_file
  publish_file
  want=$at_index want_old=$old_index
else
  prepare_index
  publish_index
fi
kept=1
rm -f -- "$keep/from" "$keep/new" "$keep/there" "$keep/edits"
say ok "$want$tab$want_old$tab$now" "$at_index$tab$old_index$tab$was" end
find "$dir/easl" -mindepth 1 -maxdepth 1 -mtime +30 -exec rm -rf -- {} + >/dev/null 2>&1
