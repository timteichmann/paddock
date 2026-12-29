// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

fn main() {
    let args = std::env::args_os().skip(1).collect();
    std::process::exit(paddock::cli::main(args));
}
