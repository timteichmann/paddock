#!/usr/bin/env bash
# Copyright (C) 2026 Tim Teichmann
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Tests of paddock's own logic against a stub podman: no Podman, network or
# images needed. tests/acceptance.sh covers the real containers.
#
#   tests/unit.sh

set -uo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
PADDOCK=${PADDOCK:-$HERE/../target/release/paddock}
PASS=0 FAIL=0

T=$(mktemp -d)
trap 'rm -rf -- "$T"' EXIT
mkdir -p "$T/bin" "$T/home"
export HOME=$T/home XDG_CONFIG_HOME=$T/cfg PATH=$T/bin:$PATH STUB=$T
unset XDG_DATA_HOME XDG_RUNTIME_DIR PADDOCK_DATA_DIR
CFG=$XDG_CONFIG_HOME/paddock

# Logs its calls to $STUB/calls. Containers exist and run, their labels say
# that everything is protected. "podman create" fails if $STUB/fail-create exists.
cat >"$T/bin/podman" <<'STUB_EOF'
#!/usr/bin/env bash
echo "$*" >>"$STUB/calls"
case "$1 ${2-}" in
  "create "*) [[ ! -e $STUB/fail-create ]] || { echo "stub: create failed" >&2; exit 125; } ;;
  "images --format") cat "$STUB/images" 2>/dev/null ;;
  "images -q") cat "$STUB/dangling" 2>/dev/null ;;
  "rmi "*)
    if grep -qxF -- "$2" "$STUB/in-use" 2>/dev/null; then exit 2; fi
    sed -i "/^$2\$/d" "$STUB/dangling" 2>/dev/null ;;
  "network inspect") echo "10.89.1.0/24 " ;;
  "container inspect")
    case $* in
      *State.Status*) echo running ;;
      *'"paddock.protected"'*) echo .claude ;;
      *'"paddock.git-alternates"'*) echo none ;;
      *'"paddock.git'*) echo protected ;;
    esac ;;
esac
exit 0
STUB_EOF
chmod +x "$T/bin/podman"

pass() { PASS=$((PASS + 1)); printf '  PASS %s\n' "$1"; }
fail() { FAIL=$((FAIL + 1)); printf '  FAIL %s\n' "$1"; printf '%s\n' "${OUT-}" | sed 's/^/       | /'; }
section() { printf '\n== %s\n' "$1"; }
# Runs paddock; sets OUT (stdout and stderr) and RC.
run() { : >"$T/calls"; OUT=$("$PADDOCK" "$@" 2>&1 </dev/null); RC=$?; }
rc_is() { if [[ $RC == "$2" ]]; then pass "$1"; else fail "$1 (exit $RC, not $2)"; fi; }
has() { if [[ $OUT == *"$2"* ]]; then pass "$1"; else fail "$1"; fi; }
has_not() { if [[ $OUT != *"$2"* ]]; then pass "$1"; else fail "$1"; fi; }
called() { if grep -qxF -- "$2" "$T/calls"; then pass "$1"; else fail "$1"; fi; }
not_called() { if grep -qxF -- "$2" "$T/calls"; then fail "$1"; else pass "$1"; fi; }

# Fresh config with claude instances $@, workspaces $T/ws/<name>.
setup() {
  local n
  rm -rf -- "$CFG" "$T/ws" "$T/fail-create"
  mkdir -p "$CFG/instances"
  echo claude=2.0.0 >"$CFG/images"
  for n; do
    mkdir -p "$CFG/instances/$n" "$T/ws/$n/.claude"
    echo claude >"$CFG/instances/$n/tool"
    (cd "$T/ws/$n" && pwd -P) >"$CFG/instances/$n/workspace"
  done
}

section "recreate --all"
setup a b
run recreate --all
rc_is "succeeds" 0
has "recreates a" "recreated containers for 'a'"
has "recreates b" "recreated containers for 'b'"
touch "$T/fail-create"
run recreate --all
rc_is "fails when podman create fails" 1
has_not "does not claim success" "recreated containers"
has "continues with b" "could not recreate 'b'"
has "counts the failures" "2 instance(s) not recreated"

section "stop --all"
setup a b
echo gone >"$CFG/instances/a/tool"
run stop --all
rc_is "fails when an instance has an unknown tool" 1
called "stops a" "stop -t 5 pd-a-agent"
called "still stops b" "stop -t 5 pd-b-agent"
has "reports b as stopped" "instance 'b' stopped"

