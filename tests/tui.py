#!/usr/bin/env python3
# Copyright (C) 2026 Tim Teichmann
# SPDX-License-Identifier: GPL-2.0-or-later
"""End-to-end test of `paddock tui` on a pseudo-terminal, against
tests/podman-stub: no Podman, network or images needed. Works in a temporary
directory with its own $HOME.

  tests/tui.py [main] [split] [closed] [resized]
"""
import base64, codecs, fcntl, os, pty, re, select, shutil, signal, struct, subprocess, sys, tempfile, termios, time, traceback
from pathlib import Path

HERE = Path(__file__).resolve().parent
PADDOCK = os.path.realpath(os.environ.get("PADDOCK", HERE / "../target/release/paddock"))
LOG = "paddock-access 2026-01-01T00:00:01+0000 10.89.1.2 CONNECT {} 443 {} 1\n"
failed = 0


def check(what, ok, detail=""):
    global failed
    print(f"  {'PASS' if ok else 'FAIL'} {what}")
    if not ok:
        failed += 1
        print(f"       {str(detail)[-300:]}")


class Stuck(Exception):
    """Something that has to happen did not."""


class Screen:
    """What the TUI draws. Only whole frames count: each ends by hiding or showing
    the cursor. Knows what ratatui sends, which is not enough for tmux."""
    CODES = re.compile(r"\x1b\[([0-?]*)[ -/]*([@-~])|\x1b[]P].*?(?:\x07|\x1b\\)|\x1b[()].|\x1b[^][()P]|([^\x1b])", re.S)

    def __init__(self):
        self.decoder = codecs.getincrementaldecoder("utf-8")("replace")
        self.rest, self.cells, self.at = "", {}, (1, 1)
        self.frame, self.busy, self.was_busy = "", False, False

    def feed(self, data):
        self.rest += self.decoder.decode(data)
        end = 0
        for m in self.CODES.finditer(self.rest):
            if m.start() != end:
                break  # the rest of a code is still to come
            end = m.end()
            args, code, char = m.groups()
            row, col = self.at
            if char and char >= " ":
                self.cells[self.at] = char
                self.at = row, col + 1
            elif char == "\r":
                self.at = row, 1
            elif char == "\n":
                self.at = row + 1, col
            elif code == "H":
                self.at = tuple(int(n or 1) for n in (args.split(";") + [""])[:2])
            elif code == "J" or args == "?1049":
                self.cells = {}
            elif args == "?25":
                self.done()
        self.rest = self.rest[end:]

    def done(self):
        rows = [[" "] * 200 for _ in range(30)]
        for (row, col), char in self.cells.items():
            if row <= 30 and col <= 200:
                rows[row - 1][col - 1] = char
        rows = ["".join(r).rstrip() for r in rows]
        self.frame = "\n".join(rows)
        # Of the TUI, the last line tells which command runs in the background.
        self.busy = rows[-1].startswith(("running '", "quitting when"))
        self.was_busy |= self.busy


class Tui:
    """paddock on a terminal. What is waited for is looked at again whenever there
    is output, never after some time: everything these tests wait for is followed
    by output. LIMIT only ends a test that would hang."""
    LIMIT = int(os.environ.get("LIMIT", 60))

    def __init__(self, env, *args, columns=100):
        self.out = b""
        self.screen = Screen()
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            self.fd = 0
            self.resize(columns)
            # Ignored in background jobs of a shell, which sessions would inherit.
            signal.signal(signal.SIGINT, signal.SIG_DFL)
            os.execve(PADDOCK, [PADDOCK, *args], env)

    def resize(self, columns):
        fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", 30, columns, 0, 0))

    def read(self):
        """Waits for output. False once the terminal is closed."""
        if not select.select([self.fd], [], [], self.LIMIT)[0]:
            raise Stuck(f"no output for {self.LIMIT} s")
        try:
            data = os.read(self.fd, 65536)
        except OSError:  # all that had it open have ended
            return False
        self.out += data
        self.screen.feed(data)
        return bool(data)

    def until(self, cond):
        """Reads output until cond() holds."""
        end = time.monotonic() + self.LIMIT
        while not cond():
            if time.monotonic() > end:
                raise Stuck(f"not within {self.LIMIT} s")
            if not self.read() and not cond():
                raise Stuck("paddock has ended")
        return True

    def shows(self, *texts):
        """Waits until the TUI shows all texts."""
        return self.until(lambda: all(t in self.screen.frame for t in texts))

    def gone(self, text):
        return self.until(lambda: text not in self.screen.frame)

    def prints(self, text):
        """Waits until text is printed after the last keys that were sent, by a
        session or tmux. Blanks do not count: tmux may move the cursor instead."""
        want = text.replace(" ", "")
        plain = lambda: re.sub(r"\x1b\[[0-9;?]*[A-Za-z]|\x1b\(B|\s", "", self.out.decode(errors="replace"))
        return self.until(lambda: want in plain())

    def idle(self):
        """Waits until the command that the last keys started in the background has
        ended, as only one runs at a time."""
        return self.until(lambda: self.screen.was_busy and not self.screen.busy)

    def keys(self, k):
        self.out = b""
        self.screen.was_busy = False
        os.write(self.fd, k.encode())

    def ends(self):
        """Exit status once it has ended."""
        while self.read():
            pass
        return exit_status(self.pid)


