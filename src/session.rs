// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! Interactive sessions (attach, shell) in the agent container.

use std::env;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::IsTerminal;
use std::os::unix::fs::MetadataExt;
use std::process::Stdio;
use std::sync::mpsc;
use std::thread;

use signal_hook::iterator::Signals;

use crate::config::Instance;
use crate::fsutil::random_hex;
use crate::podman;
use crate::ui::{Context, Fail, Res};
use crate::{signals, sys};

enum Event {
    Signal,
    Exit(std::io::Result<std::process::ExitStatus>),
}

/// -e arguments that pass the host terminal's TERM and COLORTERM. Without
/// them the session gets podman's default TERM=xterm and no COLORTERM, and
/// Claude Code drops to 16 colors (its orange turns red). A TERM the agent
/// image has no terminfo for is replaced by xterm-256color, since bash and
/// less misbehave with an unknown TERM.
fn term_env_args(container: &str) -> Vec<String> {
    let var = |name| {
        env::var(name).ok().filter(|v| {
            !v.is_empty() && v.bytes().all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c))
        })
    };
    let mut args = Vec::new();
    if let Some(mut term) = var("TERM").filter(|t| t != "dumb") {
        if !podman::succeeds(&["exec", container, "infocmp", "--", &term]) {
            term = "xterm-256color".into();
        }
        args.extend(["-e".into(), format!("TERM={term}")]);
    }
    if let Some(c) = var("COLORTERM") {
        args.extend(["-e".into(), format!("COLORTERM={c}")]);
    }
    args
}

/// Sends SIGHUP to every process in the agent container that runs with
/// PADDOCK_SESSION=`id`, like a terminal hangup: a tool must not keep running
/// without its terminal.
fn hangup(container: &str, id: &str) {
    let script = r#"for p in /proc/[0-9]*; do
      grep -qzx "PADDOCK_SESSION=$1" "$p/environ" 2>/dev/null && kill -HUP "${p#/proc/}" 2>/dev/null
    done; true"#;
    podman::succeeds(&["exec", container, "bash", "-c", script, "_", id]);
}

/// Processes that took a shared flock on a file with this inode number, from
/// /proc/locks: "1: FLOCK ADVISORY READ <pid> <major>:<minor>:<inode> 0 EOF".
fn shared_locks(locks: &str, inode: u64) -> Vec<u32> {
    let holder = |line: &str| {
        let f: Vec<&str> = line.split_ascii_whitespace().collect();
        let [_, "FLOCK", _, "READ", pid, file, ..] = f[..] else {
            return None;
        };
        let same = file.rsplit(':').next()?.parse() == Ok(inode);
        pid.parse().ok().filter(|_| same)
    };
    locks.lines().filter_map(holder).collect()
}

impl Instance<'_> {
    /// Opens the instance's session lock and takes it shared. attach/shell
    /// hold it while their session runs; ending a session tries to take it
    /// exclusive, which only succeeds when no other session holds it. The
    /// file is closed on exec, so podman's processes do not hold the lock.
    pub fn session_lock(&self) -> Res<File> {
        let p = self.dir.join("session.lock");
        let what = || format!("cannot lock {}", p.display());
        let f = File::options().append(true).create(true).open(&p).context(what)?;
        f.lock_shared().context(what)?;
        Ok(f)
    }

    /// Number of attach/shell sessions: each holds the session lock.
    pub fn sessions(&self) -> usize {
        let Ok(file) = fs::canonicalize(self.dir.join("session.lock")) else {
            return 0;
        };
        let Ok(inode) = fs::metadata(&file).map(|m| m.ino()) else {
            return 0;
        };
        let locks = fs::read_to_string("/proc/locks").unwrap_or_default();
        // Another file system can have the same inode number.
        let holds = |pid: &u32| {
            let fds = fs::read_dir(format!("/proc/{pid}/fd")).into_iter().flatten().flatten();
            fds.into_iter().any(|fd| fs::read_link(fd.path()).is_ok_and(|p| p == file))
        };
        shared_locks(&locks, inode).iter().filter(|p| holds(p)).count()
    }

    /// Runs `command` in the agent container as an interactive session:
    /// starts the instance if needed and, with stop_on_exit=yes, stops it
    /// again when the last session ends, unless it was started with
    /// `paddock start`. Returns the command's exit status.
    pub fn run_session(&self, command: &[OsString]) -> Res<i32> {
        let agent = self.agent();
        let lock = self.session_lock()?;
        self.start()?;
        let tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
        let id = random_hex(8)?;
        let mut args = vec!["exec", if tty { "-it" } else { "-i" }, "-w", "/workspace"];
        let term = if tty { term_env_args(&agent) } else { Vec::new() };
        args.extend(term.iter().map(String::as_str));
        let session = format!("PADDOCK_SESSION={id}");
        args.extend(["-e", &session, &agent]);
        let mut cmd = podman::command(&args);
        cmd.args(command).stdin(Stdio::inherit());

        let (tx, events) = mpsc::channel();
        let mut signals = Signals::new(signals::defer())?;
        let tx2 = tx.clone();
        thread::spawn(move || signals.forever().for_each(|_| drop(tx2.send(Event::Signal))));
        signals::check()?;
        let mut child = cmd.spawn().context(|| "cannot run podman".into())?;
        thread::spawn(move || tx.send(Event::Exit(child.wait())));
        // A signal ends the session; then wait for podman.
        let status = loop {
            match events.recv() {
                Ok(Event::Signal) => hangup(&agent, &id),
                Ok(Event::Exit(s)) => break s?,
                Err(_) => return Err(Fail::new("lost track of podman")),
            }
        };
        let mut code = podman::exit_code(status);
        let sig = signals::pending();
        signals::ignore();
        if let Some(sig) = sig {
            // Also when podman died of the signal first. After a hangup the
            // terminal is gone, and writing to it would fail.
            if sig == libc::SIGHUP {
                sys::detach_stdio();
            }
            hangup(&agent, &id);
            code = 128 + sig;
        }
        let keep = || self.keep_marker().exists();
        if self.ctx.cfg("stop_on_exit") == "yes"
            && !keep()
            && podman::is_running(&agent)
            && lock.try_lock().is_ok()
            && !keep()
        {
            self.stop()?;
            info!("instance '{}' stopped (last session ended)", self.name);
        }
        Ok(code)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn shared_locks() {
        let locks = "\
1: FLOCK  ADVISORY  READ 11 00:2d:77 0 EOF
2: FLOCK  ADVISORY  WRITE 12 00:2d:77 0 EOF
2: -> FLOCK  ADVISORY  READ 13 00:2d:77 0 EOF
3: POSIX  ADVISORY  READ 14 00:2d:77 0 EOF
4: FLOCK  ADVISORY  READ 15 00:2d:770 0 EOF
5: FLOCK  ADVISORY  READ 16 00:2d:77 0 EOF
";
        assert_eq!(super::shared_locks(locks, 77), [11, 16]);
        assert!(super::shared_locks("", 77).is_empty());
    }
}