section "check: git state"
setup a
W=$T/ws/a
mkdir -p "$W/.git/hooks" "$W/.git/info" "$W/.git/objects/info" "$W/.git/refs"
printf '[core]\n\tbare = false\n' >"$W/.git/config"
run check a
rc_is "clean repository passes" 0
mkdir -p "$W/sub/.git"
run check a
rc_is "nested repository fails" 1
has "names it" "(sub/.git)"
rm -r "$W/sub"
mkdir -p "$W/"$'x\r\e[2Ky/.git' "$W/.git/worktrees/"$'w\e[2K'
echo /elsewhere >"$W/.git/worktrees/"$'w\e[2K/commondir'
run check a
has "still warns about a name with control characters" "nested git repositories"
has "warns about the worktree" "commondir names another directory"
has_not "prints no escape character" $'\e'
has_not "prints no carriage return" $'\r'
rm -r "$W/"$'x\r\e[2Ky' "$W/.git/worktrees"
mkdir -p "$W"/{1,2,3,4,5,6,7}/.git
run check a
has "shortens a long list" "...)"
rm -r "$W"/[1-7]

mkdir -p "$W/docs/objects" "$W/docs/refs"
run check a
rc_is "directory without HEAD is no repository" 0
echo 'ref: refs/heads/main' >"$W/docs/HEAD"
run check a
has "warns about a repository without .git" "(docs)"
rm -r "$W/docs/objects" "$W/docs/refs"
run check a
rc_is "a lone HEAD file is no repository" 0
echo ../x >"$W/docs/commondir"
run check a
has "warns about HEAD with commondir" "(docs)"
rm -r "$W/docs"

section "check: paths in .git/config"
# config LINE...: a .git/config with these lines
config() { printf '%s\n' "$@" >"$W/.git/config"; }
warns() { local d=$1; shift; config "$@"; run check a; has "$d" "which the agent can write"; }
quiet() { local d=$1; shift; config "$@"; run check a; rc_is "$d" 0; }
warns "relative hooksPath" '[core]' '	hooksPath = .husky/_'
has "resolves it from the worktree" "$(cat "$CFG/instances/a/workspace")/.husky/_"
warns "absolute hooksPath" '[core]' "hookspath=$(cat "$CFG/instances/a/workspace")/h"
warns "quoted value, comment, same line as the section" '[CORE] HooksPath = "my hooks" ; x'
has "unquotes it" 'my\ hooks,'
warns "include.path" '[include]' '	path = ../.gitconfig'
warns "includeIf" '[includeIf "gitdir:~/a]b/"]' '	path = ../.gitconfig'
warns "hooksPath .git/hooks/../x" '[core]' '	hooksPath = .git/hooks/../x'
ln -s "$W/real" "$HOME/link"
warns "symlink outside that leads into the workspace" '[core]' '	hooksPath = ~/link'
quiet "hooksPath outside" '[core]' '	hooksPath = ~/hooks'
quiet "hooksPath .git/hooks" '[core]' '	hooksPath = .git/hooks'
quiet "hooksPath /dev/null" '[core]' '	hooksPath = /dev/null'
quiet "commented out" '[core]' '#	hooksPath = .husky'
quiet "path in another section" '[submodule "x"]' '	path = lib/x'

section "domains rm"
setup a
printf '%s\n' .example.com api.example.com notexample.com >"$CFG/instances/a/domains.txt"
run domains a rm api.example.com
rc_is "succeeds" 0
has "warns that a wildcard still allows it" "api.example.com is still allowed by .example.com in the instance"
run domains a rm notexample.com
has_not "a different domain with the same ending is not covered" "still allowed"
run domains a rm .example.com
has_not "no warning once it is gone" "still allowed"
run domains a rm api.anthropic.com
has "warns about a domain of the tool" "still allowed by api.anthropic.com, for all claude instances"

section "relabel with a shared workspace"
setup a b
cp "$CFG/instances/a/workspace" "$CFG/instances/b/workspace"
echo relabel=Z >"$CFG/config"
run recreate a
has "Z warns" "instance 'b' uses the same workspace"
echo relabel=z >"$CFG/config"
run recreate a
has_not "z does not" "uses the same workspace"
setup a b
echo relabel=Z >"$CFG/config"
run recreate a
has_not "Z with separate workspaces does not" "uses the same workspace"

section "prune"
setup a
L=localhost/paddock
printf '%s\n' $L-claude:1.0.0 $L-claude:1.1.0 $L-claude:2.0.0 $L-other:1.0.0 $L-inst:a \
  $L-base:latest $L-proxy:latest localhost/my-paddock-x:1 >"$T/images"
printf '%s\n' aaa bbb >"$T/dangling"
printf '%s\n' $L-claude:1.1.0 bbb >"$T/in-use"
run prune
rc_is "succeeds" 0
called "removes an old version" "rmi $L-claude:1.0.0"
has "keeps an old version in use" "kept $L-claude:1.1.0"
called "removes an untagged image" "rmi aaa"
for i in claude:2.0.0 other:1.0.0 inst:a base:latest proxy:latest; do
  not_called "does not touch $i" "rmi $L-$i"
done
not_called "does not touch other images" "rmi localhost/my-paddock-x:1"
has "counts them" "2 image(s) removed"
rm -f "$T/images" "$T/dangling" "$T/in-use"

# --------------------------------------------------------------- summary --
printf '\n%d passed, %d failed\n' "$PASS" "$FAIL"
((FAIL == 0))
