# SPDX-License-Identifier: GPL-3.0-or-later
# The history of one project (see history.rs), one call an operation. Run by `sh -c` with:
#   OP    save | log | show | rewind | clear | pack
#   GIT   the git program
#   W     the project's folder (the work tree)
#   H     the project's history folder, out of the project's reach: git/ is the repository
#   KEEP  a file to touch, which keeps the history container alive (not without containers)
# and what each operation takes (below). It answers on its output with one line that starts
# with `llmbox:`, sometimes followed by bytes whose counts that line gives.
#
# Nothing in the project is trusted: Git is told the repository and the work tree by name, reads
# no configuration but the repository's own (which the project cannot write) and the options
# given here, runs no hook, no filter, no external diff and no pager, converts nothing, never
# asks, and never uses a `.git` it finds in the project.
set -u
[ -z "${KEEP:-}" ] || touch "$KEEP" 2>/dev/null
for v in $(env | sed -n 's/^\(GIT_[A-Za-z0-9_]*\)=.*/\1/p'); do unset "$v"; done
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null \
  GIT_ATTR_NOSYSTEM=1 GIT_TERMINAL_PROMPT=0 GIT_PAGER=cat PAGER=cat GIT_NO_REPLACE_OBJECTS=1 \
  GIT_NO_LAZY_FETCH=1 GIT_OPTIONAL_LOCKS=0 \
  GIT_AUTHOR_NAME=llm-box GIT_AUTHOR_EMAIL=llm-box@localhost \
  GIT_COMMITTER_NAME=llm-box GIT_COMMITTER_EMAIL=llm-box@localhost \
  HOME=/nonexistent XDG_CONFIG_HOME=/nonexistent LC_ALL=C TZ=UTC
unset EDITOR VISUAL SSH_ASKPASS LESS

G=$H/git
T=$H/tmp
X=/dev/null

say() { printf 'llmbox:%s\n' "$*"; }

command -v "$GIT" >/dev/null 2>&1 || { say nogit; exit 0; }

g() {
  "$GIT" --git-dir="$G" --work-tree="$W" --no-pager \
    -c core.hooksPath=/dev/null -c core.fsmonitor=false -c core.untrackedCache=false \
    -c core.attributesFile=/dev/null -c core.excludesFile="$X" \
    -c core.autocrlf=false -c core.safecrlf=false -c core.eol=lf \
    -c core.symlinks=true -c core.fileMode=true -c core.ignoreCase=false \
    -c core.quotePath=false -c core.sparseCheckout=false -c core.bigFileThreshold=5m \
    -c core.pager=cat -c core.editor=true -c core.sshCommand=false -c core.askPass=false \
    -c core.logAllRefUpdates=false -c gc.auto=0 -c maintenance.auto=false \
    -c commit.gpgSign=false -c submodule.recurse=false -c diff.ignoreSubmodules=all \
    -c protocol.allow=never -c credential.helper= -c safe.directory='*' \
    -c advice.addEmbeddedRepo=false -c pack.threads=2 -c pack.windowMemory=128m \
    "$@"
}

# What is left of a call that was cut short is in nobody's use: one call at a time.
unlock() {
  rm -f "$G/index.lock" "$G/HEAD.lock" "$G/config.lock" "$G/packed-refs.lock" \
    "$G/refs/heads/main.lock" "$G/gc.pid"
  rm -rf "$T"
  mkdir -p "$T"
}

# The repository, made when it is not there: one branch, `main`. Its attributes file comes
# before every `.gitattributes` of the project, and switches off what such a file can ask
# for: conversion of line ends and encodings, `$Id$`, filters, diff and merge drivers.
ensure() {
  if [ ! -f "$G/HEAD" ]; then
    mkdir -p "$G" || return 1
    "$GIT" --git-dir="$G" init -q --template= -b main >/dev/null 2>&1 || return 1
  fi
  mkdir -p "$G/info" || return 1
  printf '%s\n' '* !text !eol !crlf !ident !filter !diff !merge !working-tree-encoding !export-subst !export-ignore !delta !encoding !whitespace !conflict-marker-size' > "$G/info/attributes"
  : > "$G/info/exclude"
  unlock
}

has_history() { [ -f "$G/HEAD" ] && g rev-parse -q --verify 'refs/heads/main^{commit}' >/dev/null 2>&1; }

count() { tr -cd '\000' | wc -c | tr -d ' '; }

# Commits the tree in the index on `main`, with the message in $1. Sets COMMIT.
commit() {
  head=$(g rev-parse -q --verify 'refs/heads/main^{commit}' 2>/dev/null) || head=
  COMMIT=$(printf '%s\n' "$1" | g commit-tree "$TREE" ${head:+-p "$head"}) || return 1
  g update-ref refs/heads/main "$COMMIT" $head || return 1
}

