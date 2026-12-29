#!/usr/bin/env bash
# Copyright (C) 2026 Tim Teichmann
# SPDX-License-Identifier: GPL-2.0-or-later
# Scenarios are called by name (SC2317, SC2329), and one writes a script:
# shellcheck disable=SC2016,SC2317,SC2329
#
# Runs paddock commands against a podman that only keeps state (podman-stub)
# and compares what happens with tests/expected: output, exit statuses, every
# podman command that changes something, and the files written. Needs no Podman
# and no network. Works in a temporary directory with its own $HOME.
#
#   tests/scenarios.sh [scenario...]            compare
#   tests/scenarios.sh --update [scenario...]   save what happens as expected
#
# After a change that is meant, run it with --update and review the diff of
# tests/expected: a flag missing from a "podman create" there is a hole in the
# sandbox.
set -uo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
PADDOCK=$(realpath "${PADDOCK:-$HERE/../target/release/paddock}")
PADDOCK_DATA_DIR=$(realpath "$HERE/../share")
EXPECTED=$HERE/expected
export LC_ALL=C.UTF-8 PADDOCK_DATA_DIR
umask 022
[[ -x $PADDOCK ]] || { echo "$PADDOCK not found; run cargo build --release" >&2; exit 2; }
update=0
[[ ${1-} != --update ]] || { update=1; shift; }

# ---------------------------------------------------------------- scenarios --
# $R is the directory of the run, $C the config dir in it.

