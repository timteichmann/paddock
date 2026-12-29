// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! The few system calls std has no safe wrapper for.

use std::ffi::CString;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

pub fn euid() -> u32 {
    // SAFETY: cannot fail and touches no memory.
    unsafe { libc::geteuid() }
}

pub fn uid_gid() -> (u32, u32) {
    // SAFETY: as above.
    unsafe { (libc::getuid(), libc::getgid()) }
}

pub fn set_umask(mask: u32) {
    // SAFETY: as above.
    unsafe { libc::umask(mask) };
}

/// True if this user may read and write `path`.
pub fn read_write_ok(path: &Path) -> bool {
    let Ok(p) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: p is a valid NUL-terminated string.
    unsafe { libc::access(p.as_ptr(), libc::R_OK | libc::W_OK) == 0 }
}

/// Waits up to `ms` milliseconds for input on stdin, or for a signal. False if
/// the terminal is gone.
pub fn wait_for_input(ms: i32) -> bool {
    let mut fd = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
    // SAFETY: fd is one valid pollfd.
    let n = unsafe { libc::poll(&mut fd, 1, ms) };
    n <= 0 || fd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) == 0
}

/// Points stdin, stdout and stderr at /dev/null.
pub fn detach_stdio() {
    if let Ok(null) = File::options().read(true).write(true).open("/dev/null") {
        for fd in 0..3 {
            // SAFETY: both are open file descriptors of this process.
            unsafe { libc::dup2(null.as_raw_fd(), fd) };
        }
    }
}

/// True if signal `sig` is ignored, e.g. SIGHUP under nohup.
pub fn is_ignored(sig: i32) -> bool {
    // SAFETY: with a null new action, sigaction only fills `old`.
    unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        libc::sigaction(sig, std::ptr::null(), &mut old) == 0 && old.sa_sigaction == libc::SIG_IGN
    }
}

/// Takes back the handler of signal `sig`.
pub fn reset_signal(sig: i32) {
    // SAFETY: SIG_DFL installs no handler.
    unsafe { libc::signal(sig, libc::SIG_DFL) };
}

/// Ignores signal `sig`, also in commands started from now on.
pub fn ignore_signal(sig: i32) {
    // SAFETY: SIG_IGN installs no handler.
    unsafe { libc::signal(sig, libc::SIG_IGN) };
}
