#!/usr/bin/env python3
# Copyright (C) 2026 Tim Teichmann
# SPDX-License-Identifier: GPL-2.0-or-later
"""End-to-end test of `paddock tui` on a pseudo-terminal, against
tests/podman-stub: no Podman, network or images needed. Works in a temporary
directory with its own $HOME.

  tests/tui.py [main] [split] [closed] [resized]
"""
import base64, fcntl, os, pty, re, select, shutil, signal, struct, subprocess, sys, tempfile, termios, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
PADDOCK = os.path.realpath(os.environ.get("PADDOCK", HERE / "../target/release/paddock"))
failed = 0


def check(what, ok, detail=""):
    global failed
    print(f"  {'PASS' if ok else 'FAIL'} {what}")
    if not ok:
        failed += 1
        print(f"       {str(detail)[-300:]}")


class Tui:
    def __init__(self, env, *args, columns=100):
        self.out = b""
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            # Ignored in background jobs of a shell, which sessions would inherit.
            signal.signal(signal.SIGINT, signal.SIG_DFL)
            os.execve(PADDOCK, [PADDOCK, *args], env)
        self.resize(columns)

    def resize(self, columns):
        fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", 30, columns, 0, 0))

    def until(self, cond, timeout=5):
        """Reads output until cond() holds."""
        end = time.monotonic() + timeout
        while not cond():
            if time.monotonic() > end:
                return False
            if select.select([self.fd], [], [], 0.02)[0]:
                try:
                    self.out += os.read(self.fd, 65536)
                except OSError:  # it closed the terminal and ends soon
                    time.sleep(0.02)
        return True

    def shows(self, text):
        """True once text is drawn after the last keys that were sent. Blanks do
        not count: the TUI moves the cursor over those that are there already."""
        want = text.replace(" ", "")
        plain = lambda: re.sub(r"\x1b\[[0-9;?]*[A-Za-z]|\s", "", self.out.decode(errors="replace"))
        return self.until(lambda: want in plain())

    def idle(self):
        """Waits until the command in the background has ended, as only one runs
        at a time."""
        def runs(stat):
            try:
                parent = int(stat.read_text().rsplit(")", 1)[1].split()[1])
                return parent == self.pid and os.readlink(stat.parent / "exe") == PADDOCK
            except (OSError, IndexError, ValueError):  # it ended meanwhile
                return False

        self.until(lambda: not any(runs(p) for p in Path("/proc").glob("[0-9]*/stat")), 10)
        self.until(lambda: False, 0.25)  # it is noticed every 0.1 s

    def keys(self, k):
        self.out = b""
        os.write(self.fd, k.encode())

    def ends(self):
        """Exit status once it has ended."""
        status = []

        def ended():
            pid, s = os.waitpid(self.pid, os.WNOHANG)
            if pid:
                status.append(os.waitstatus_to_exitcode(s))
            return bool(pid)

        self.until(ended)
        self.until(lambda: False, 0.1)
        return status[0] if status else None


