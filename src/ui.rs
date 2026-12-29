// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! Errors and terminal output.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};

/// Why a command failed: the message to print, if any (a failed podman call
/// has printed its own), and paddock's exit status.
#[derive(Debug)]
pub struct Fail {
    pub msg: Option<String>,
    pub code: i32,
}

pub type Res<T> = Result<T, Fail>;

impl Fail {
    pub fn new(msg: impl Into<String>) -> Self {
        Fail { msg: Some(msg.into()), code: 1 }
    }

    pub fn silent(code: i32) -> Self {
        Fail { msg: None, code }
    }

    pub fn report(&self) {
        if let Some(m) = &self.msg {
            err_line(&format!("paddock: error: {m}"));
        }
    }
}

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Self {
        Fail::new(e.to_string())
    }
}

/// Adds what was being done to an I/O error.
pub trait Context<T> {
    fn context(self, what: impl FnOnce() -> String) -> Res<T>;
}

impl<T> Context<T> for io::Result<T> {
    fn context(self, what: impl FnOnce() -> String) -> Res<T> {
        self.map_err(|e| Fail::new(format!("{}: {e}", what())))
    }
}

/// Returns an error with a formatted message from the current function.
macro_rules! die {
    ($($a:tt)*) => { return Err($crate::ui::Fail::new(format!($($a)*))) };
}

macro_rules! warn {
    ($($a:tt)*) => { $crate::ui::warn_str(&format!($($a)*)) };
}

macro_rules! info {
    ($($a:tt)*) => { $crate::ui::err_line(&format!("paddock: {}", format_args!($($a)*))) };
}

/// Prints a line on stdout.
macro_rules! out {
    ($($a:tt)*) => { $crate::ui::out_bytes(format!("{}\n", format_args!($($a)*)).as_bytes()) };
}

/// A line on stderr. Errors are ignored: a closed stderr or terminal must not
/// end a command half way.
pub fn err_line(s: &str) {
    let _ = io::stderr().write_all(format!("{s}\n").as_bytes());
}

pub fn warn_str(s: &str) {
    err_line(&format!("paddock: warning: {s}"));
}

/// Writes to stdout; ends paddock if nobody reads it any more, like SIGPIPE.
pub fn out_bytes(b: &[u8]) {
    let mut o = io::stdout().lock();
    if o.write_all(b).and_then(|()| o.flush()).is_err() {
        std::process::exit(128 + libc::SIGPIPE);
    }
}

pub fn have_tty() -> bool {
    File::open("/dev/tty").is_ok()
}

/// The controlling terminal, for reading and writing.
pub fn open_tty() -> io::Result<File> {
    OpenOptions::new().read(true).write(true).open("/dev/tty")
}

/// Asks a yes/no question on the terminal; the default is no.
pub fn confirm(question: &str) -> Res<bool> {
    let Ok(mut tty) = open_tty() else {
        die!("cannot ask for confirmation (no terminal); use --force")
    };
    write!(tty, "{question} [y/N] ")?;
    let mut reply = String::new();
    if BufReader::new(tty).read_line(&mut reply).is_err() {
        return Ok(false);
    }
    let reply = reply.trim();
    Ok(reply.eq_ignore_ascii_case("y") || reply.eq_ignore_ascii_case("yes"))
}
