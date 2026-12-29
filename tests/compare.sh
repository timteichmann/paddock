#!/usr/bin/env bash
# Copyright (C) 2026 Tim Teichmann
# SPDX-License-Identifier: GPL-2.0-or-later
# Scenarios are called by name (SC2317, SC2329), and one writes a script:
# shellcheck disable=SC2016,SC2317,SC2329
#
# Runs the same commands with the Bash version of paddock (tests/reference)
# and the Rust one, against a podman that only keeps state (podman-stub), and
# compares output, exit statuses, every podman command that changes
# something, and the files written. Needs no Podman and no network. Works in
# a temporary directory with its own $HOME.
#
# Differences that are meant, and not compared:
# - The tui command is new; its line in the help is left out.
# - doctor no longer checks for bash and flock.
# - protect_paths=* is an error; Bash expanded it in the current directory.
# - After some errors, Bash also printed errors of its own ("line 552: $1:
#   unbound variable") or "invalid tool name ''".
# - Rebase todos, commondirs etc. that are no regular files are warned about
#   (Bash hung on a FIFO), also in worktrees whose name starts with a dot.
#
#   tests/compare.sh [scenario...]
set -uo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
NEW=$(realpath "${PADDOCK:-$HERE/../target/release/paddock}")
OLD=$HERE/reference/paddock
PADDOCK_DATA_DIR=$(realpath "$HERE/../share")
export LC_ALL=C.UTF-8 PADDOCK_DATA_DIR
[[ -x $NEW ]] || { echo "$NEW not found; run cargo build --release" >&2; exit 2; }

# ---------------------------------------------------------------- scenarios --
# $R is the directory of the run, $C the config dir in it, $P the paddock.

