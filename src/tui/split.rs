// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! `paddock attach` with a shell of the host in the workspace next to it, in
//! tmux. tmux draws the panes, so that no code of ours has to interpret what
//! the agent prints.

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use ratatui::crossterm::terminal;

use crate::config::Ctx;
use crate::ui::Res;

/// The oldest tmux that keeps the agent from the terminal: 3.2 always passes on what
/// is wrapped for that, such as a question for the clipboard.
const TMUX: (u32, u32) = (3, 3);

/// Runs `paddock attach`, given as arguments. Then waits for Enter, but not
/// after F8 if the workspace has no warnings to read, and ends the host's shell
/// too, unless a command still runs in it: that keeps its pane.
const AGENT_PANE: &str = r#"
trap : INT
name=$1; shift
"$@"
code=$?
# For F8. Twice, as F8 may have ended the first instead of paddock. With -t, as tmux
# would take the active pane, not this one.
tmux set -p -t "$TMUX_PANE" @paddock_state ended || tmux set -p -t "$TMUX_PANE" @paddock_state ended
[ "$code" = 0 ] && how= || how=" with exit status $code"
if [ "$(tmux show-options -wqv @paddock_return)" != 1 ] || ! "$1" check "$name" >/dev/null 2>&1; then
  tmux set -p -t "$TMUX_PANE" @paddock_state asks
  printf "\nSession of '%s' ended%s. Press Enter to return to paddock.\n" "$name" "$how"
  [ "$(tmux list-panes -s | wc -l)" = 1 ] ||
    printf 'If a command still runs in the host shell, that stays open until you exit it.\n'
  read -r _
fi
for pid in $(tmux list-panes -s -F '#{pane_pid}'); do
  [ "$pid" != $$ ] || continue
  children=$(cat "/proc/$pid/task/$pid/children") 2>/dev/null || exit 0
  [ -z "$children" ] || exit 0
done
tmux kill-session
"#;

/// Runs the user's shell, not as a login shell. Checks the workspace before, as
/// a prompt may already run git there, and asks if there are warnings; again if
/// others came, or what they are about changed, until the answer. Keeps a checksum of those that were accepted: tmux
/// 3.4 prints a $ in the value of an option as \$.
const HOST_PANE: &str = r##"
accepted=
until found=$("$1" check "$2" --state 2>&1) || [ "$found" = "$accepted" ]; do
  printf "%s\n\nOpen a shell of the host in this workspace anyway? [y/N] " "${found%?paddock: state *}"
  read -r reply
  case $reply in [yY]|[yY][eE][sS]) ;; *) exit 0 ;; esac
  accepted=$found
done
# From now on, RECHECK looks for others. With -t: this pane may not be the active one.
tmux set -p -t "$TMUX_PANE" @paddock_accepted "$(printf %s "$accepted" | sha256sum)" \; \
  set -p -t "$TMUX_PANE" @paddock_open 1
shell=$(tmux display-message -p "#{default-shell}")
exec "$shell"
"##;

/// Checks the workspace again when the host's pane is entered: the agent may have
/// changed it since. Fails if there are warnings the user has not accepted.
const RECHECK: &str = r##"
# The pane still checks or asks itself.
[ "$(tmux show-options -pqv -t "$3" @paddock_open)" = 1 ] || exit 0
if found=$("$1" check "$2" --state 2>&1); then
  tmux set -p -t "$3" -u @paddock_accepted
  exit 0
fi
sum=$(printf %s "$found" | sha256sum) && [ -n "$sum" ] &&
  [ "$sum" = "$(tmux show-options -pqv -t "$3" @paddock_accepted)" ]
"##;

/// Shows the warnings that RECHECK found. Goes back to the agent unless they are
/// accepted.
const ACCEPT: &str = r##"
back() {
  tmux select-pane -Z -t "$(tmux list-panes -s -f "#{@paddock_agent}" -F "#{pane_id}")"
  exit 0
}
trap back INT HUP TERM
found=$("$1" check "$2" --state 2>&1) && exit 0
printf "%s\n\nThis is new since the shell of the host was opened. Go to it anyway? [y/N] " "${found%?paddock: state *}"
read -r reply
case $reply in [yY]|[yY][eE][sS]) ;; *) back ;; esac
tmux set -p -t "$(tmux show-options -wv @paddock_in)" @paddock_accepted "$(printf %s "$found" | sha256sum)"
"##;

/// Version in the output of `tmux -V`, such as "tmux 3.5a" or "tmux next-3.6".
fn version(output: &str) -> Option<(u32, u32)> {
    let v = output.trim().strip_prefix("tmux ")?.trim_start_matches("next-");
    let (major, minor) = v.split_once('.')?;
    let digits = minor.find(|c: char| !c.is_ascii_digit()).unwrap_or(minor.len());
    Some((major.parse().ok()?, minor[..digits].parse().ok()?))
}

