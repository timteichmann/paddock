# Usage

## Commands

| Command | Description |
| --- | --- |
| `create <tool> <name> <path> [--domains d1,d2] [--packages p1,p2] [--settings s1,s2]` | create (not started). The tool is fixed for the instance. Refuses some paths, see [Workspace paths](security.md#workspace-paths) |
| `start <name>` / `stop <name>` | idempotent; proxy first, then agent. An instance started with `start` keeps running until `stop` |
| `stop --all` | stops every running instance; continues past failures and exits 1 if any |
| `check <name>` | the git and tool-settings warnings of `start`/`stop`, on demand: run it before git or the tool on the host while the agent works. Exits 1 if it warns, see [Git](security.md#git) |
| `attach <name> [--yolo] [-- tool args]` | runs the tool's command; starts the instance if needed, see [Sessions](#sessions). `--yolo` adds the tool's `yolo_args` (for Claude Code `--dangerously-skip-permissions`) and prints a warning |
| `shell <name>` | bash in the agent as the unprivileged user |
| `rm <name> [--force]` | removes containers, networks, home volume and config. Never touches the workspace |
| `recreate <name>...` | recreates containers, e.g. after `build` of a new version. Keeps the home volume (login). With several names it continues past failures, like `--all` |
| `recreate --all` | recreates every instance; continues past failures and exits 1 if any. Like `recreate <name>`, it ends running sessions and leaves the instances stopped |
| `list` | name, state, tool, number of extra domains and packages, workspace |
| `domains <name> list\|add\|rm\|edit` | live reload via `squid -k reconfigure`, no restarts |
| `packages <name> list\|add\|rm\|edit` | extra pacman packages for this instance, see [Packages](configuration.md#packages). Takes effect on `recreate` |
| `settings <name> list\|on\|off` | tool settings for this instance, e.g. `remote-control`, see [Tool settings](configuration.md#tool-settings). Takes effect on `recreate` |
| `tui` | instances and the live proxy log on one screen, see [TUI](#tui). Also without a command, on a terminal |
| `logs <name> [-f] [-n N] [--raw]` | `TIME ALLOWED/DENIED METHOD host:port (squid-code status)` |
| `build <tool> [--version X] [--refresh]` | builds proxy, base and tool image. Without `--version`, the latest version of the tool's npm package is resolved and pinned. `--refresh` rebuilds without the layer cache, to pick up current Arch packages |
| `prune` | removes tool images of versions other than the current one and untagged images left by rebuilds. Images a container still uses are kept: run `recreate --all` first to switch the instances |
| `tools` | available tools, their built version and where their definition comes from |
| `purge [--force] [--keep-images]` | removes everything paddock created for your user: all instances (containers, networks, home volumes incl. logins, also ones whose config is gone), the `localhost/paddock-*` images and the config dir (`--keep-images` keeps the proxy, base and tool images; instance images go with their instance). Lists it all and asks first. Never touches workspaces. Run it before uninstalling |
| `doctor` | checks the host (Podman version, rootless, netavark, subuid/subgid, cgroup delegation, SELinux relabel) and prints distro-specific fixes. Exits non-zero if something required is missing |

## TUI

`paddock` on a terminal, or `paddock tui`. The upper pane lists the instances, the
lower one follows the proxy log of the selected instance.

| Key | Action |
| --- | --- |
| `Tab`, `Up`/`Down` or `k`/`j` | switch between the panes, select |
| `Enter`, `Y`, `b` | attach, attach with `--yolo`, open a shell. In the log, `Enter` shows the details of the selected request instead |
| `s`, `x`, `r` | start, stop, recreate |
| `y` | copy the workspace of the instance, or the selected host, domain or name in the lower pane. The terminal has to support OSC 52 |
| `T` | the tools with their built and latest versions: `b` builds or updates the images of one, `v` builds a version you type, `p` removes old images |
| `H` | check this host, as `paddock doctor` does |
| `X` | stop all instances |
| `R` | recreate all instances that need it, see `RECREATE` |
| `c` | check the workspace |
| `n`, `D` | create an instance; remove it (asks for its name) |
| `a` | allow the host of the selected denied request, or of the last denied one |
| `h` | show the blocked hosts, once each with the number of requests: `Space` marks some, `a` allows them |
| `u` | take back what was allowed last; again for the one before, back to the start of the TUI |
| `l`, `p`, `t`, `i` | show the allowlist, packages, tool settings or details such as the CPU and memory in use; `Esc` returns to the log |
| `a`, `-`, `Space` | in these lists: add, remove, turn a setting on or off |
| `/` | show only what contains the text you type: instances by name, tool or workspace, or requests by host, whichever pane is selected. `Esc` shows all again |
| `o` | sort the instances by name, state or new denied requests |
| `d`, `m`, `?`, `q` | denied requests only, all messages, help, quit |

- Every action asks first: `y` or `n`, or select the answer and press `Enter`. `Ctrl-C`
  quits at once. Instances keep running.
- The agent chooses which hosts show up as denied, so check the name before you allow
  one.
- The mouse selects, answers and scrolls. Most terminals mark text while `Shift` is
  held. `mouse=no` in `~/.config/paddock/config` turns it off.
- `DENIED` counts the denied requests of an instance since you last selected it.
  With `bell=yes` in the config, the terminal also rings at each new one.
- `CPU` (100% is one core) and `MEMORY` are shown on terminals wide enough. The CPU
  limit in the details is that of the config, which applies from the next recreate on.
- `CHECK` is the result of the last check (`c`) since the TUI was opened, and its age. It
  is dim while the instance runs, as the agent can change the workspace at any time.
- `SIZE` is the image, what the containers wrote and the home volume, counted once a
  minute. Instances of the same tool version share their image.
- `RECREATE` names what changed since the containers were created: packages, settings
  or the version of the tool. It does not notice an image rebuilt with `--refresh`.

The TUI runs the commands above. `T` asks the npm registry for the latest versions, once
each. In scripts and pipes, `paddock` without a command prints the help.

### A shell of the host next to the agent

If tmux 3.3 or newer is installed, `Enter` and `Y` run the agent in tmux. When the terminal
has at least 160 columns, or as soon as you enlarge it to that, a shell of the host opens in
the workspace, to the right of the agent: for `git push`, tests and the like. `split_width`
in `~/.config/paddock/config` sets the number of columns; empty turns tmux and the shell
off. `paddock attach` never uses them.

| Key | Action |
| --- | --- |
| `F6` | go to the other pane; opens a new shell if you left the last one |
| `F7` | show only this pane, or both again |
| `F8` | close the session: ends the agent and returns to the TUI, after a question |
| `F12` | `F12` `[` or `F12` `PgUp` scrolls, `q` ends that. tmux's other keys are off: they could go to the host's shell without the check below |

- The right pane is **not** in the sandbox. It is marked `host: <name>` in red, and so is every
  pane but that of the agent, which is marked `paddock container: <name>` in green. The last line names the active one. See [Security](security.md) before you run what the agent wrote.
- Each time before the shell opens, the workspace is checked (as with `c`). If there are
  warnings, the pane shows them and asks first, as a prompt may already run git.
- The workspace is checked again each time you go to that pane (`F6` or a click), as the agent
  may have changed it since. New warnings are shown first, and old ones again if the config or
  hooks of a repository they name have changed; anything but `y` goes back.
- If you make the terminal narrower than `split_width`, only one pane is shown. A shell that
  you left does not open again by itself; press `F6`.
- When the agent ends, `Enter` returns to the TUI. `F8` needs no `Enter`, unless there are
  warnings about the workspace. If a command still runs in the host's
  shell, that stays open until you exit it. Closing the terminal ends both.
- With the mouse on, hold `Shift` to mark text as the terminal does. Copying in Claude Code
  itself needs a tmux that has the option `get-clipboard`; with an older one, the agent
  cannot set the clipboard.
- Paste with the terminal (`Ctrl-Shift-V`, or the middle button while you hold `Shift`).
  tmux's own ways to paste and its menu on the right button are off: the agent can fill
  tmux's buffer, and a line end in it could run a command in the host's shell.
- Relative entries of `PATH`, such as `.`, are left out there, as the agent could put
  programs into the workspace.
- paddock's tmux is separate from yours and ignores `~/.tmux.conf`. To change it, copy
  `tmux.conf` from the data dir to `~/.config/paddock/tmux.conf`. Your copy does not get
  fixes of later versions, so compare it after an update.

## Sessions

An instance that `attach` or `shell` started stops again when its last
`attach`/`shell` session ends, so no containers are left running (a running
rootless container can delay the host's shutdown). Closing the terminal ends
the session too: the tool gets a hangup, as in a local terminal. Sessions of
the same instance can run side by side; only the last one stops it. An
instance started with `paddock start` keeps running until `paddock stop`. Set
`stop_on_exit=no` in `~/.config/paddock/config` to keep instances running
after their sessions.

`attach` and `shell` pass your terminal's `TERM` and `COLORTERM` into the
instance, so Claude Code shows full colors. If the agent image has no terminfo
for your `TERM`, `xterm-256color` is used instead. Over SSH, `COLORTERM` is
usually not forwarded; set `COLORTERM=truecolor` on the host if your terminal
supports it.

## Installation

paddock is one program, written in Rust, plus its data directory `share/`
(defaults and tool definitions). From a checkout:

```bash
./install.sh                       # as a user: ~/.local/bin/paddock + ~/.local/share/paddock
cargo build --release && sudo ./install.sh   # system-wide: /usr/local
./install.sh --prefix /opt/paddock # any prefix: <prefix>/bin, <prefix>/share/paddock
```

As a user, `install.sh` runs `cargo build --release`, which downloads the
dependencies pinned in `Cargo.lock`, and copies files. As root it does not build,
only install what you built. `PADDOCK_BIN=FILE` installs that program instead.
It never installs packages or touches your config. As a user it runs `paddock doctor` at the end. Running it again
updates the installation, and `./install.sh --uninstall [--prefix DIR]`
removes it. Your config, instances and Podman images are kept. To remove those
as well, run `./install.sh --uninstall --purge`, which runs `paddock purge` first.
For distro packages,
`DESTDIR=$pkgdir ./install.sh --prefix /usr` stages the files.

It also installs bash completion (commands, options, instance and tool names,
and allowlisted domains for `domains <name> rm`) to
`<prefix>/share/bash-completion/completions/paddock`, which the
`bash-completion` package loads automatically. Without an install, run
`source completions/paddock.bash`.

`cargo build --release --no-default-features` builds paddock without the TUI and most of
its dependencies.

### Arch Linux

`packaging/arch/PKGBUILD` packages the checkout it sits in. It needs
no release tag, builds with cargo, and pulls in Podman, netavark and curl:

```bash
git clone https://github.com/timteichmann/paddock && cd paddock/packaging/arch
makepkg -si
```

To upgrade, run `git pull` and `makepkg -si` again. The version is that of
`Cargo.toml` plus the commit, e.g. `0.1.0.r3.gbaed21f`, so each pulled commit is an
upgrade for pacman. Uncommitted changes in the checkout are packaged too.

`sudo pacman -R paddock` removes the package. pacman never touches home
directories, so your instances, images and `~/.config/paddock` stay. To remove them,
run `paddock purge` as your user first. pacman reminds you on install, and
after removal it prints the manual clean-up commands.

### Data directory

paddock looks for the data directory in `$PADDOCK_DATA_DIR` (an absolute path), then `share/` next
to the (symlink-resolved) program, then `<prefix>/share/paddock` for a program in
`<prefix>/bin`, then `share/` of the checkout for `target/release/paddock`, then `~/.local/share/paddock`, `/usr/local/share/paddock` and
`/usr/share/paddock`. Running `target/release/paddock` from a checkout uses the
checkout's `share/`.