# Runs paddock and shows what it does.
p() {
  printf '$ paddock'; (($# == 0)) || printf ' %q' "$@"; echo
  "$P" "$@" 2>&1 </dev/null
  echo "-> $?"
}
# Deletes files and directories below $R.
del() {
  local f
  for f; do
    [[ $f == "${R:?}"/?* && $f != *..* ]] || { echo "del: $f is not in $R" >&2; exit 99; }
    rm -r -- "$f"
  done
}
images() {
  local i; mkdir -p "$STUB/img"
  for i; do echo "built=$i" >"$STUB/img/localhost%paddock-$i"; done
}
ready() { mkdir -p "$C"; echo claude=2.0.0 >"$C/images"; images claude:2.0.0 proxy:latest base:latest; }
fail() { printf '%s' "$1" >"$STUB/fail"; } # podman commands that fail from now on
repo() {
  mkdir -p "$1"/.git/{hooks,info,objects/info,refs,worktrees}
  printf '[core]\n\tbare = false\n' >"$1/.git/config"
}

s_basic() {
  p; p help; p version; p nosuch; p tools; p list; p build; p create; p start; p rm nosuch --force
  p create claude a "$R/ws/a"
  ready
  p create claude a "$R/ws/a" --domains 'pypi.org, .Example.com,,pypi.org' --settings remote-control
  p create claude a "$R/ws/a"; p list; p tools
  p start a; p start a; p list; p logs a; p check a
  p stop a; p stop a; p list; p recreate a; p start a; p recreate --all; p start a; p stop --all
  p rm a; p rm a --force; p rm a --force; p list
}

s_names() {
  ready; p create claude a "$R/ws/a"
  p create claude; p create nosuch b "$R/b"; p create ../x b "$R/b"; p create base b "$R/b"
  local n
  for n in Bad_Name -x a/b .. "$(printf 'a%.0s' {1..32})"; do p create claude "$n" "$R/b"; p start "$n"; done
  for n in 1.2.3.4 https://x.y x.y:443 '*.x.y' com .com a..b -a.b "$(printf 'a%.0s' {1..64}).com"; do
    p create claude b "$R/b" --domains "$n"; p domains a add "$n"
  done
  for n in -rf .a 'a;b' a/b; do p create claude b "$R/b" --packages="$n"; p packages a add "$n"; done
  p create claude b "$R/b" --settings nosuch; p create claude b "$R/b" --settings Bad
}

s_arguments() {
  ready; p create claude a "$R/ws/a"
  p create claude b "$R/b" --bogus; p create claude b "$R/b" extra; p create claude b "$R/b" --domains
  p stop; p stop a --all; p stop --bogus; p recreate; p recreate a --all; p recreate a b; p check
  p list x; p tools x; p prune x; p purge x; p shell; p attach; p attach a --bogus; p attach a b
  p domains; p domains a; p domains a bogus; p domains a add; p domains a list x
  p packages a bogus; p packages a rm; p settings a bogus; p settings a on
  p settings a on nosuch; p settings a on Bad
  p logs; p logs a -n 0; p logs a -n x; p logs a -n; p logs a --x
  p build claude --version; p build claude --version latest; p build claude b
  p rm; p rm a b; p rm a --bogus
}

s_workspaces() {
  ready; p create claude a "$R/ws/a"
  local w
  for w in / "$HOME" "$R" "$HOME/.ssh/x" "$C/x" "$C" "$PADDOCK_DATA_DIR/x" "$STUB/store/x" \
    "$R/ws" "$R/ws/a/b"; do p create claude b "$w"; done
  ln -s "$R/ws/a/in" "$R/link"; p create claude b "$R/link/x"
  ln -s "$HOME/.config" "$R/link2"; p create claude b "$R/link2/x"
  echo >"$R/file"; p create claude b "$R/file"
  p create claude b "$R/ws/x/../b c"; p create claude c "$R/ws/a"
  mv "$R/ws/a" "$R/ws/a2"; p start a
  ln -s a2 "$R/ws/a"; p start a; p recreate a; p check a
  del "$C/instances/b/tool"; p start b
  echo '../x' >"$C/instances/b/tool"; p recreate b
  del "$R/ws/a"; mv "$R/ws/a2" "$R/ws/a"
  echo relabel=Z >"$C/config"; p recreate a; p recreate c
}

s_config() {
  ready; p create claude a "$R/ws/a"
  local l
  for l in x bogus=1 Bad=1 relabel=q stop_on_exit=maybe agent_pids_limit=x agents_md=no \
    $' relabel=z # c\nagent_memory=\nproxy_cpus=2'; do echo "$l" >"$C/config"; p recreate a; done
  echo 'include x' >"$C/squid-extra.conf"; p start a; p domains a add b.org
  cat "$C/instances/a/proxy/squid.conf"
  del "$C/squid-extra.conf"; p domains a add c.org
  printf 'a.com b.com # x\n\nbad_one.com\n' >"$C/instances/a/domains.txt"
  p list; p domains a add x.org; p recreate a
  printf 'a.com\x1b[2K\n' >"$C/instances/a/domains.txt"; p recreate a
}

s_tools() {
  ready
  local t=$C/tools/mine e
  mkdir -p "$t/settings"; p tools
  echo 'command=mine' >"$t/tool.conf"
  printf 'A=1\nB=x y\n#c\nA=2\n' >"$t/env"; printf '#  Sets B\nB=\nC=3\n' >"$t/settings/s-1.env"
  p tools; p build mine; echo mine=1.0.0 >>"$C/images"; images mine:1.0.0; p help
  p create mine m "$R/ws/m" --settings s-1; p settings m list
  p attach m --yolo; p attach m -- x
  for e in BAD 1A=x ' A=x'; do echo "$e" >"$t/env"; p recreate m; done
  : >"$t/env"
  for e in a/b .git ../x 'ok ok2/'; do
    printf 'command=mine\nprotect_paths=%s\n' "$e" >"$t/tool.conf"; p recreate m
  done
  echo x=1 >"$t/tool.conf"; p recreate m; echo yolo_args=1 >"$t/tool.conf"; p recreate m
}

s_domains() {
  ready; p create claude a "$R/ws/a"; p start a
  p domains a list; p domains a add B.org .b.org x.b.org .c.org c.org; p domains a list
  p domains a rm x.b.org b.org nosuch.org api.anthropic.com
  echo .anthropic.com >"$C/domains.txt"; p domains a rm api.anthropic.com; p domains a list
  fail 'squid -k parse'; p domains a add d.org
  fail 'squid -k reconfigure'; p domains a add e.org
  fail ''
  printf 'paddock-access 2026-01-01T00:00:0%d+0000 10.89.1.2 %s h%d.org 443 %s 200\n' \
    1 CONNECT 1 TCP_TUNNEL 2 GET 2 TCP_DENIED 3 PROPFIND 3 NONE >"$STUB/access"
  p logs a; p logs a -n 2; p logs a --tail=9; p logs a --raw; p logs a -f -n 1
}

s_packages() {
  ready; p create claude a "$R/ws/a" --packages 'jq,tree, jq'
  p start a; p packages a list; p packages a add jq; p packages a add gtk4; p start a
  p recreate a; p start a; p packages a add no-such-package; p packages a list
  p packages a rm tree nosuch
  echo claude=2.1.0 >"$C/images"; p recreate a; images claude:2.1.0; p recreate a; p recreate a
  p packages a rm jq gtk4; p recreate a; p list
  p create claude b "$R/ws/b" --packages no-such-package; p list
}

s_settings() {
  ready; p create claude a "$R/ws/a"; p start a
  p settings a list; p settings a on remote-control claude-ai-connectors
  p settings a on remote-control; p start a; p recreate a; p start a; p settings a list
  p settings a off remote-control nosuch; echo gone >>"$C/instances/a/settings.txt"
  p recreate a; p settings a list; p settings a off gone; p recreate a; p rm a --force
}

s_failures() {
  ready; p create claude a "$R/ws/a"; p create claude b "$R/ws/b"
  local f
  for f in 'create --name pd-c-proxy' 'create --name pd-c-agent' 'network create -o' 'volume create'; do
    fail "$f"; p create claude c "$R/ws/c"
  done
  fail 'start pd-a-proxy'; p start a
  fail 'stop -t 5 pd-a'; p start a; p start b; p stop --all; p stop a
  fail 'create --name pd-a-agent'; p recreate --all
  fail ''; p start a; p recreate a
  del "$STUB/net/pd-a-ext"; p recreate a
  del "$STUB/vol/pd-a-home" "$STUB/net/pd-a-int"; p start a; p recreate a
  del "$STUB/img/localhost%paddock-proxy:latest"; p recreate a
}

s_cleanup() {
  ready; p create claude a "$R/ws/a"; p create claude b "$R/ws/b"; p start b
  del "$C/instances/b"; p create claude b "$R/ws/b"; p stop --all
  images other:1.0.0 claude:1.0.0 claude:1.1.0
  echo localhost/paddock-claude:1.1.0 >"$STUB/in-use"; echo x1 >"$STUB/dangling"
  p prune; p purge --force --keep-images; ls -A "$HOME/.config"; ls -A "$R/ws"
  p purge --force; p purge --force
}

s_build() {
  mkdir -p "$C/build"; echo ca >"$C/build/ca.crt"
  p build claude --version 2.0.0; p tools; p create claude a "$R/ws/a"
  p build claude --version=2.1.0 --refresh; p build claude --version 2.1.0 --refresh
  fail claude:2.2.0; p build claude --version 2.2.0; p tools
  fail ''; del "$C/build"; echo '# mine' >"$C/Containerfile.proxy"; p build claude --version 2.1.0
}

s_protect() {
  ready; local w=$R/ws/a; p create claude a "$w"; p start a
  echo '{}' >"$w/.mcp.json"; p check a; p stop a; p recreate a; p start a
  del "$w/.mcp.json"; p check a; p start a; p recreate a
  del "$w/.claude"; p check a; p start a; ls -A "$w"
  del "$w/.claude"; ln -s /x "$w/.claude"; p recreate a; p check a
}

s_git() {
  ready; local w=$R/ws/a g=$R/ws/a/.git; repo "$w"
  p create claude a "$w"; p start a; p check a
  mkdir -p "$w"/{1/.git,2/3/.git,"n m/x"/{objects,refs}}; echo x >"$w/n m/x/HEAD"; p check a
  del "$w"/{1,2,"n m"}
  mkdir -p "$g/rebase-merge"; printf 'pick 1\n x rm\n' >"$g/rebase-merge/git-rebase-todo"; p check a
  del "$g/rebase-merge"
  echo 'abc refs/replace/def' >"$g/packed-refs"; p check a; del "$g/packed-refs"
  mkdir -p "$g/refs/replace"; p check a; echo >"$g/refs/replace/x"; p check a; del "$g/refs/replace"
  echo >"$g/info/grafts"; echo /y >"$g/objects/info/alternates"; echo /z >"$g/commondir"
  mkdir -p "$g/modules/m"; echo >"$g/modules/m/config"; p check a; p stop a; p recreate a; p check a
  del "$g"/{info/grafts,commondir,modules,objects/info,refs}
  ln -s /x "$g/refs"; ln -s /y "$g/objects/info"; p check a
}

s_git_worktrees() {
  ready; local w=$R/ws/a g=$R/ws/a/.git; repo "$w"; p create claude a "$w"
  local t="$g/worktrees/w 1"
  mkdir -p "$t/rebase-merge"; echo 'exec a' >"$t/rebase-merge/git-rebase-todo"; echo /x >"$t/commondir"
  p check a
  echo ../.. >"$t/commondir"; echo pick >"$t/rebase-merge/git-rebase-todo"; p check a
  printf '%s\n' '[core]' ' hooksPath = .husky/_' '[include]' ' path = "../a b" ; c' \
    '[includeIf "x]"]' "path=$w/z" '[extensions]' ' worktreeConfig = On' >"$g/config"
  p check a; : >"$t/config.worktree"; p recreate a; p check a
}

s_git_layouts() {
  ready; local w=$R/ws/a; p create claude a "$w"
  repo "$w"; p check a; p recreate a; p check a; del "$w/.git"
  p check a; echo 'gitdir: /x' >"$w/.git"; p recreate a; p check a; del "$w/.git"
  ln -s /x "$w/.git"; p check a; p recreate a; p check a; del "$w/.git"
  repo "$w"; del "$w/.git/info"; ln -s /x "$w/.git/info"; p recreate a; p check a
  del "$w/.git/config"; p recreate a; p check a
}

s_sessions() {
  ready; p create claude a "$R/ws/a"
  p attach a -- --a 'b c' -d; p attach a --yolo -- x; p list
  echo '$ shell'; "$P" shell a 2>&1 <<<'echo hi; exit 7'; echo "-> $?"
  p start a; p shell a; p list; p stop a
  echo stop_on_exit=no >"$C/config"; p shell a; p list; p stop a; del "$C/config"
}

# Two sessions: only the last one stops the instance.
s_two_sessions() {
  ready; p create claude a "$R/ws/a"
  mkfifo "$R/in"; "$P" shell a <"$R/in" >/dev/null 2>&1 &
  local first=$! i
  exec 5>"$R/in"
  for ((i = 0; i < 200; i++)); do
    [[ $(tail -n1 "$STUB/calls") != *"pd-a-agent bash " ]] || break
    sleep 0.05
  done
  p shell a 5>&-; p list; exec 5>&-; wait "$first"; echo "-> $?"; p list
}

# A signal ends the session and stops the instance.
s_signals() {
  ready; p create claude a "$R/ws/a"
  mkfifo "$R/in"
  local sig pid i
  for sig in HUP TERM; do
    echo "== $sig"
    "$P" shell a <"$R/in" >/dev/null 2>&1 & pid=$!
    exec 5>"$R/in"
    for ((i = 0; i < 200; i++)); do
      [[ $(tail -n1 "$STUB/calls") != *"pd-a-agent bash " ]] || break
      sleep 0.05
    done
    # The stub's hangup does nothing in the "container": end its shell.
    kill "-$sig" "$pid"; sleep 0.3; exec 5>&-; wait "$pid"; echo "-> $?"; p list
  done
}

# On a terminal: questions, the editor and podman exec -it.
s_terminal() {
  ready; p create claude a "$R/ws/a"
  # t ANSWERS ARGS...: runs paddock on a terminal of its own
  t() {
    local in=$1; shift
    printf '$ paddock'; printf ' %q' "$@"; echo " <<<${in@Q}"
    printf '%s' "$in" | script -qec "$(printf '%q ' "$P" "$@")" /dev/null 2>&1 | tr -d '\r'
    echo "-> ${PIPESTATUS[1]}"
  }
  printf '#!/bin/sh\ncat "$R/new" >"$2"\n' >"$R/bin/ed1"; chmod +x "$R/bin/ed1"
  export R EDITOR="ed1 -x" TERM=xterm-kitty COLORTERM=truecolor
  echo 'b.org .c.org # x' >"$R/new"; t '' domains a edit; p domains a list
  echo '1.2.3.4' >"$R/new"; t $'n\n' domains a edit; p domains a list
  echo 'jq tree' >"$R/new"; t '' packages a edit; t '' packages a edit; p packages a list
  EDITOR=false t '' packages a edit
  t $'exit 4\n' shell a
  t $'n\n' rm a; t $'\n' purge; t $'yes\n' rm a; t $'Y\n' purge
}

# ------------------------------------------------------------------- driver --
run_one() { # scenario, "old" or "new", paddock
  local R=${T:?}/$2/$1 P=$3
  local C=$R/home/.config/paddock
  mkdir -p "$R"/{home,tmp,stub,bin}
  ln -s "$HERE/podman-stub" "$R/bin/podman"
  export HOME=$R/home TMPDIR=$R/tmp STUB=$R/stub PATH=$R/bin:$PATH
  unset XDG_CONFIG_HOME XDG_DATA_HOME XDG_RUNTIME_DIR EDITOR VISUAL
  : >"$STUB/.paddock-stub"
  hash -r
  # Never run the scenarios with a real podman.
  [[ $(command -v podman) == "$R/bin/podman" ]] || { echo "podman is not the stub" >&2; exit 99; }
  cd "$R" || exit 99
  {
    "s_$1"
    echo "=== podman"; cat "$STUB/calls"
    echo "=== files"
    find "$TMPDIR" "$C" "$R/ws" -mindepth 1 -printf '%M %p -> %l\n' 2>/dev/null | sort
    find "$C" -type f -size +0 2>/dev/null | sort | while read -r f; do echo "--- $f"; cat "$f"; done
  } 2>&1 | sed -E "/^  tui  /d; \#^$OLD: line #d; /^paddock: error: invalid tool name ''\$/d; s#$R/tmp/(paddock|tmp)\.[A-Za-z0-9]+(/list)?#TMP#g; s#$R#ROOT#g; s/(PADDOCK_SESSION=|_ )[0-9a-f]{16}/\1ID/g" >"$T/$1.$2.out"
}

T=$(mktemp -d) || exit 2
trap 'rm -rf -- "${T:?}"' EXIT
(($#)) || mapfile -t all < <(declare -F | sed -n 's/^declare -f s_//p')
(($#)) || set -- "${all[@]}"
# Every run has its own directory, so they go side by side, one per CPU.
cpus=$(nproc)
for s; do
  declare -F "s_$s" >/dev/null || { echo "unknown scenario '$s'" >&2; exit 2; }
  for v in old new; do
    while (($(jobs -rp | wc -l) >= cpus)); do wait -n; done
    if [[ $v == old ]]; then run_one "$s" old "$OLD" & else run_one "$s" new "$NEW" & fi
  done
done
wait
failed=0
for s; do
  n=$(grep -c '^-> ' "$T/$s.old.out")
  if ((n > 0)) && git diff --no-index --no-color --no-ext-diff "$T/$s.old.out" "$T/$s.new.out" >"$T/diff"; then
    printf '  same    %-14s %d commands\n' "$s" "$n"
  else
    printf '  DIFFERS %-14s %d commands\n' "$s" "$n"; sed 's/^/    /' "$T/diff"; failed=1
  fi
done
exit "$failed"