# Saves the project's folder as it is now. $1: the message of the commit; $2: the message when
# this commit is the history's first. Sets SAVED to `saved COMMIT FILES`, `unchanged`, `empty`
# or `toomany FILES`. Fails when Git does.
#   MAXB  files larger than this many bytes are left out (their names in $H/skipped)
#   MAXN  with more files than this, nothing is saved
save() {
  cd "$W" || return 1
  ensure || return 1
  # A project without a `.gitignore` of its own gets the usual folders left out.
  if [ ! -e .gitignore ] && [ ! -L .gitignore ]; then
    X=$T/excludes
    printf '%s\n' 'node_modules/' '.venv/' 'venv/' '__pycache__/' '*.pyc' '.cache/' '.npm/' \
      '.gradle/' '.tox/' '.mypy_cache/' '.pytest_cache/' '.ruff_cache/' 'target/debug/' \
      'target/release/' '.DS_Store' > "$X"
  fi
  # A folder with a `.git` of its own (a clone, a `git init`) would be saved as a pointer to
  # a commit of that repository, or not at all. One entry in the index beneath it makes Git
  # walk it as a plain folder; the `.git` itself is never read or saved.
  empty=$(g hash-object -w --stdin </dev/null) || return 1
  i=0
  while :; do
    g ls-files -z -o --exclude-standard 2>/dev/null | grep -z '/$' > "$T/nested"
    [ -s "$T/nested" ] || break
    i=$((i + 1))
    [ "$i" -le 16 ] || break
    sed -z "s/^/100644 $empty\t/; s/\$/.llmbox-history-nested/" "$T/nested" \
      | g update-index -z --index-info || return 1
  done
  g ls-files -z -c -o --exclude-standard 2>/dev/null | grep -zv '/$' | sort -zu > "$T/all"
  n=$(count < "$T/all")
  if [ "$n" -gt "$MAXN" ]; then
    SAVED="toomany $n"
    return 0
  fi
  # Files too large for the history: out of the index, and not added.
  find -files0-from "$T/all" -maxdepth 0 -type f -size "+${MAXB}c" -printf '%s %p\0' \
    2>/dev/null > "$T/big"
  sed -z 's/^[0-9]* //' "$T/big" > "$T/bignames"
  if [ -s "$T/bignames" ]; then
    g update-index --force-remove -z --stdin < "$T/bignames" || return 1
  fi
  { printf '.\0'; sed -z 's/^/:(exclude,literal)/' "$T/bignames"; } \
    | g add -A --ignore-errors --pathspec-from-file=- --pathspec-file-nul >/dev/null 2> "$T/adderr"
  # Whatever still points into another repository goes.
  g ls-files -s -z | grep -z '^160000 ' | sed -z 's/^[^\t]*\t//' > "$T/links"
  if [ -s "$T/links" ]; then
    g update-index --force-remove -z --stdin < "$T/links" || return 1
  fi
  cp "$T/big" "$H/skipped.new" && mv "$H/skipped.new" "$H/skipped"
  TREE=$(g write-tree) || return 1
  if has_history; then
    if [ "$TREE" = "$(g rev-parse 'refs/heads/main^{tree}')" ]; then
      SAVED=unchanged
      return 0
    fi
    files=$(g diff-tree -r -z --name-only --no-renames 'refs/heads/main^{tree}' "$TREE" | count)
    commit "$1" || return 1
  else
    files=$(g ls-files -z | count)
    if [ "$files" -eq 0 ]; then
      SAVED=empty
      return 0
    fi
    commit "$2" || return 1
  fi
  SAVED="saved $COMMIT $files"
}