def setup(tmp):
    """The stub, a tool "sh" and its instance "a"."""
    r = Path(tmp).resolve()
    stub, cfg = r / "stub", r / "home/.config/paddock"
    for d in ("bin", "home", "stub/img", "home/.config/paddock/tools/sh"):
        (r / d).mkdir(parents=True)
    (stub / ".paddock-stub").touch()
    # As the stub, but a followed log does not end, and sessions run session-tool.
    # With the file "hangup", they can be hung up. Not always: Ctrl-C also
    # reaches paddock here, as only the real podman makes the terminal raw.
    podman = r / "bin/podman"
    podman.write_text(
        f"""#!/bin/bash
if [[ "$1 $2" == "exec -it" ]]; then echo $$ >"$STUB/session"; echo "session" >>"$STUB/calls"; exec "{r}/bin/session-tool"; fi
[[ ! -e "$STUB/hangup" || "$*" != *"kill -HUP"* ]] || kill -HUP "$(<"$STUB/session")" 2>/dev/null
"{HERE}/podman-stub" "$@" || exit
[[ "$1 $2" != "logs --follow" ]] || exec sleep 60
"""
    )
    podman.chmod(0o755)
    curl = r / "bin/curl"
    curl.write_text("#!/bin/bash\necho '{\"version\":\"9.9.9\"}'\n")
    curl.chmod(0o755)
    env = {
        "HOME": str(r / "home"), "STUB": str(stub), "TERM": "xterm-256color", "LC_ALL": "C.UTF-8",
        "PATH": f"{r}/bin:{os.environ['PATH']}", "PADDOCK_DATA_DIR": str(HERE.parent / "share"),
    }
    # Shows what it reads, without line editing, and exits at the end of input.
    tool = r / "bin/session-tool"
    tool.write_text(
        """#!/bin/bash
trap 'echo interrupted; hit=1' INT
while :; do
  hit=
  if IFS= read -r l; then echo "<$l>"; [[ $l != clip ]] || printf '\\e]52;c;aGVsbG8=\\a\\e]52;c;?\\a\\ePtmux;\\e\\e]52;c;?\\a\\e\\\\'; elif [[ -z $hit ]]; then exit 4; fi
  [[ $l != quit ]] || exit 3
done
"""
    )
    tool.chmod(0o755)
    (cfg / "tools/sh/settings").mkdir()
    (cfg / "tools/sh/settings/quiet.env").write_text("# Says less\nQUIET=1\n")
    (cfg / "tools/sh/tool.conf").write_text("command=bash\n")
    (cfg / "images").write_text("sh=1.0.0\n")
    (cfg / "tools/sh/Containerfile").write_text("FROM x\n")
    for i in ("sh:1.0.0", "proxy:latest"):
        (stub / f"img/localhost%paddock-{i}").write_text("built=1\n")
    line = "paddock-access 2026-01-01T00:00:01+0000 10.89.1.2 CONNECT {} 443 {} 1\n"
    (stub / "access").write_text(line.format("fine.org", "TCP_TUNNEL") + line.format("blocked.org", "TCP_DENIED"))
    subprocess.run([PADDOCK, "create", "sh", "a", str(r / "ws")], env=env, check=True, capture_output=True)
    return r, stub, cfg, env