# Runs paddock and shows what it does.
p() {
  printf '$ paddock'; (($# == 0)) || printf ' %q' "$@"; echo
  "$PADDOCK" "$@" 2>&1 </dev/null
  echo "-> $?"
}
# Waits until podman was called for the $2nd time with a command like pattern $1.
# Not for some time: tail tells when there is a new line. The limit is only for a
# test that would hang.
called() {
  local calls tail line left=${2:-1}
  exec {calls}< <(exec timeout 60 tail -n +1 -f "$STUB/calls")
  tail=$!
  while ((left > 0)) && IFS= read -r line <&"$calls"; do
    # shellcheck disable=SC2053
    [[ $line != $1 ]] || left=$((left - 1))
  done
  ((left == 0)) || echo "not called: $1"
  kill "$tail" 2>/dev/null; exec {calls}<&-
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
  p create claude b "$R/ws/b" --no-agents-md
}

s_workspaces() {
  ready; p create claude a "$R/ws/a"
  local w
  for w in / "$HOME" "$R" "$HOME/.ssh/x" "$C/x" "$C" "$PADDOCK_DATA_DIR/x" "$STUB/store/x" \
    "$R/ws" "$R/ws/a/b"; do p create claude b "$w"; done
  ln -s "$R/ws/a/in" "$R/link"; p create claude b "$R/link/x"
  ln -s "$HOME/.config" "$R/link2"; p create claude b "$R/link2/x"
  TMUX_TMPDIR=$R/ws/t p create claude b "$R/ws/t"
  echo >"$R/file"; p create claude b "$R/file"
  p create claude b "$R/ws/x/../b c"; p create claude c "$R/ws/a"
  TMUX_TMPDIR=$R/ws/a p start a; mv "$R/ws/a" "$R/ws/a2"; p start a
  ln -s a2 "$R/ws/a"; p start a; p recreate a; p check a
  echo "$HOME/.ssh" >"$C/instances/a/workspace"; mkdir "$HOME/.ssh"
  p start a; p recreate a; p check a; p stop a; echo "$R/ws/a" >"$C/instances/a/workspace"
  del "$C/instances/b/tool"; p start b
  echo '../x' >"$C/instances/b/tool"; p recreate b
  del "$R/ws/a"; mv "$R/ws/a2" "$R/ws/a"
  echo relabel=Z >"$C/config"; p recreate a; p recreate c
  echo relabel=z >"$C/config"; p recreate a
}

s_config() {
  ready; p create claude a "$R/ws/a"
  local l
  for l in x bogus=1 Bad=1 relabel=q stop_on_exit=maybe mascot=maybe mouse=maybe bell=maybe agent_pids_limit=x split_width=x agents_md=no \
    $' relabel=z # c\nagent_memory=\nproxy_cpus=2'; do echo "$l" >"$C/config"; p recreate a; done
  echo 'include x' >"$C/squid-extra.conf"; p start a; p domains a add b.org
  cat "$C/instances/a/proxy/squid.conf"
  del "$C/squid-extra.conf"; p domains a add c.org
  # Relative paths could lead into a workspace.
  PADDOCK_DATA_DIR=share p list; XDG_CONFIG_HOME=x p list; HOME=x p list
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
  fail ''; p domains a add .f.org xf.org x.f.org; p domains a rm xf.org; p domains a rm x.f.org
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
  fail 'create --name pd-a-agent'; p recreate --all; p recreate b a b; p recreate b gone
  fail ''; p start a; p recreate a; p recreate a b
  del "$STUB/net/pd-a-ext"; p recreate a
  del "$STUB/vol/pd-a-home" "$STUB/net/pd-a-int"; p start a; p recreate a
  del "$STUB/img/localhost%paddock-proxy:latest"; p recreate a
}

# An instance whose tool file names no tool: it can still be stopped and removed.
s_gone_tool() {
  ready; p create claude a "$R/ws/a"; p create claude b "$R/ws/b"; p start a; p start b
  echo gone >"$C/instances/a/tool"; p stop --all; p list; p start a; p recreate --all; p rm a --force
}

s_cleanup() {
  ready; p create claude a "$R/ws/a"; p create claude b "$R/ws/b"; p start b
  del "$C/instances/b"; p create claude b "$R/ws/b"; p stop --all
  images other:1.0.0 claude:1.0.0 claude:1.1.0
  echo built=x >"$STUB/img/localhost%my-paddock-x:1" # not paddock's
  echo localhost/paddock-claude:1.1.0 >"$STUB/in-use"; echo x1 >"$STUB/dangling"
  p prune; p purge --force --keep-images; ls -A "$HOME/.config"; ls -A "$R/ws"
  p purge --force; p purge --force; ls "$STUB/img"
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
  del "$w/.claude"; ln -s /x "$w/.claude"; p start a; p recreate a; p check a; p start a
}

s_git() {
  ready; local w=$R/ws/a g=$R/ws/a/.git; repo "$w"
  p create claude a "$w"; p start a; p check a
  mkdir -p "$w/2/3/.git"; p check a; del "$w/2"
  mkdir -p "$w/n m/x"/{objects,refs}; echo x >"$w/n m/x/HEAD"; p check a; del "$w/n m"
  mkdir -p "$g/rebase-merge"; printf 'pick 1\n x rm\n' >"$g/rebase-merge/git-rebase-todo"; p check a
  del "$g/rebase-merge"
  echo 'abc refs/replace/def' >"$g/packed-refs"; p check a; del "$g/packed-refs"
  mkdir -p "$g/refs/replace"; p check a; echo >"$g/refs/replace/x"; p check a; del "$g/refs/replace"
  echo >"$g/info/grafts"; echo /y >"$g/objects/info/alternates"; echo /z >"$g/commondir"
  mkdir -p "$g/modules/m"; echo >"$g/modules/m/config"; p check a; p stop a; p recreate a; p check a
  # Its own directory is what paddock writes; start does so again if it is gone.
  del "$g/commondir"; p recreate a; cat "$g/commondir"; del "$g/commondir"; p start a; cat "$g/commondir"; p stop a
  del "$g/commondir"; ln -s config "$g/commondir"; p check a
  del "$g"/{info/grafts,commondir,modules,objects/info,refs}
  ln -s /x "$g/refs"; ln -s /y "$g/objects/info"; p check a
}

# What counts as a repository, and names that would mess up the terminal.
s_git_names() {
  ready; local w=$R/ws/a g=$R/ws/a/.git; repo "$w"; p create claude a "$w"
  local n
  mkdir -p "$w/"$'x\r\e[2Ky/.git'
  for n in $'w\e[2K' .hidden; do mkdir -p "$g/worktrees/$n"; echo /x >"$g/worktrees/$n/commondir"; done
  p check a
  del "$w/"$'x\r\e[2Ky' "$g/worktrees"
  mkdir -p "$w"/{1,2,3,4,5,6,7}/.git
  p check a | sed 's#[1-7]/\.git#N/.git#g'; del "$w"/[1-7] # which five depends on the file system
  mkdir -p "$w"/d/{objects,refs}; p check a; echo x >"$w/d/HEAD"; p check a
  del "$w"/d/{objects,refs}; p check a; echo ../x >"$w/d/commondir"; p check a; del "$w/d"
  mkdir "$g/rebase-merge"; mkfifo "$g/rebase-merge/git-rebase-todo"; p check a
}

# What the agent could do so that a repository is not found.
s_git_hidden() {
  ready; local w=$R/ws/a g=$R/ws/a/.git; repo "$w"; p create claude a "$w"
  # Only what can be entered: git cannot use the others either.
  mkdir -p "$w/no/sub/.git" "$w/x y/sub/.git"; chmod 0 "$w/no"; chmod 0311 "$w/x y"; p check a
  chmod 0755 "$w/no" "$w/x y"; del "$w/no" "$w/x y"; chmod 0311 "$w"; p check a; chmod 0755 "$w"
  # objects and refs can be files for git. Without a .git also in the workspace itself.
  mkdir "$w/d"; echo x | tee "$w/d/HEAD" "$w/d/objects" >"$w/d/refs"; p check a
  p create claude b "$R/ws/b"; mv "$w/d"/* "$R/ws/b"; p check b
  # Linked worktrees, which can be outside of the workspace.
  mkdir "$g/worktrees/w"; p check a; echo ../.. >"$g/worktrees/w/commondir"; p check a
  mkdir "$w/1"; mv "$g/worktrees/w" "$w/1/w"; ln -s ../../1/w "$g/worktrees/w"; p check a
  del "$g/worktrees/w" "$w/1"
  # Symlinks, which git follows.
  mkdir "$w/2"; echo >"$w/2/x"
  ln -s ../../2 "$g/refs/replace"; p check a; del "$g/refs/replace"
  mkdir "$g/refs/replace"; ln -s ../../../2/x "$g/refs/replace/x"; p check a; del "$g/refs/replace"
  mkdir -p "$g/modules/m"; ln -s x "$g/modules/m/config"; p check a; del "$g/modules/m"/config
  ln -s ../../2 "$g/modules/n"; p check a; del "$g/modules"; ln -s ../2 "$g/modules"; p check a
  del "$g/modules" "$w/2"
  # Older versions of git create an empty .git/branches.
  mkdir "$g/branches" "$g/remotes"; p check a; echo /x >"$g/branches/origin"; p check a
  del "$g/branches/origin"; echo 'URL: /x' >"$g/remotes/origin"; p check a; del "$g/remotes"
  mkdir -p "$g/modules/m"; echo x >"$g/modules/m/HEAD"; p check a; del "$g/modules"
  # In .git, but not where git has repositories itself.
  mkdir -p "$g"/{x,modules/m,worktrees/w}/{objects,refs}
  echo x | tee "$g/HEAD" "$g/modules/m/HEAD" "$g/worktrees/w/HEAD" >"$g/x/HEAD"
  echo ../.. >"$g/worktrees/w/commondir"; p check a; del "$g/x"
  chmod 0311 "$g/modules" "$g/worktrees"; p check a; chmod 0755 "$g/modules" "$g/worktrees"
}

# What was accepted in the TUI is asked again when it is about something else now.
s_git_state() {
  ready; local w=$R/ws/a g=$R/ws/a/.git old=""; repo "$w"; p create claude a "$w"
  state() { # what was done before
    local new; new=$("$PADDOCK" check a --state 2>&1 | sed -n '$s/^paddock: state //p')
    [[ $new == "$old" ]] && echo "$1: same" || echo "$1: ${new:+another }${new:-none}" | sed -E 's/[0-9a-f]{64}/state/'
    old=$new
  }
  state clean; p check a --state
  mkdir -p "$w/s/.git/hooks" "$w/t"; state nested; state nothing; echo x >"$w/file"; state file
  echo '[core]' >"$w/s/.git/config"; state config; echo x >"$w/s/.git/hooks/h"; state hook
  echo y >"$w/s/.git/hooks/h"; state 'hook changed'; echo /x >"$w/s/.git/commondir"; state commondir
  printf '[core]\nhooksPath=h\n[include]\npath=../i\n' >"$w/s/.git/config"; state 'config with paths'
  mkdir "$w/s/h"; echo >"$w/s/h/x"; state 'its hook'; echo x >"$w/s/i"; state 'its include'
  # A submodule, whose .git is a file.
  mkdir -p "$g/modules/t"/{objects,refs}; echo x >"$g/modules/t/HEAD"; state module
  echo 'gitdir: ../.git/modules/t' >"$w/t/.git"; state checkout; echo x >"$g/modules/t/config"; state 'its config'
  mkdir "$w"/{1,2,3,4,5}; mkdir "$w"/{1,2,3,4,5}/.git; state more; mkdir -p "$w/6/.git"; state 'one not shown'
  mkdir "$g/rebase-merge"; echo pick >"$g/rebase-merge/git-rebase-todo"; state rebase
  echo x 1 >"$g/rebase-merge/git-rebase-todo"; state exec; echo x 2 >"$g/rebase-merge/git-rebase-todo"; state 'another exec'
}

# Paths in .git/config: those the agent can write to are reported.
s_git_paths() {
  ready; local w=$R/ws/a l; repo "$w"; p create claude a "$w"
  ln -s "$w/real" "$HOME/link"; ln -s /x "$w/out"
  for l in '[core]\n\thooksPath = .husky/_' "[core]\nhookspath=$w/h" \
    '[CORE] HooksPath = "my hooks" ; x' '[include]\n\tpath = ../.gitconfig' \
    '[includeIf "gitdir:~/a]b/"]\n\tpath = ../.gitconfig' \
    '[core]\n\thooksPath = .git/hooks/../x' '[core]\n\thooksPath = ~/link' '[core]\n\thooksPath = out' \
    '[core]\n\thooksPath = ~/hooks' '[core]\n\thooksPath = .git/hooks' \
    '[core]\n\thooksPath = /dev/null' '[core]\n#\thooksPath = .husky' \
    '[submodule "x"]\n\tpath = lib/x'; do
    echo "== $l"; echo -e "$l" >"$w/.git/config"; p check a
  done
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
  repo "$w"; p check a; p recreate a; p check a
  local f; for f in config hooks info commondir; do
    mv "$w/.git/$f" "$w/x"; ln -s ../x "$w/.git/$f"; p start a; del "$w/.git/$f"; mv "$w/x" "$w/.git/$f"
  done
  mv "$w/.git" "$w/x"; ln -s x "$w/.git"; p start a; del "$w/.git" "$w/x"
  p check a; echo 'gitdir: /x' >"$w/.git"; p recreate a; p check a; del "$w/.git"
  ln -s /x "$w/.git"; p check a; p recreate a; p check a; del "$w/.git"
  repo "$w"; del "$w/.git/info"; ln -s /x "$w/.git/info"; p recreate a; p check a
  del "$w/.git/config"; p recreate a; p check a
}

s_sessions() {
  ready; p create claude a "$R/ws/a"
  p attach a -- --a 'b c' -d; p attach a --yolo -- x; p list
  echo '$ shell'; "$PADDOCK" shell a 2>&1 <<<'echo hi; exit 7'; echo "-> $?"
  p start a; p shell a; p list; p stop a
  echo stop_on_exit=no >"$C/config"; p shell a; p list; p stop a; del "$C/config"
}

# Two sessions: only the last one stops the instance.
s_two_sessions() {
  ready; p create claude a "$R/ws/a"
  mkfifo "$R/in"; "$PADDOCK" shell a <"$R/in" >/dev/null 2>&1 &
  local first=$!
  exec 5>"$R/in"
  called "*pd-a-agent bash "
  p shell a 5>&-; p list; exec 5>&-; wait "$first"; echo "-> $?"; p list
}

# A signal ends the session and stops the instance.
s_signals() {
  ready; p create claude a "$R/ws/a"
  mkfifo "$R/in"
  local sig pid n=0
  for sig in HUP TERM; do
    echo "== $sig"
    "$PADDOCK" shell a <"$R/in" >/dev/null 2>&1 & pid=$!
    exec 5>"$R/in"
    called "*pd-a-agent bash " $((++n))
    # The stub's hangup does nothing in the "container": end its shell.
    kill "-$sig" "$pid"; called "*kill -HUP*" $((2 * n - 1)); exec 5>&-; wait "$pid"; echo "-> $?"; p list
  done
}

# On a terminal: questions, the editor and podman exec -it.
s_terminal() {
  ready; p create claude a "$R/ws/a"
  # t ANSWERS ARGS...: runs paddock on a terminal of its own
  t() {
    local in=$1; shift
    printf '$ paddock'; printf ' %q' "$@"; echo " <<<${in@Q}"
    printf '%s' "$in" | script -qec "$(printf '%q ' "$PADDOCK" "$@")" /dev/null 2>&1 | tr -d '\r'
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
# Replaces what differs between runs and machines; shows control characters.
normalize() {
  sed -E "s#/tmux-$UID#/tmux-UID#g; s#$R/tmp/paddock\.[0-9a-f]+(/list\.txt)?#TMP#g; s#$R#ROOT#g; s#$PADDOCK_DATA_DIR#DATA#g
    s/(PADDOCK_SESSION=|_ )[0-9a-f]{16}/\1ID/g; s/--user $(id -u):$(id -g) /--user UID:GID /
    s/^paddock [0-9]+\.[0-9]+\.[0-9]+[^ ]*/paddock VERSION/" | cat -v
}

run_one() { # scenario
  local R=${T:?}/$1
  local C=$R/home/.config/paddock
  mkdir -p "$R"/{home,tmp,stub,bin}
  ln -s "$HERE/podman-stub" "$R/bin/podman"
  export HOME=$R/home TMPDIR=$R/tmp STUB=$R/stub PATH=$R/bin:$PATH
  unset XDG_CONFIG_HOME XDG_DATA_HOME XDG_RUNTIME_DIR TMUX_TMPDIR EDITOR VISUAL TERM COLORTERM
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
  } 2>&1 | normalize >"$T/$1.txt"
}

T=$(mktemp -d) || exit 2
trap 'rm -rf -- "${T:?}"' EXIT
mapfile -t all < <(declare -F | sed -n 's/^declare -f s_//p')
(($#)) || set -- "${all[@]}"
# Every run has its own directory, so they go side by side, one per CPU.
cpus=$(nproc)
for s; do
  declare -F "s_$s" >/dev/null || { echo "unknown scenario '$s'" >&2; exit 2; }
  while (($(jobs -rp | wc -l) >= cpus)); do wait -n; done
  run_one "$s" &
done
wait
failed=0
for s; do
  n=$(grep -c '^-> ' "$T/$s.txt")
  if ((n == 0)); then
    printf '  FAIL %-14s ran no commands\n' "$s"; failed=1
  elif ((update)); then
    mkdir -p "$EXPECTED"; cp "$T/$s.txt" "$EXPECTED/$s.txt"; printf '  saved %-14s %d commands\n' "$s" "$n"
  elif [[ ! -f $EXPECTED/$s.txt ]]; then
    printf '  FAIL %-14s has no expected results; run with --update\n' "$s"; failed=1
  elif git diff --no-index --no-color --no-ext-diff "$EXPECTED/$s.txt" "$T/$s.txt" >"$T/diff"; then
    printf '  PASS %-14s %d commands\n' "$s" "$n"
  else
    printf '  FAIL %-14s %d commands\n' "$s" "$n"; sed 's/^/    /' "$T/diff"; failed=1
  fi
done
exit "$failed"