def exit_status(pid):
    """Waits for the end of a child."""
    wait_for(os.pidfd_open(pid))
    return os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])


def wait_for(pidfd):
    """Waits for the end of a process."""
    ended = select.select([pidfd], [], [], Tui.LIMIT)[0]
    os.close(pidfd)
    if not ended:
        raise Stuck(f"a process still runs after {Tui.LIMIT} s")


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
[[ "$1 $2" != "logs --follow" ]] || exec sleep infinity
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
    # For "clip" it sets the clipboard and asks for it, then asks for the state of
    # the terminal, which is always answered: with that, all answers are there.
    tool = r / "bin/session-tool"
    tool.write_text(
        """#!/bin/bash
trap 'echo interrupted; hit=1' INT
echo ready
while :; do
  hit=
  if IFS= read -r l; then echo "<$l>"; elif [[ -z $hit ]]; then exit 4; fi
  if [[ $l == clip ]]; then
    stty -icanon -echo
    printf '\\e]52;c;aGVsbG8=\\a\\e]52;c;?\\a\\ePtmux;\\e\\e]52;c;?\\a\\e\\\\\\e[5n'
    IFS= read -rd n answer
    stty icanon echo
    printf 'answer: %q.\\n' "$answer"
  fi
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
    (stub / "access").write_text(LOG.format("fine.org", "TCP_TUNNEL") + LOG.format("blocked.org", "TCP_DENIED"))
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
    # Without the messages, which repeat names from the lists.
    lists = lambda *texts: t.until(lambda: all(x in t.screen.frame.split("┌ messages")[0] for x in texts))
    check("shows the instance", t.shows("a     created"))
    check("shows its size", t.shows("2.4 GB"))
    check("shows the log", t.shows("blocked.org"))
    check("asks for the mouse", b"\x1b[?1000h" in t.out, t.out[:200])
    check("shows the horse", t.shows("▀"))
    check("... asleep, as the instance is stopped", t.until(lambda: t.screen.frame.split("┌ proxy log")[0].count("z") >= 3))
    t.keys("\x1b[<0;16;30M\x1b[<0;16;30m")  # a click on "s start" in the last line
    check("a click on a key asks", t.shows("keeps running until") and "start pd-a-agent" not in calls(), calls())
    # The log is read again once it runs.
    with open(stub / "access", "a") as f:
        f.write(LOG.format("later.org", "TCP_DENIED"))
    t.keys("y")
    check("... and y starts it", t.idle() and t.shows("is running") and "start pd-a-agent" in calls(), calls())
    check("... and the state changes", t.shows("a     running"))
    check("... and the log is read again", t.shows("later.org"))
    t.keys("y")
    path = base64.b64encode(str(r / "ws").encode())
    check("y copies the workspace", t.until(lambda: b"\x1b]52;c;" + path + b"\x07" in t.out))
    t.keys("i")
    check("i shows what the instance uses", t.shows("312.5MB / 4.295GB"))
    t.keys("i")
    t.gone("312.5MB")
    t.keys("h")
    check("h lists the blocked hosts", t.shows("[ ]"))
    t.keys("h")
    t.shows("fine.org")
    t.keys("a")
    check("a asks", t.shows("allow a domain", "blocked.org"))
    t.keys("n")
    t.gone("allow a domain")
    check("nothing is allowed without y", "blocked.org" not in domains(), domains())
    t.keys("h")
    t.shows("[ ]")
    t.keys("a")
    t.shows("allow a domain")
    t.keys("y")
    check("y allows the domain", t.idle() and "\nlater.org\n" in domains() or "\nblocked.org\n" in domains(), domains())
    check("... and reloads the proxy", t.shows("proxy reloaded"))
    t.keys("uy")
    check("u takes it back", t.idle() and "blocked.org" not in domains() and "later.org" not in domains(), domains())
    t.keys("\ry")
    check("Enter attaches", t.prints("ready") and "\nsession\n" in calls(), calls())
    check("... without the mouse", t.out.rfind(b"\x1b[?1000l") > t.out.rfind(b"\x1b[?1000h"), t.out)
    t.keys("one two\n")
    check("the session gets the terminal", t.prints("<one two>"))
    t.keys("\x03")
    t.prints("^C")  # the kernel has sent the signal and dropped the input before
    os.write(t.fd, b"x\n")  # bash runs the trap at once or after the next line
    check("Ctrl-C reaches the session", t.prints("interrupted"))
    for i in range(20):
        t.keys(f"line {i}\n")
        t.prints(f"<line {i}>")
    check("... which still gets all input", True)
    t.keys("quit\n")
    check("... and the TUI is still there afterwards", t.prints("Press Enter"))
    t.keys("\n")
    check("Enter returns", t.shows("paddock instances"))
    t.keys("x")
    check("x asks", t.shows("Stop 'a'?") and "stop -t 5 pd-a-agent" not in calls(), calls())
    t.keys("\r")
    check("Enter alone is no", t.gone("Stop 'a'?") and "stop -t 5 pd-a-agent" not in calls() and not t.screen.was_busy, calls())
    t.keys("xk\r")
    check("k and Enter stop it", t.idle() and t.shows("a     created") and "stop -t 5 pd-a-agent" in calls(), calls())
    other = Tui(env, "shell", "a")
    check("another terminal opens a shell", other.prints("ready") and calls().count("\nsession\n") == 2, calls())
    t.keys("i")
    t.shows("1 open session")
    t.keys("ix")
    check("x tells that this ends its session", t.shows("the open session"))
    t.keys("n")
    t.gone("the open session")
    other.keys("quit\n")
    other.ends()
    t.keys("by")
    check("b opens a shell", t.prints("ready") and calls().count("\nsession\n") == 3, calls())
    t.keys("quit\n")
    t.prints("Press Enter")
    t.keys("\n")
    t.shows("paddock instances")
    t.keys("pa")
    check("p and a ask for packages", t.shows("add packages"))
    t.keys("jq tree\r")
    check("... which are built", t.idle() and t.shows("RECREATE") and "needed jq tree" in calls(), calls()[-300:])
    lists("│jq ", "│tree ")
    t.keys("-y")
    check("- removes one", t.idle() and "needed tree" in calls(), calls()[-300:])
    t.keys("t")
    lists("off  quiet")
    t.keys(" y")
    check("Space turns a setting on", t.idle() and "\nquiet\n" in (cfg / "instances/a/settings.txt").read_text())
    t.keys("ry")
    check("r recreates", t.idle() and t.shows("recreated containers"))
    t.keys("T\x1b[B")
    check("T shows the tools", t.shows("9.9.9"))
    t.keys("v")
    t.shows("Version of sh")
    t.keys("2.0.0\r")
    check("v builds a version", t.idle() and "sh=2.0.0" in (cfg / "images").read_text())
    check("... which the instance does not use yet", lists("RECREATE", "version"))
    t.keys("Ry")
    check("R recreates it", t.idle() and t.shows("recreated containers"))
    t.keys("Hy")
    check("H checks the host", t.idle() and t.shows("problem(s),", "any other key closes"))
    t.keys("q")
    t.gone("any other key closes")
    t.keys("Tpy")
    check("p removes old images", t.idle() and t.shows("image(s) removed"))
    t.keys("la")
    check("l and a ask for a domain", t.shows("add a domain"))
    t.keys("new.org\r")
    check("... which is added", t.idle() and "\nnew.org\n" in domains(), domains())
    lists("new.org")
    t.keys("\x1b[F-y")
    check("- removes the selected one", t.idle() and "new.org" not in domains(), domains())
    t.keys("Da")
    t.shows("Type the name")
    t.keys("\r")
    check("D removes the instance", t.idle() and not (cfg / "instances/a").exists())
    check("... and the workspace stays", t.shows("No instances yet") and (r / "ws").is_dir())
    t.keys("qy")
    check("q quits", t.ends() == 0, t.out)
    check("... and restores the terminal", b"\x1b[?1049l" in t.out and b"\x1b[?1000l" in t.out, t.out)

    t = Tui(env)
    check("plain paddock opens the TUI", t.shows("No instances yet"))
    t.keys("n")
    check("n asks for a new instance", t.shows("< sh >"))
    t.keys("\x7f" * 40 + "new\r" + "\x7f" * 200 + "~/new ws\rb.org\r\r\r")
    check("... and shows what it does", t.shows("yes, create it"))
    t.keys("y")
    check("... and creates it", t.idle() and (cfg / "instances/new/workspace").read_text() == f"{r}/home/new ws\n")
    check("... and lists it", lists("~/new ws"))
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
    F6, F7, F8 = "\x1b[17~", "\x1b[18~", "\x1b[19~"
    t = Tui(env, "tui", columns=200)

    socket = None

    def tmux(*args):
        p = subprocess.run(["tmux", *(socket or ["-S", f"{r}/run/paddock-{t.pid}"]), *args], env=env, capture_output=True, text=True)
        return p.stdout.strip()

    def panes(want):
        """Waits for the panes: agent or host, with * if it is the active one."""
        form = "#{?@paddock_agent,agent,host}#{?pane_active,*,}#{?window_zoomed_flag, zoomed,}"
        now = lambda: tmux("list-panes", "-F", form).splitlines()
        return t.until(lambda: now() == want)

    def attach(keys="\ry"):
        t.shows("a     created")
        t.keys(keys)
        return t.prints("ready")

    def back():
        return t.shows("a     created") and tmux("list-sessions") == ""

    def enter_host():
        t.keys(F6)
        return panes(["agent", "host*"])

    def enter_agent():
        t.keys(F6)
        return panes(["agent*", "host"])

    def host_sleeps():
        """Runs a command in the host's shell that does not end."""
        t.keys("sh -c 'echo up-$((40+2)); exec sleep infinity'\n")
        t.prints("up-42")

    check("a wide terminal is split", attach() and panes(["agent*", "host"]), t.out)
    check("... and says which pane is the host", t.prints("host: a"), t.out)
    check("... and which the agent", t.prints("paddock container: a"), t.out)
    left = lambda: tmux("display-message", "-p", "#{T:status-left}")
    check("the status line names the active pane", "active: paddock container: a" in left(), left())
    t.keys("hello\n")
    check("the agent has the keys", t.prints("<hello>"), t.out)
    tmux("set-buffer", "secret")
    t.keys("clip\n")
    check("the agent cannot read the clipboard", t.prints("answer: $'\\E[0'."), t.out)
    check("... nor ask the terminal for it", not re.search(rb"\]52;[a-z]*;\?", t.out), t.out)
    if tmux("show", "-sqv", "get-clipboard"):
        check("... but set it", re.search(rb"\]52;[a-z]*;aGVsbG8=", t.out), t.out)
    check("F6 goes to the host", enter_host())
    check("... and the status line says so", "active: host: a" in left(), left())
    # As the agent can with OSC 52. By the middle button and F12 ]. The host's shell
    # would run what was pasted before the next command.
    tmux("set-buffer", f"touch {r}/pasted\n")
    t.keys("\x1b[<1;150;10M\x1b[<1;150;10m\n" "\x1b[24~]\n" "pwd; echo host-$((40+2))\n")
    check("... which runs commands", t.prints("host-42"))
    check("... in the workspace", str(r / "ws") in t.out.decode(), t.out)
    check("tmux's buffer cannot be pasted there", not (r / "pasted").exists(), t.out)
    # Nor from the menu of the right button.
    bound = [k for k in tmux("list-keys").splitlines() if "paste-buffer" in k or "MouseDown3Pane" in k]
    check("... by no other key", not bound, bound)
    # Others would go to the host without a check of the workspace.
    prefix = [k.split()[3] for k in tmux("list-keys", "-T", "prefix").splitlines()]
    check("F12 has only the keys to scroll", sorted(prefix) == ["F12", "PPage", "["], prefix)
    menus = [k for k in tmux("list-keys", "-T", "root").splitlines() if "MouseDown3" in k]
    check("... and the status line no menu", not menus, menus)
    t.resize(100)
    check("a narrow terminal shows one pane", panes(["agent zoomed", "host* zoomed"]), t.out)
    t.keys(F6)
    check("... and F6 the other one", panes(["agent* zoomed", "host zoomed"]), t.out)
    t.resize(200)
    check("a wide one shows both again", panes(["agent*", "host"]), t.out)
    t.keys(F7)
    check("F7 shows one pane", panes(["agent* zoomed", "host zoomed"]), t.out)
    t.keys(F7)
    check("... and both again", panes(["agent*", "host"]), t.out)
    enter_host()
    t.keys("exit\n")
    check("the agent stays without the host's shell", panes(["agent*"]), t.out)
    t.keys(F6)
    check("... and F6 opens a new one", panes(["agent", "host*"]), t.out)
    enter_agent()
    t.keys("quit\n")
    check("the end of the agent is shown", t.prints("ended with exit status 3. Press Enter"), t.out)
    check("... after the instance was stopped", "stop -t 5 pd-a-agent" in calls(), calls()[-300:])
    t.keys("\n")
    check("Enter returns to the TUI", back(), t.out)
    check("no program in the workspace was run", not list(r.glob("planted-*")), list(r.glob("planted-*")))

    attach()
    panes(["agent*", "host"])
    enter_host()
    host_sleeps()
    enter_agent()
    t.keys("quit\n")
    t.prints("Press Enter")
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
    enter_host()
    t.keys("exit\n")
    panes(["agent*"])
    t.resize(100)
    t.until(lambda: tmux("display", "-p", "#{window_width}") == "100")
    t.resize(200)
    t.until(lambda: tmux("display", "-p", "#{window_width}") == "200")
    t.keys("wide\n")  # tmux looks at keys after it has handled the new size
    check("... and not again after it was left", t.prints("<wide>") and panes(["agent*"]))
    t.keys("quit\n")
    t.prints("Press Enter")
    t.keys("\n")
    check("... and Enter returns", back(), t.out)

    def f8(answer):
        t.keys(F8)
        asked = t.prints("Close the session? (y/n)")
        t.keys(answer)
        return asked

    attach()
    panes(["agent*", "host"])
    check("F8 asks", f8("n"), t.out)
    t.keys("still\n")
    check("... and no goes on", t.prints("<still>") and panes(["agent*", "host"]), t.out)
    n = calls().count("stop -t 5 pd-a-agent")
    f8("y")
    check("... and yes returns without Enter", back(), t.out)
    check("... after the instance was stopped", calls().count("stop -t 5 pd-a-agent") == n + 1, calls()[-300:])
    attach()
    panes(["agent*", "host"])
    t.keys("quit\n")
    t.prints("Press Enter")
    f8("y")
    check("F8 also returns after the agent ended", back(), t.out)
    attach()
    panes(["agent*", "host"])
    enter_host()
    host_sleeps()
    f8("y")
    check("F8 keeps a command in the host's shell", panes(["host*"]), t.out)
    f8("y")
    check("... until it is pressed again", back(), t.out)

    (r / "ws/.git/objects/info").mkdir(parents=True)
    (r / "ws/.git/HEAD").write_text("ref: refs/heads/main\n")
    (r / "ws/.git/refs/replace").mkdir(parents=True)
    (r / "ws/.git/refs/replace" / ("0" * 40)).write_text("1" * 40 + "\n")
    t.shows("a     created")
    t.keys("\ry")
    check("warnings come before the host's shell", t.prints("in this workspace anyway?"), t.out)
    panes(["agent*", "host"])
    enter_host()
    t.keys("\n")
    check("... and no closes its pane", panes(["agent*"]), t.out)
    t.keys(F6)
    check("... F6 asks again", t.prints("anyway?") and panes(["agent", "host*"]), t.out)
    t.keys("y\n")
    t.keys("echo yes-$((40+2))\n")
    check("... and yes opens it", t.prints("yes-42"), t.out)
    # Changes of the agent while the shell is open.
    enter_agent()
    enter_host()
    t.keys("echo same-$((40+2))\n")
    check("warnings that were accepted do not come again", t.prints("same-42"), t.out)
    enter_agent()
    nested = r / "ws/$sub"  # tmux 3.4 prints a $ in another way
    (nested / ".git").mkdir(parents=True)
    def answer(k):
        """Answers the question. It goes to a pane before it is closed, and until
        then it gets the keys. It runs in the only child of the server without a pane."""
        server = tmux("display-message", "-p", "#{pid}")
        children = Path(f"/proc/{server}/task/{server}/children").read_text().split()
        (question,) = set(children) - set(tmux("list-panes", "-F", "#{pane_pid}").split())
        ended = os.pidfd_open(int(question))
        t.keys(k)
        wait_for(ended)
        tmux("display-popup", "-C")  # if tmux has not noticed yet

    # After each answer, what a pane prints tells which one has the keys, and that
    # nothing of the question is still to be read from the terminal.
    for how, enter in ("F6", F6), ("a click", "\x1b[<0;150;10M\x1b[<0;150;10m"):
        t.keys(enter)
        check(f"new ones come with {how}", t.prints("nested git repositories") and t.prints("Go to it anyway?"))
        answer("\n")
        t.keys(f"no to {how}\n")
        check("... and no goes back to the agent", t.prints(f"<no to {how}>") and panes(["agent*", "host"]))
    t.keys(F6)
    t.prints("Go to it anyway?")
    answer("y\n")
    t.keys("echo go-$((40+2))\n")
    check("... and yes goes to the host", t.prints("go-42") and panes(["agent", "host*"]))
    enter_agent()
    enter_host()
    t.keys("echo known-$((40+2))\n")
    check("... from then on without the question", t.prints("known-42"))
    enter_agent()
    (nested / ".git/config").write_text("[core]\n\tfsmonitor = x\n")
    t.keys(F6)
    check("... unless the repository has another config", t.prints("Go to it anyway?"), t.out)
    answer("y\n")
    t.keys("echo config-$((40+2))\n")
    t.prints("config-42")
    check("... and its checksum is not shown", b"state " not in t.out, t.out)
    # The same once more, after a check without warnings.
    for old, new in (nested, r / "nested"), (r / "ws/.git", r / "git"):
        old.rename(new)
    enter_agent()
    enter_host()
    t.keys("echo clean-$((40+2))\n")
    check("... nor if there are none", t.prints("clean-42"))
    for old, new in (nested, r / "nested"), (r / "ws/.git", r / "git"):
        new.rename(old)
    enter_agent()
    t.keys(F6)
    check("... but it comes if they come back", t.prints("Go to it anyway?"))
    answer("y\n")
    t.keys("echo again-$((40+2))\n")
    t.prints("again-42")
    shutil.rmtree(nested)
    f8("y")
    check("F8 leaves the warnings to read", t.prints("Press Enter"), t.out)
    enter_agent()
    t.keys("\n")
    back()

    # The shell that opened by itself was never in the active pane until F6.
    (r / "ws/.git").rename(r / "git")
    attach()
    panes(["agent*", "host"])
    host = tmux("list-panes", "-f", "#{?@paddock_agent,0,1}", "-F", "#{pane_id}")
    enter_host()
    t.keys("echo first-$((40+2))\n")
    t.prints("first-42")
    check("the shell is marked as open, not the agent",
          tmux("list-panes", "-F", "#{pane_id} #{@paddock_open}").splitlines()[1] == f"{host} 1", tmux("list-panes", "-F", "#{pane_id} #{@paddock_open}"))
    enter_agent()
    (nested / ".git").mkdir(parents=True)
    t.keys(F6)
    check("new warnings also come for the shell that opened by itself", t.prints("Go to it anyway?"), t.out)
    answer("\n")
    t.keys("stays\n")
    check("... and no goes back to the agent", t.prints("<stays>") and panes(["agent*", "host"]))
    shutil.rmtree(nested)
    enter_host()
    t.keys("quit\n")  # only a word for the shell
    f8("y")
    back()
    (r / "git").rename(r / "ws/.git")

    attach()
    panes(["agent*", "host"])
    n = calls().count("stop -t 5 pd-a-agent")
    # The server, paddock in the agent's pane, and the TUI.
    server, pane = tmux("display-message", "-p", "-t", ":.0", "#{pid} #{pane_pid}").split()
    attached = Path(f"/proc/{pane}/task/{pane}/children").read_text().split()
    left = [os.pidfd_open(int(p)) for p in (server, *attached)]
    os.close(t.fd)
    for p in left:
        wait_for(p)
    check("closing the terminal ends the session",
          calls().count("stop -t 5 pd-a-agent") > n and tmux("list-sessions") == "", calls()[-300:])
    exit_status(t.pid)

    del env["XDG_RUNTIME_DIR"]
    for where, works in (r, True), (r / "ws", False):
        env["TMUX_TMPDIR"] = str(where)
        t = Tui(env, "tui", columns=200)
        socket = ["-L", f"paddock-{t.pid}"]
        if works:
            check("works without a runtime dir", attach() and panes(["agent*", "host"]))
            t.keys("quit\n")
        else:
            n = calls().count("\nsession\n")
            t.shows("a     created")
            t.keys("\ry")
            check("no session if the agent could reach tmux's socket",
                  t.prints("refusing to use") and calls().count("\nsession\n") == n and tmux("list-panes") == "", t.out)
        t.prints("Press Enter")
        t.keys("\n")
        t.shows("paddock instances")
        t.keys("qy")
        t.ends()

    env["TMUX_TMPDIR"] = str(r)
    (cfg / "config").write_text("split_width=\n")
    t = Tui(env, "tui", columns=200)
    check("an empty split_width turns it off", attach() and tmux("list-sessions") == "", t.out)
    t.keys("quit\n")
    t.prints("Press Enter")
    t.keys("\n")
    t.shows("paddock instances")
    (cfg / "config").unlink()
    for version, splits in ("3.2a", False), ("3.3", True):
        (r / "bin/tmux").write_text(f'#!/bin/bash\n[[ $1 != -V ]] || {{ echo "tmux {version}"; exit; }}\nexec {shutil.which("tmux")} "$@"\n')
        (r / "bin/tmux").chmod(0o755)
        t.keys("qy")
        t.ends()
        t = Tui(env, "tui", columns=200)
        socket = ["-L", f"paddock-{t.pid}"]
        check(f"tmux {version} is {'used' if splits else 'too old'}", attach() and (tmux("list-sessions") != "") == splits, t.out)
        t.keys("quit\n")
        t.prints("Press Enter")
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
        t.shows("a     created")
        if when == "it waits for Enter":
            t.keys("\ry")
            t.prints("ready")
            t.keys("quit\n")
            t.prints("Press Enter")
        os.close(t.fd)
        code = exit_status(t.pid)
        check(f"closing the terminal ends the TUI while {when}", code == 129, code)


def resized(tmp):
    """Keys that arrive together with a new size of the terminal."""
    r, stub, cfg, env = setup(tmp)
    (cfg / "config").write_text("mascot=no\n")
    t = Tui(env, "tui")
    t.shows("a     created")
    for i in range(150):
        # The second time while it still draws for the first.
        t.keys("")
        t.resize(200)
        t.until(lambda: t.out)
        t.resize(100)
        t.keys("/")
        t.shows("with:")
        t.keys("\x1b")
        t.gone("with:")
    check("no key is lost when the terminal is resized", True)
    t.keys("qy")
    check("... and q quits", t.ends() == 0, t.out)


tests = {"main": main, "split": split, "closed": closed, "resized": resized}
for name in sys.argv[1:] or tests:
    if name == "split" and not shutil.which("tmux"):
        print("  SKIP the split, as tmux is not installed")
        continue
    with tempfile.TemporaryDirectory() as tmp:
        try:
            tests[name](tmp)
        except Stuck:
            # The line in the traceback tells what was waited for.
            failed += 1
            tui = next((f.f_locals["t"] for f, _ in reversed(list(traceback.walk_tb(sys.exc_info()[2]))) if "t" in f.f_locals), None)
            print(f"  FAIL {name} stopped:\n{traceback.format_exc()}")
            if tui:
                print(f"{tui.screen.frame}\noutput since the last keys: {tui.out[-3000:]}")
print(f"\n{failed} failed")
sys.exit(failed > 0)