def main(tmp):
    r, stub, cfg, env = setup(tmp)
    (cfg / "config").write_text("split_width=\n")  # tmux is for split()
    # 100 MB in the home volume, besides the 2.3 GB of the stub's containers.
    (stub / "data/pd-a-home").mkdir(parents=True)
    with open(stub / "data/pd-a-home/f", "wb") as f:
        os.posix_fallocate(f.fileno(), 0, 100_000_000)
    calls = lambda: (stub / "calls").read_text()
    domains = lambda: (cfg / "instances/a/domains.txt").read_text()

    p = subprocess.run([PADDOCK, "tui"], env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True)
    check("refuses to run without a terminal", p.returncode == 1 and "needs a terminal" in p.stderr, p)

    t = Tui(env, "tui")
    check("shows the instance", t.shows("created"), t.out)
    check("shows its size", t.shows("2.4 GB"), t.out)
    check("shows the log", t.shows("blocked.org"), t.out)
    first = t.out
    check("shows the horse", "▀" in t.out.decode(errors="replace"), t.out)
    t.out = b""
    check("... asleep, as the instance is stopped", t.shows("zzz"), t.out)
    check("asks for the mouse", b"\x1b[?1000h" in first, first[:200])
    t.keys("\x1b[<0;16;30M\x1b[<0;16;30m")  # a click on "s start" in the last line
    check("a click on a key asks", t.shows("keeps running until") and "start pd-a-agent" not in calls(), t.out)
    t.keys("y")
    check("... and y starts it", t.shows("is running") and "start pd-a-agent" in calls(), t.out)
    check("... and the state changes", t.shows("running"), t.out)
    t.shows("blocked.org")
    t.keys("y")
    path = base64.b64encode(str(r / "ws").encode())
    check("y copies the workspace", t.until(lambda: b"\x1b]52;c;" + path + b"\x07" in t.out), t.out)
    t.keys("i")
    check("i shows what the instance uses", t.shows("312.5MB / 4.295GB"), t.out)
    t.keys("i")
    t.keys("h")
    check("h lists the blocked hosts", t.shows("[ ]"), t.out)
    t.keys("h")
    t.shows("fine.org")
    t.keys("a")
    check("a asks", t.shows("allow a domain"), t.out)
    t.keys("n")
    t.keys("a")
    t.shows("allow a domain")
    check("nothing is allowed without y", "blocked.org" not in domains(), domains())
    t.keys("y")
    check("y allows the domain", t.until(lambda: "\nblocked.org\n" in domains()), domains())
    check("... and reloads the proxy", t.shows("proxy reloaded"), t.out)
    t.idle()
    t.keys("uy")
    check("u takes it back", t.until(lambda: "blocked.org" not in domains()), domains())
    t.idle()
    t.keys("\ry")
    check("Enter attaches", t.until(lambda: "\nsession\n" in calls()), t.out)
    check("... without the mouse", t.out.rfind(b"\x1b[?1000l") > t.out.rfind(b"\x1b[?1000h"), t.out)
    t.keys("one two\n")
    check("the session gets the terminal", t.shows("<one two>"), t.out)
    t.keys("\x03")
    time.sleep(0.2)
    t.keys("x\n")  # bash runs the trap after the next line
    check("Ctrl-C reaches the session", t.shows("interrupted"), t.out)
    for i in range(20):
        t.keys(f"line {i}\n")
        if not t.shows(f"<line {i}>"):
            break
    check("... which still gets all input", t.shows("<line 19>"), t.out)
    t.keys("quit\n")
    check("... and the TUI is still there afterwards", t.shows("Press Enter"), t.out)
    t.keys("\n")
    check("Enter returns", t.shows("paddock instances"), t.out)
    t.keys("x")
    t.shows("No session is open")
    check("x asks", "stop -t 5 pd-a-agent" not in calls(), calls())
    t.keys("\r")
    t.idle()
    check("Enter alone is no", "stop -t 5 pd-a-agent" not in calls(), calls())
    t.keys("xk\r")
    check("k and Enter stop it", t.shows("stopped") and "stop -t 5 pd-a-agent" in calls(), t.out)
    t.idle()
    other = Tui(env, "shell", "a")
    check("another terminal opens a shell", other.until(lambda: calls().count("\nsession\n") == 2), other.out)
    time.sleep(2.2)  # until the next look at the instances
    t.keys("x")
    check("x tells that this ends its session", t.shows("the open session"), t.out)
    t.keys("n")
    other.keys("quit\n")
    other.ends()
    t.keys("by")
    check("b opens a shell", t.until(lambda: calls().count("\nsession\n") == 3), t.out)
    t.keys("quit\n")
    t.shows("Press Enter")
    t.keys("\n")
    t.shows("paddock instances")
    t.keys("pa")
    check("p and a ask for packages", t.shows("add packages"), t.out)
    t.keys("jq tree\r")
    check("... which are built", t.shows("RECREATE") and "needed jq tree" in calls(), t.out)
    t.idle()
    t.keys("-y")
    check("- removes one", t.until(lambda: "needed tree" in calls()), calls()[-300:])
    t.idle()
    t.keys("t y")
    check("Space turns a setting on",
          t.until(lambda: "\nquiet\n" in (cfg / "instances/a/settings.txt").read_text()), t.out)
    t.idle()
    t.keys("ry")
    check("r recreates", t.shows("recreated containers"), t.out)
    t.idle()
    t.keys("T\x1b[B")
    check("T shows the tools", t.shows("9.9.9"), t.out)
    t.keys("v")
    t.shows("Version of sh")
    t.keys("2.0.0\r")
    check("v builds a version", t.until(lambda: "sh=2.0.0" in (cfg / "images").read_text()), t.out)
    check("... which the instance does not use yet", t.shows("version"), t.out)
    t.idle()
    t.keys("Ry")
    check("R recreates it", t.shows("recreated containers"), t.out)
    t.idle()
    t.keys("Hy")
    check("H checks the host", t.shows("problem(s),"), t.out)
    t.keys("q")  # closes the messages
    t.idle()
    t.keys("Tpy")
    check("p removes old images", t.shows("image(s) removed"), t.out)
    t.idle()
    t.keys("la")
    check("l and a ask for a domain", t.shows("add a domain"), t.out)
    t.keys("new.org\r")
    check("... which is added", t.until(lambda: "\nnew.org\n" in domains()), domains())
    t.idle()
    t.keys("\x1b[F-y")
    check("- removes the selected one", t.until(lambda: "new.org" not in domains()), domains())
    t.idle()
    t.keys("Da")
    t.shows("Type the name")
    t.keys("\r")
    check("D removes the instance", t.until(lambda: not (cfg / "instances/a").exists()), t.out)
    check("... and the workspace stays", (r / "ws").is_dir() and t.shows("No instances yet"), t.out)
    t.idle()
    t.keys("qy")
    check("q quits", t.ends() == 0, t.out)
    check("... and restores the terminal", b"\x1b[?1049l" in t.out and b"\x1b[?1000l" in t.out, t.out)

    t = Tui(env)
    # Not the first line: letters shared with "loading ..." are not drawn again.
    check("plain paddock opens the TUI", t.shows("asks for the directory"), t.out)
    t.keys("n")
    check("n asks for a new instance", t.shows("< sh >"), t.out)
    t.keys("\x7f" * 40 + "new\r" + "\x7f" * 200 + "~/new ws\rb.org\r\r\r")
    # Of the rest, letters shared with the form are not drawn again.
    check("... and shows what it does", t.shows("yes, create it"), t.out)
    t.keys("y")
    check("... and creates it", t.until(lambda: (cfg / "instances/new/workspace").exists())
          and (cfg / "instances/new/workspace").read_text() == f"{r}/home/new ws\n", t.out)
    check("... and lists it", t.shows("~/new ws"), t.out)
    t.out = b""
    os.kill(t.pid, signal.SIGTERM)
    check("SIGTERM ends it", t.ends() == 143, t.out)
    check("... and restores the terminal", b"\x1b[?1049l" in t.out, t.out)