/// $PATH without relative entries: the panes start in the workspace, where the
/// agent could have put programs. An empty entry is the current directory too.
fn safe_path(path: &OsStr) -> OsString {
    let dirs = std::env::split_paths(path).filter(|d| d.is_absolute());
    std::env::join_paths(dirs).unwrap_or_default()
}

fn have_tmux(path: &OsStr) -> bool {
    let out = Command::new("tmux").env("PATH", path).arg("-V").stdin(Stdio::null()).output();
    out.is_ok_and(|o| version(&String::from_utf8_lossy(&o.stdout)) >= Some(TMUX))
}

/// The arguments that give this tmux a socket of its own: in the runtime dir, else
/// in tmux's own directory. Neither can be in a workspace, see
/// `check_workspace_path`: the agent could use it to type into the host's shell.
fn socket() -> [OsString; 2] {
    let name = format!("paddock-{}", std::process::id());
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    match runtime.filter(|d| d.is_absolute() && d.is_dir()) {
        Some(d) => ["-S".into(), d.join(name).into()],
        None => ["-L".into(), name.into()],
    }
}

/// The command that runs `paddock <args>` in tmux, with a shell of the host
/// next to it while the terminal is wide enough. None if `args` is not an
/// attach, split_width is empty or tmux is missing.
pub fn command(ctx: &Ctx, args: &[&str]) -> Res<Option<Command>> {
    let ["attach", name, ..] = args else { return Ok(None) };
    let Ok(width) = ctx.cfg("split_width").parse::<u16>() else { return Ok(None) };
    let Some(config) = ctx.data_file("tmux.conf") else { return Ok(None) };
    let path = safe_path(&std::env::var_os("PATH").unwrap_or_default());
    if path.is_empty() || !have_tmux(&path) {
        return Ok(None);
    }
    let ws = ctx.existing_instance(name)?.verify_workspace()?;
    let exe = std::env::current_exe()?;
    let script = |text: &str| {
        let words = ["sh", "-c", text, "sh", &exe.to_string_lossy(), name];
        words.map(quoted).join(" ")
    };

    let mut c = Command::new("tmux");
    // A server of its own, also inside another tmux.
    c.env("PATH", path).env_remove("TMUX").env_remove("TMUX_PANE");
    c.args(socket()).arg("-f").arg(config);
    // The panes start in tmux's directory. Not with -c, which expands formats.
    c.current_dir(ws);
    c.args(["start-server", ";", "set", "-g", "@paddock_width", &width.to_string(), ";"]);
    c.args(["set", "-g", "@paddock_name", name, ";"]);
    c.args(["set", "-g", "mouse", if ctx.cfg("mouse") == "yes" { "on" } else { "off" }, ";"]);
    c.args(["set", "-g", "default-command", &format!("exec {}", script(HOST_PANE)), ";"]);
    c.args(["set", "-g", "@paddock_recheck", &script(RECHECK), ";"]);
    c.args(["set", "-g", "@paddock_accept", &escaped(&script(ACCEPT)), ";"]);
    c.args(["new-session", "--", "sh", "-c", AGENT_PANE, "sh", name]).arg(&exe).args(args);
    c.args([";", "set", "-p", "@paddock_agent", name]);
    // Later, share/tmux.conf opens it when the terminal gets wider.
    if terminal::size()?.0 >= width {
        c.args([";", "set", "-w", "@paddock_opened", "1", ";", "split-window", "-hd"]);
    }
    Ok(Some(c))
}

/// `s` as one word for any shell.
fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// `s` for `printf %b`, without $: tmux 3.4 prints that as \$.
fn escaped(s: &str) -> String {
    s.replace('\\', r"\0134").replace('$', r"\0044")
}

#[cfg(test)]
mod tests {
    #[test]
    fn escaped() {
        assert_eq!(super::escaped(r"a \$b\n"), r"a \0134\0044b\0134n");
    }

    #[test]
    fn safe_path() {
        let safe = |p: &str| super::safe_path(p.as_ref());
        assert_eq!(safe(".:/usr/bin::bin:/bin:"), "/usr/bin:/bin");
        assert_eq!(safe("."), "");
        assert_eq!(safe(""), "");
    }

    #[test]
    fn version() {
        let v = ["tmux 3.5a\n", "tmux 3.2", "tmux next-3.10", "tmux 2.9a", "tmux master", ""];
        let want = [Some((3, 5)), Some((3, 2)), Some((3, 10)), Some((2, 9)), None, None];
        assert_eq!(v.map(super::version), want);
    }
}