case "$OP" in
  # MSG, FIRST: the two messages of `save`.
  save)
    SAVED=
    if save "$MSG" "$FIRST"; then
      loose=$(g count-objects 2>/dev/null | sed 's/ .*//')
      say "$SAVED loose=${loose:-0}"
    else
      say "failed $(head -c 300 "$T/adderr" 2>/dev/null | tr '\n' ' ')"
    fi
    ;;

  # The commits, the newest first: LIMIT of them after the first SKIP. Answers
  # `log KILOBYTES HEAD COMMITS LOGBYTES SKIPPEDBYTES`, then the log (a commit: 0x1e, its id,
  # 0x1f, its time, 0x1f, its message, 0x1f, then Git's line of what it changed) and the
  # files left out of the last save (`SIZE NAME`, each ended by a zero byte).
  log)
    if ! has_history; then
      say none
      exit 0
    fi
    unlock
    g log -n "$LIMIT" --skip="$SKIP" --format='%x1e%H%x1f%ct%x1f%B%x1f' --shortstat \
      --no-renames --no-ext-diff --no-textconv refs/heads/main > "$T/log" 2>/dev/null
    [ -f "$H/skipped" ] || : > "$H/skipped"
    kb=$(du -sk "$G" 2>/dev/null | cut -f1)
    say "log ${kb:-0} $(g rev-parse refs/heads/main) $(g rev-list --count refs/heads/main)" \
      "$(wc -c < "$T/log" | tr -d ' ') $(wc -c < "$H/skipped" | tr -d ' ')"
    cat "$T/log" "$H/skipped"
    ;;

  # One commit, ID: what it changed. Answers `show HEADBYTES NUMBERBYTES NAMEBYTES PATCHBYTES`,
  # then its head (as in the log, with its parents after the id), the lines added and removed
  # in each file, the kind of change of each file, and the patch, cut at MAXDIFF bytes.
  show)
    if ! has_history || ! id=$(g rev-parse -q --verify "$ID^{commit}" 2>/dev/null) \
      || ! g merge-base --is-ancestor "$id" refs/heads/main 2>/dev/null; then
      say unknown
      exit 0
    fi
    unlock
    d="--root -r --no-commit-id --no-renames --no-ext-diff --no-textconv --no-color"
    g log -1 --format='%H%x1f%P%x1f%ct%x1f%B' "$id" > "$T/head"
    g diff-tree $d --numstat -z "$id" > "$T/numbers"
    g diff-tree $d --name-status -z "$id" > "$T/names"
    g diff-tree $d -p -U3 "$id" 2>/dev/null | head -c "$MAXDIFF" > "$T/patch"
    say "show $(wc -c < "$T/head" | tr -d ' ') $(wc -c < "$T/numbers" | tr -d ' ')" \
      "$(wc -c < "$T/names" | tr -d ' ') $(wc -c < "$T/patch" | tr -d ' ')"
    cat "$T/head" "$T/numbers" "$T/names" "$T/patch"
    ;;

  # Puts the folder back as it was at the commit TO, or just before the commit UNDO (then
  # only when UNDO is still the last one). What is in the folder now is saved first (MSG),
  # and the old state becomes a new commit: nothing of the history goes, and going forward
  # again is going back to the commit that was the last.
  rewind)
    if ! has_history; then
      say unknown
      exit 0
    fi
    expect=
    if [ -n "${UNDO:-}" ]; then
      expect=$(g rev-parse -q --verify "$UNDO^{commit}" 2>/dev/null) || { say unknown; exit 0; }
      to=$(g rev-parse -q --verify "$expect^1^{commit}" 2>/dev/null) || { say first; exit 0; }
      what='Undid the changes of'
      of=$expect
    else
      to=$(g rev-parse -q --verify "$TO^{commit}" 2>/dev/null) || { say unknown; exit 0; }
      what='Went back to'
      of=$to
    fi
    g merge-base --is-ancestor "$to" refs/heads/main 2>/dev/null || { say unknown; exit 0; }
    SAVED=
    if ! save "$MSG" "$MSG" || [ "${SAVED%% *}" = toomany ]; then
      say "failed $SAVED $(head -c 300 "$T/adderr" 2>/dev/null | tr '\n' ' ')"
      exit 0
    fi
    now=$(g rev-parse refs/heads/main)
    if [ -n "$expect" ] && [ "$expect" != "$now" ]; then
      say moved
      exit 0
    fi
    if [ "$(g rev-parse "$to^{tree}")" = "$(g rev-parse "$now^{tree}")" ]; then
      say same
      exit 0
    fi
    # As a checkout does it: a file that is not in the history and stands where an old one
    # would come back is not overwritten, the whole step is refused.
    if ! g read-tree -m -u "$now" "$to" > "$T/out" 2> "$T/err"; then
      say "blocked $(wc -c < "$T/err" | tr -d ' ')"
      cat "$T/err"
      exit 0
    fi
    TREE=$(g write-tree) || { say failed; exit 0; }
    title=$(g log -1 --format=%s "$of")
    title=${title#Went back to: }
    title=${title#Undid the changes of: }
    files=$(g diff-tree -r -z --name-only --no-renames "$now^{tree}" "$TREE" | count)
    commit "$what: $title

Llm-Box: rewind
To: $to" || { say failed; exit 0; }
    say "rewound $COMMIT $files"
    ;;

  # Packs the history: many small files become a few.
  pack)
    has_history && g gc --quiet --prune=now >/dev/null 2>&1
    say packed
    ;;

  clear)
    rm -rf "$G" "$T" "$H/skipped"
    say cleared
    ;;

  *) say "failed unknown operation" ;;
esac
exit 0
