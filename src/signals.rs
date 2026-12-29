// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! Signals that must not end paddock before it has cleaned up.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

use crate::sys;
use crate::ui::{Fail, Res};

const ENDING: [i32; 3] = [libc::SIGHUP, libc::SIGINT, libc::SIGTERM];

static PENDING: LazyLock<Arc<AtomicUsize>> = LazyLock::new(Default::default);

/// From now on, only records SIGHUP, SIGINT and SIGTERM (unless they are
/// ignored, e.g. by nohup), and returns those it records. The podman
/// functions then fail after such a signal, so that the caller cleans up.
pub fn defer() -> Vec<i32> {
    let mut on = Vec::new();
    for s in ENDING {
        if !sys::is_ignored(s)
            && signal_hook::flag::register_usize(s, PENDING.clone(), s as usize).is_ok()
        {
            on.push(s);
        }
    }
    on
}

/// The last deferred signal, if any arrived.
pub fn pending() -> Option<i32> {
    match PENDING.load(Ordering::SeqCst) {
        0 => None,
        s => Some(s as i32),
    }
}

/// Fails if a deferred signal arrived.
pub fn check() -> Res<()> {
    pending().map_or(Ok(()), |s| Err(Fail::silent(128 + s)))
}

/// Forgets a Ctrl-C that was meant for a program such as an editor.
pub fn forget_interrupt() {
    let _ = PENDING.compare_exchange(libc::SIGINT as usize, 0, Ordering::SeqCst, Ordering::SeqCst);
}

/// For cleaning up: neither paddock nor the commands it starts are interrupted.
pub fn ignore() {
    for s in ENDING {
        sys::ignore_signal(s);
    }
    PENDING.store(0, Ordering::SeqCst);
}