def split(tmp):
    """Attach next to a shell of the host, in tmux."""
    r, stub, cfg, env = setup(tmp)
    env |= {"SHELL": "/bin/bash", "XDG_RUNTIME_DIR": str(r / "run")}
    (r / "run").mkdir()
    # The agent could put programs into the workspace.
    env["PATH"] = f".:{env['PATH']}:"
    (r / "ws").mkdir(exist_ok=True)
    for name in "tmux", "sh", "podman", "cat", "wc":
        (r / "ws" / name).write_text(f"#!/bin/bash\ntouch {r}/planted-{name}\n")
        (r / "ws" / name).chmod(0o755)
    (stub / "hangup").touch()
    calls = lambda: (stub / "calls").read_text()
    t = Tui(env, "tui", columns=200)

    socket = None

    def tmux(*args):
        p = subprocess.run(["tmux", *(socket or ["-S", f"{r}/run/paddock-{t.pid}"]), *args], env=env, capture_output=True, text=True)
        return p.stdout.strip()

    def panes(want):
        """Waits for the panes: agent or host, with * if it is the active one."""
        form = "#{?@paddock_agent,agent,host}#{?pane_active,*,}#{?window_zoomed_flag, zoomed,}"
        return t.until(lambda: tmux("list-panes", "-F", form).splitlines() == want)

    def attach(keys="\ry"):
        n = calls().count("\nsession\n")
        t.shows("created")
        t.keys(keys)
        return t.until(lambda: calls().count("\nsession\n") > n)

    def back():
        return t.shows("paddock instances") and tmux("list-sessions") == ""

    check("a wide terminal is split", attach() and panes(["agent*", "host"]), t.out)
    check("... and says which pane is the host", t.shows("host: a"), t.out)
    check("... and which the agent", t.shows("paddock container: a"), t.out)
    left = lambda: tmux("display-message", "-p", "#{T:status-left}")
    check("the status line names the active pane", "active: paddock container: a" in left(), left())
    t.keys("hello\n")
    check("the agent has the keys", t.shows("<hello>"), t.out)
    tmux("set-buffer", "secret")
    t.keys("clip\n")
    t.until(lambda: False, 0.5)  # an answer would come as input
    out = t.out
    check("no question about the clipboard reaches the terminal", not re.search(rb"\]52;[a-z]*;\?", out), out)
    t.keys("after\n")
    check("the agent cannot read the clipboard", t.shows("<after>"), t.out)
    if tmux("show", "-sqv", "get-clipboard"):
        check("... but set it", re.search(rb"\]52;[a-z]*;aGVsbG8=", out), out)
    t.keys("\x1b[17~")
    check("F6 goes to the host", panes(["agent", "host*"]), t.out)
    check("... and the status line says so", "active: host: a" in left(), left())
    # As the agent can with OSC 52. By the middle button, the menu of the right one,
    # and F12 ].
    tmux("set-buffer", f"touch {r}/pasted\n")
    for keys in "\x1b[<1;150;10M\x1b[<1;150;10m\n", "\x1b[<2;150;10M", "p\x1b[<2;150;10m\n", "\x1b[24~]\n":
        t.keys(keys)
        t.until(lambda: False, 0.4)
    check("tmux's buffer cannot be pasted there", not (r / "pasted").exists(), t.out)
    t.keys("pwd; echo host-$((40+2))\n")
    check("... which runs commands", t.shows("host-42"), t.out)
    check("... in the workspace", t.shows(str(r / "ws")), t.out)
    t.resize(100)
    check("a narrow terminal shows one pane", panes(["agent zoomed", "host* zoomed"]), t.out)
    t.keys("\x1b[17~")
    check("... and F6 the other one", panes(["agent* zoomed", "host zoomed"]), t.out)
    t.resize(200)
    check("a wide one shows both again", panes(["agent*", "host"]), t.out)
    t.keys("\x1b[18~")
    check("F7 shows one pane", panes(["agent* zoomed", "host zoomed"]), t.out)
    t.keys("\x1b[18~")
    check("... and both again", panes(["agent*", "host"]), t.out)
    t.keys("\x1b[17~")
    panes(["agent", "host*"])
    t.keys("exit\n")
    check("the agent stays without the host's shell", panes(["agent*"]), t.out)
    t.keys("\x1b[17~")
    check("... and F6 opens a new one", panes(["agent", "host*"]), t.out)
    t.keys("\x1b[17~")
    panes(["agent*", "host"])
    t.keys("quit\n")
    check("the end of the agent is shown", t.shows("ended with exit status 3. Press Enter"), t.out)
    check("... after the instance was stopped", "stop -t 5 pd-a-agent" in calls(), calls()[-300:])
    t.keys("\n")
    check("Enter returns to the TUI", back(), t.out)
    check("no program in the workspace was run", not list(r.glob("planted-*")), list(r.glob("planted-*")))

    attach()
    panes(["agent*", "host"])
    t.keys("\x1b[17~")
    panes(["agent", "host*"])
    t.keys("sleep 50\n")
    t.until(lambda: "sleep" in tmux("list-panes", "-F", "#{pane_current_command}"))
    t.keys("\x1b[17~")
    panes(["agent*", "host"])
    t.keys("quit\n")
    t.shows("Press Enter")
    t.keys("\n")
    check("a command in the host's shell goes on", panes(["host*"]), t.out)
    t.keys("\x03")
    t.keys("exit\n")
    check("... until that is left", back(), t.out)

    t.resize(100)
    check("a narrow terminal starts with the agent only", attach() and panes(["agent*"]), t.out)
    t.resize(200)
    check("... and gets the host's shell when it is wider", panes(["agent*", "host"]), t.out)
    t.resize(100)
    panes(["agent* zoomed", "host zoomed"])
    t.resize(200)
    check("... only once", panes(["agent*", "host"]), t.out)
    t.keys("\x1b[17~")
    panes(["agent", "host*"])
    t.keys("exit\n")
    panes(["agent*"])
    t.resize(100)
    t.until(lambda: tmux("display", "-p", "#{window_width}") == "100")
    t.resize(200)
    t.until(lambda: tmux("display", "-p", "#{window_width}") == "200")
    t.until(lambda: False, 0.3)
    check("... and not again after it was left", panes(["agent*"]), t.out)
    t.keys("quit\n")
    t.shows("Press Enter")
    t.keys("\n")
    check("... and Enter returns", back(), t.out)

    def f8(answer):
        t.keys("\x1b[19~")
        asked = t.shows("Close the session? (y/n)")
        t.keys(answer)
        return asked

    attach()
    panes(["agent*", "host"])
    check("F8 asks", f8("n"), t.out)
    t.keys("still\n")
    check("... and no goes on", t.shows("<still>") and panes(["agent*", "host"]), t.out)
    n = calls().count("stop -t 5 pd-a-agent")
    f8("y")
    check("... and yes returns without Enter", back(), t.out)
    check("... after the instance was stopped", calls().count("stop -t 5 pd-a-agent") == n + 1, calls()[-300:])
    attach()
    panes(["agent*", "host"])
    t.keys("quit\n")
    t.shows("Press Enter")
    f8("y")
    check("F8 also returns after the agent ended", back(), t.out)
    attach()
    panes(["agent*", "host"])
    t.keys("\x1b[17~")
    panes(["agent", "host*"])
    t.keys("sleep 50\n")
    t.until(lambda: "sleep" in tmux("list-panes", "-F", "#{pane_current_command}"))
    f8("y")
    check("F8 keeps a command in the host's shell", panes(["host*"]), t.out)
    f8("y")
    check("... until it is pressed again", back(), t.out)

    (r / "ws/.git/objects/info").mkdir(parents=True)
    (r / "ws/.git/HEAD").write_text("ref: refs/heads/main\n")
    (r / "ws/.git/refs/replace").mkdir(parents=True)
    (r / "ws/.git/refs/replace" / ("0" * 40)).write_text("1" * 40 + "\n")
    n = calls().count("\nsession\n")
    t.keys("\ry")
    check("warnings come before the host's shell", t.shows("in this workspace anyway?"), t.out)
    panes(["agent*", "host"])
    t.keys("\x1b[17~")
    panes(["agent", "host*"])
    t.keys("\n")
    check("... and no closes its pane", panes(["agent*"]), t.out)
    t.keys("\x1b[17~")
    check("... F6 asks again", t.shows("anyway?") and panes(["agent", "host*"]), t.out)
    t.keys("y\n")
    t.keys("echo yes-$((40+2))\n")
    check("... and yes opens it", t.shows("yes-42"), t.out)
    t.until(lambda: calls().count("\nsession\n") > n)
    # Changes of the agent while the shell is open.
    t.keys("\x1b[17~")
    panes(["agent*", "host"])
    t.keys("\x1b[17~")
    panes(["agent", "host*"])
    t.keys("echo same-$((40+2))\n")
    check("warnings that were accepted do not come again", t.shows("same-42"), t.out)
    t.keys("\x1b[17~")
    panes(["agent*", "host"])
    (r / "ws/sub/.git").mkdir(parents=True)
    for how, enter in ("F6", "\x1b[17~"), ("a click", "\x1b[<0;150;10M\x1b[<0;150;10m"):
        t.keys(enter)
        check(f"new ones come with {how}", t.shows("Go to it anyway?"), t.out)
        t.keys("\n")
        check("... and no goes back to the agent", panes(["agent*", "host"]), t.out)
        t.until(lambda: False, 0.3)
    t.keys("\x1b[17~")
    t.shows("Go to it anyway?")
    t.keys("y\n")
    t.until(lambda: "sub/.git" in tmux("show-options", "-pqv", "-t", ":.1", "@paddock_accepted"))
    # Keys go to the question until it is closed, which takes a moment.
    for _ in range(10):
        t.keys("echo go-$((40+2))\n")
        if t.until(lambda: b"go-42" in t.out, 0.5):
            break
    check("... and yes goes to the host", b"go-42" in t.out and panes(["agent", "host*"]), t.out)
    shutil.rmtree(r / "ws/sub")
    f8("y")
    check("F8 leaves the warnings to read", t.shows("Press Enter"), t.out)
    t.keys("\x1b[17~")
    panes(["agent*", "host"])
    t.keys("\n")
    back()
    attach()
    panes(["agent*", "host"])
    n = calls().count("stop -t 5 pd-a-agent")
    os.close(t.fd)
    end = time.monotonic() + 10
    while time.monotonic() < end and (calls().count("stop -t 5 pd-a-agent") == n or tmux("list-sessions")):
        time.sleep(0.05)
    check("closing the terminal ends the session",
          calls().count("stop -t 5 pd-a-agent") > n and tmux("list-sessions") == "", calls()[-300:])
    while time.monotonic() < end and not os.waitpid(t.pid, os.WNOHANG)[0]:
        time.sleep(0.05)

    del env["XDG_RUNTIME_DIR"]
    for where, want in (r, "agent*\nhost"), (r / "ws", ""):
        env["TMUX_TMPDIR"] = str(where)
        t = Tui(env, "tui", columns=200)
        socket = ["-L", f"paddock-{t.pid}"]
        attached = attach()
        shown = tmux("list-panes", "-F", "#{?@paddock_agent,agent,host}#{?pane_active,*,}")
        if want:
            check("works without a runtime dir", attached and shown == want, shown)
            t.keys("quit\n")
        else:
            check("no session if the agent could reach tmux's socket", not attached and shown == "" and b"refusing to use" in t.out, t.out)
        t.shows("Press Enter")
        t.keys("\n")
        t.shows("paddock instances")
        t.keys("qy")
        t.ends()

    env["TMUX_TMPDIR"] = str(r)
    (cfg / "config").write_text("split_width=\n")
    t = Tui(env, "tui", columns=200)
    check("an empty split_width turns it off", attach() and tmux("list-sessions") == "", t.out)
    t.keys("quit\n")
    t.shows("Press Enter")
    t.keys("\n")
    t.shows("paddock instances")
    t.keys("qy")
    t.ends()


