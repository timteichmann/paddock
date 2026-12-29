// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! paddock - isolated coding-agent instances on rootless Podman.
//!
//! Each instance = one agent container (internal network only, no route out)
//! + one Squid proxy container (internal + external network) that enforces a
//!   per-instance domain allowlist. The agent can see exactly one host directory.
//!
//! See docs/security.md for the design; `paddock help` for usage.

#[macro_use]
pub mod ui;
pub mod cli;
pub mod config;
pub mod doctor;
pub mod domains;
pub mod fsutil;
pub mod git;
pub mod image;
pub mod instance;
pub mod podman;
pub mod protect;
pub mod proxy;
pub mod purge;
pub mod quote;
pub mod session;
pub mod signals;
pub mod state;
pub mod sys;
#[cfg(feature = "tui")]
pub mod tui;
pub mod validate;
pub mod workspace;