def closed(tmp):
    """The terminal is closed while the TUI runs."""
    r, stub, cfg, env = setup(tmp)
    (cfg / "config").write_text("split_width=\n")
    for when in "the instances are shown", "it waits for Enter":
        t = Tui(env, "tui")
        t.shows("created")
        if when == "it waits for Enter":
            n = (stub / "calls").read_text().count("\nsession\n")
            t.keys("\ry")
            t.until(lambda: (stub / "calls").read_text().count("\nsession\n") > n)
            t.keys("quit\n")
            t.shows("Press Enter")
        os.close(t.fd)
        end = time.monotonic() + 5
        pid = status = 0
        while not pid and time.monotonic() < end:
            pid, status = os.waitpid(t.pid, os.WNOHANG)
            time.sleep(0.02)
        if not pid:
            os.kill(t.pid, signal.SIGKILL)
            os.waitpid(t.pid, 0)
        code = os.waitstatus_to_exitcode(status) if pid else "still running"
        check(f"closing the terminal ends the TUI while {when}", code == 129, code)


def resized(tmp):
    """Keys that arrive together with a new size of the terminal."""
    r, stub, cfg, env = setup(tmp)
    (cfg / "config").write_text("mascot=no\n")
    t = Tui(env, "tui")
    t.shows("created")
    lost = 0
    for i in range(150):
        # The second time while it still draws for the first.
        t.resize(200)
        time.sleep(i % 30 / 10000)
        t.resize(100)
        t.keys("/")
        lost += not t.until(lambda: b"with:" in t.out, 0.5)
        t.keys("\x1b")
        t.until(lambda: False, 0.05)
    check("no key is lost when the terminal is resized", lost == 0, f"{lost} of 150")
    t.keys("qy")
    check("... and q quits", t.ends() == 0, t.out)


tests = {"main": main, "split": split, "closed": closed, "resized": resized}
for name in sys.argv[1:] or tests:
    if name == "split" and not shutil.which("tmux"):
        print("  SKIP the split, as tmux is not installed")
        continue
    with tempfile.TemporaryDirectory() as tmp:
        tests[name](tmp)
print(f"\n{failed} failed")
sys.exit(failed > 0)
