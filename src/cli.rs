// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! Command line.

use std::ffi::OsString;
use std::fs;
use std::io::{IsTerminal, stdin, stdout};
use std::path::PathBuf;
use std::process::Command;

use crate::config::{Ctx, Instance};
use crate::domains::covering;
use crate::fsutil::{TempDir, find_program, remove_all};
use crate::instance::CreateOptions;
use crate::podman::{self, LABEL};
use crate::proxy::Source;
use crate::ui::{Context, Fail, Res, confirm, err_line, have_tty, open_tty, out_bytes, warn_str};
use crate::validate::{
    Item, check_package, check_setting_name, is_name, normalize_domain, parse_list,
};
use crate::{doctor, purge, signals, sys};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Runs paddock with the arguments after the program name; returns its exit
/// status.
pub fn main(args: Vec<OsString>) -> i32 {
    run(args).unwrap_or_else(|e| {
        e.report();
        e.code
    })
}

fn text(a: &OsString) -> String {
    a.to_string_lossy().into_owned()
}

fn run(mut args: Vec<OsString>) -> Res<i32> {
    let cmd = if !args.is_empty() {
        text(&args.remove(0))
    } else if cfg!(feature = "tui") && stdin().is_terminal() && stdout().is_terminal() {
        "tui".into()
    } else {
        "help".into()
    };
    let words: Vec<String> = args.iter().map(text).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match cmd.as_str() {
        "help" | "-h" | "--help" => {
            out_bytes(usage(&Ctx::locate()?).as_bytes());
            return Ok(0);
        }
        "version" | "--version" => {
            out!("paddock {VERSION}");
            return Ok(0);
        }
        "doctor" => {
            no_args(&words, "usage: paddock doctor")?;
            return doctor::doctor().map(|()| 0);
        }
        // For shell completion: no podman, no config dir created, no errors.
        "__complete-tools" | "__complete-settings" => {
            let ctx = Ctx::locate()?;
            let found = match words.first() {
                _ if ctx.data_dir.is_none() => Vec::new(),
                _ if cmd == "__complete-tools" => ctx.list_tools(),
                Some(tool) if is_name(tool) => ctx.list_settings(tool),
                _ => Vec::new(),
            };
            found.iter().for_each(|f| out!("{f}"));
            return Ok(0);
        }
        _ => {}
    }
    if sys::euid() == 0 {
        die!("run paddock as a normal user, not root");
    }
    let mut ctx = Ctx::locate()?;
    // Before init: works without a data dir and must not recreate the config
    // dir it is about to delete.
    if cmd == "purge" {
        return cmd_purge(&ctx, &words).map(|()| 0);
    }
    if find_program("podman").is_none() {
        die!("'podman' is required but not installed");
    }
    ctx.init()?;
    if cmd == "tui" {
        no_args(&words, "usage: paddock tui")?;
        #[cfg(feature = "tui")]
        return crate::tui::run(ctx).map(|()| 0);
        #[cfg(not(feature = "tui"))]
        die!("this paddock was built without the TUI (cargo feature 'tui')");
    }
    let ctx = &ctx;
    match cmd.as_str() {
        "create" => cmd_create(ctx, args)?,
        "start" => cmd_start(ctx, &words)?,
        "attach" => return cmd_attach(ctx, args),
        "shell" => {
            return ctx
                .existing_instance(one(&words, "usage: paddock shell <name>")?)?
                .run_session(&["bash".into()]);
        }
        "stop" => cmd_stop(ctx, &words)?,
        "check" => return cmd_check(ctx, &words),
        "rm" => cmd_rm(ctx, &words)?,
        "recreate" => cmd_recreate(ctx, &words)?,
        "list" | "ls" => cmd_list(ctx, &words)?,
        "domains" => cmd_domains(ctx, &words)?,
        "packages" => cmd_packages(ctx, &words)?,
        "settings" => cmd_settings(ctx, &words)?,
        "logs" => cmd_logs(ctx, &words)?,
        "build" => cmd_build(ctx, &words)?,
        "prune" => {
            no_args(&words, "usage: paddock prune")?;
            ctx.prune()?;
        }
        "tools" => cmd_tools(ctx, &words)?,
        _ => {
            err_line(usage(ctx).trim_end());
            die!("unknown command '{cmd}'");
        }
    }
    Ok(0)
}

// --------------------------------------------------------------- arguments --

fn no_args(args: &[&str], usage: &str) -> Res<()> {
    if args.is_empty() { Ok(()) } else { Err(Fail::new(usage)) }
}

fn one<'a>(args: &[&'a str], usage: &str) -> Res<&'a str> {
    match args {
        [a] => Ok(a),
        _ => Err(Fail::new(usage)),
    }
}

/// Sets `slot` to a positional argument, or fails if it is taken.
fn set_once(slot: &mut Option<String>, arg: &str) -> Res<()> {
    if slot.is_some() {
        die!("unexpected argument '{arg}'");
    }
    *slot = Some(arg.into());
    Ok(())
}

/// Value of option `name` if `arg` is `name VALUE` or `name=VALUE`.
fn value<'a>(
    arg: &str,
    name: &str,
    rest: &mut impl Iterator<Item = &'a str>,
) -> Res<Option<String>> {
    if arg == name {
        let Some(v) = rest.next() else { die!("{name} needs a value") };
        return Ok(Some(v.into()));
    }
    Ok(arg.strip_prefix(name).and_then(|r| r.strip_prefix('=')).map(Into::into))
}

/// Entries of a comma-separated option value.
fn csv(v: &str) -> Vec<String> {
    v.split(',')
        .map(|p| p.chars().filter(|c| !c.is_ascii_whitespace() && *c != '\x0b').collect::<String>())
        .filter(|p| !p.is_empty())
        .collect()
}

/// Parses `<name> | --all`; None stands for all.
fn name_or_all(args: &[&str], usage: &str) -> Res<Option<String>> {
    let (mut name, mut all) = (None, false);
    for a in args {
        match *a {
            "-a" | "--all" => all = true,
            o if o.starts_with('-') => die!("unknown option '{o}'"),
            n => set_once(&mut name, n)?,
        }
    }
    if name.is_some() == all { Err(Fail::new(usage)) } else { Ok(name) }
}

// ---------------------------------------------------------------- commands --

fn cmd_create(ctx: &Ctx, args: Vec<OsString>) -> Res<()> {
    let words: Vec<String> = args.iter().map(text).collect();
    let mut it = words.iter().map(String::as_str).enumerate();
    let mut positional = Vec::new();
    let (mut domains, mut packages, mut settings) = (String::new(), String::new(), String::new());
    while let Some((i, a)) = it.next() {
        let mut rest = it.by_ref().map(|(_, a)| a);
        if a == "--no-agents-md" {
            warn!(
                "--no-agents-md is no longer needed: paddock does not write AGENTS.md into workspaces"
            );
        } else if let Some(v) = value(a, "--domains", &mut rest)? {
            domains = v;
        } else if let Some(v) = value(a, "--packages", &mut rest)? {
            packages = v;
        } else if let Some(v) = value(a, "--settings", &mut rest)? {
            settings = v;
        } else if a.starts_with('-') {
            die!("unknown option '{a}'");
        } else if positional.len() < 3 {
            positional.push(i);
        } else {
            die!("unexpected argument '{a}'");
        }
    }
    let [tool, name, path] = positional[..] else {
        die!(
            "usage: paddock create <tool> <name> <path> [--domains d1,d2,...] [--packages p1,p2,...] [--settings s1,s2,...]"
        )
    };
    if [tool, name, path].iter().any(|i| words[*i].is_empty()) {
        die!("tool, name and path must not be empty");
    }
    let packages = csv(&packages);
    packages.iter().try_for_each(|p| check_package(p))?;
    ctx.create(&CreateOptions {
        tool: words[tool].clone(),
        name: words[name].clone(),
        path: PathBuf::from(&args[path]),
        domains: csv(&domains).iter().map(|d| normalize_domain(d)).collect::<Res<_>>()?,
        packages,
        settings: csv(&settings),
    })
}

fn cmd_start(ctx: &Ctx, args: &[&str]) -> Res<()> {
    let inst = ctx.existing_instance(one(args, "usage: paddock start <name>")?)?;
    // Under the session lock, so that a session ending meanwhile does not stop
    // the instance again.
    let _lock = inst.session_lock()?;
    inst.start()?;
    inst.keep_running()?;
    info!("instance '{}' is running", inst.name);
    Ok(())
}

fn cmd_stop(ctx: &Ctx, args: &[&str]) -> Res<()> {
    if let Some(name) = name_or_all(args, "usage: paddock stop <name> | --all")? {
        ctx.existing_instance(&name)?.stop()?;
        info!("instance '{name}' stopped");
        return Ok(());
    }
    let mut failed = 0;
    for n in purge::all_instance_names(ctx) {
        let inst = ctx.instance(&n)?;
        if !podman::is_running(&inst.agent()) && !podman::is_running(&inst.proxy()) {
            continue;
        }
        match inst.stop() {
            Ok(()) => info!("instance '{n}' stopped"),
            Err(e) => {
                e.report();
                warn!("stopping '{n}' or checking its workspace failed");
                failed += 1;
            }
        }
    }
    if failed > 0 {
        die!("{failed} instance(s) with errors");
    }
    Ok(())
}

fn cmd_recreate(ctx: &Ctx, args: &[&str]) -> Res<()> {
    let (mut names, mut all) = (Vec::new(), false);
    for a in args {
        match *a {
            "-a" | "--all" => all = true,
            o if o.starts_with('-') => die!("unknown option '{o}'"),
            n if names.iter().any(|x| x == n) => {}
            n => names.push(n.to_string()),
        }
    }
    if names.is_empty() != all {
        die!("usage: paddock recreate <name>... | --all");
    }
    // Before anything is recreated.
    for n in &names {
        ctx.existing_instance(n)?;
    }
    if let [name] = &names[..] {
        return ctx.existing_instance(name)?.recreate();
    }
    if all {
        // Only configured instances: leftovers without config cannot be recreated.
        names = ctx.configured_instances();
    }
    let mut failed = 0;
    for n in names {
        if let Err(e) = ctx.existing_instance(&n)?.recreate() {
            e.report();
            warn!("could not recreate '{n}'");
            failed += 1;
        }
    }
    if failed > 0 {
        die!("{failed} instance(s) not recreated");
    }
    Ok(())
}

/// The warnings of start/stop, on demand: run it before git or the tool on
/// the host while the agent may have changed the workspace. With --state, for the TUI's
/// host shell, a last line tells whether anything the warnings are about has changed.
fn cmd_check(ctx: &Ctx, args: &[&str]) -> Res<i32> {
    let (args, with_state) = match args {
        [rest @ .., "--state"] => (rest, true),
        _ => (args, false),
    };
    let inst = ctx.existing_instance(one(args, "usage: paddock check <name>")?)?;
    let ws = inst.verify_workspace()?;
    // Before the warnings: what changes meanwhile then shows as a change the next time.
    let state = if with_state { Some(inst.workspace_state(&ws)?) } else { None };
    let mut clean = true;
    inst.workspace_warnings(&ws, &mut |w| {
        clean = false;
        warn_str(&w);
    })?;
    if !clean {
        state.iter().for_each(|s| info!("state {s}"));
        return Ok(1);
    }
    info!("no problems found in {}", ws.display());
    Ok(0)
}

fn cmd_attach(ctx: &Ctx, args: Vec<OsString>) -> Res<i32> {
    let (mut name, mut yolo) = (None, false);
    let mut args = args.into_iter();
    for a in args.by_ref() {
        match text(&a).as_str() {
            "--yolo" => yolo = true,
            "--" => break,
            o if o.starts_with('-') => die!("unknown option '{o}' (pass tool arguments after --)"),
            n => set_once(&mut name, n)?,
        }
    }
    let Some(name) = name else { die!("usage: paddock attach <name> [--yolo] [-- tool args]") };
    let inst = ctx.existing_instance(&name)?;
    let tool = inst.load_tool()?;
    let mut command = vec![OsString::from(&tool.command)];
    if yolo {
        if tool.yolo_args.is_empty() {
            die!("tool '{}' has no --yolo mode (yolo_args is empty)", tool.name);
        }
        let ws = inst.recorded_workspace().unwrap_or_default();
        err_line(&format!(
            "\x1b[1;31mWARNING:\x1b[0m --yolo runs {} with {}.\nIt will run commands and edit files in {} without asking.",
            tool.command,
            tool.yolo_args,
            ws.display()
        ));
        command.extend(tool.yolo_args.split_ascii_whitespace().map(OsString::from));
    }
    command.extend(args);
    inst.run_session(&command)
}

fn cmd_rm(ctx: &Ctx, args: &[&str]) -> Res<()> {
    let (mut name, mut force) = (None, false);
    for a in args {
        match *a {
            "-f" | "--force" => force = true,
            o if o.starts_with('-') => die!("unknown option '{o}'"),
            n => set_once(&mut name, n)?,
        }
    }
    let Some(name) = name else { die!("usage: paddock rm <name> [--force]") };
    let inst = ctx.instance(&name)?;
    let filter = format!("label={LABEL}={name}");
    if !inst.dir.is_dir()
        && podman::lines(&["ps", "-a", "-q", "--filter", &filter]).is_empty()
        && podman::lines(&["network", "ls", "-q", "--filter", &filter]).is_empty()
    {
        die!("no such instance '{name}'");
    }
    let ws = inst.recorded_workspace().map_or("(unknown)".into(), |w| w.display().to_string());
    if !force
        && !confirm(&format!(
            "Remove instance '{name}' (containers, networks, home volume incl. login, config)? Workspace {ws} is kept."
        ))?
    {
        die!("aborted");
    }
    inst.remove_podman_objects()?;
    remove_all(&inst.dir)?;
    info!("removed instance '{name}' (workspace {ws} untouched)");
    Ok(())
}

fn cmd_list(ctx: &Ctx, args: &[&str]) -> Res<()> {
    no_args(args, "usage: paddock list")?;
    out!("{:<32} {:<10} {:<10} {:<7} {:<5} WORKSPACE", "NAME", "STATE", "TOOL", "DOMAINS", "PKGS");
    for name in ctx.configured_instances() {
        let inst = ctx.instance(&name)?;
        let state = podman::container_state;
        let s = inst.summary(&state(&inst.agent()), &state(&inst.proxy()));
        out!(
            "{name:<32} {:<10} {:<10} {:<7} {:<5} {}",
            s.state,
            s.tool,
            s.domains,
            s.packages,
            s.workspace
        );
    }
    Ok(())
}

/// Lets the user edit `start` until it parses as a list of `item`; `plural`
/// names the list in messages.
fn edit_list(item: Item, start: &[u8], plural: &str) -> Res<Vec<String>> {
    signals::defer();
    let tmp = TempDir::new()?;
    let file = tmp.0.join("list.txt");
    fs::write(&file, start).context(|| format!("cannot write {}", file.display()))?;
    let var = |n| std::env::var(n).ok().filter(|v| !v.trim().is_empty());
    let editor = var("EDITOR").or_else(|| var("VISUAL")).unwrap_or("vi".into());
    let mut editor = editor.split_whitespace();
    let program = editor.next().unwrap_or("vi");
    let editor: Vec<&str> = editor.collect();
    loop {
        let mut c = Command::new(program);
        c.args(&editor).arg(&file).stdin(open_tty()?).stdout(open_tty()?);
        if !c.status().is_ok_and(|s| s.success()) {
            die!("editor failed");
        }
        signals::forget_interrupt();
        signals::check()?;
        let text = fs::read(&file).context(|| format!("cannot read {}", file.display()))?;
        match parse_list(&text, &file.display().to_string(), item) {
            (list, None) => return Ok(list),
            (_, Some(e)) => e.report(),
        }
        if !confirm(&format!("Invalid {plural}. Edit again?"))? {
            die!("aborted; {plural} unchanged");
        }
    }
}

fn cmd_domains(ctx: &Ctx, args: &[&str]) -> Res<()> {
    let [name, sub, rest @ ..] = args else {
        die!("usage: paddock domains <name> list|add|rm|edit [domain...]")
    };
    let inst = ctx.existing_instance(name)?;
    match *sub {
        "list" => {
            no_args(rest, "usage: paddock domains <name> list")?;
            for src in Source::ALL {
                let mut l = inst.domains_from(src)?;
                l.sort();
                l.dedup();
                l.iter().for_each(|d| out!("{:<9} {d}", src.name()));
            }
            return Ok(());
        }
        "add" | "rm" => {
            if rest.is_empty() {
                die!("usage: paddock domains <name> {sub} <domain>...");
            }
            let given: Vec<String> =
                rest.iter().map(|d| normalize_domain(d)).collect::<Res<_>>()?;
            let mut list = inst.domains()?;
            if *sub == "add" {
                list.extend(given);
                inst.write_list(Item::Domain, &list)?;
            } else {
                remove_entries(&mut list, &given, |d| {
                    warn!("{d} is not in the instance allowlist");
                });
                inst.write_list(Item::Domain, &list)?;
                still_allowed_warnings(&inst, &given)?;
            }
        }
        "edit" => {
            no_args(rest, "usage: paddock domains <name> edit")?;
            if !have_tty() {
                die!("domains edit needs a terminal; use 'domains {name} add|rm' instead");
            }
            let start = fs::read(inst.file(Item::Domain)).unwrap_or_default();
            let list = edit_list(Item::Domain, &start, "allowlist")?;
            inst.write_list(Item::Domain, &list)?;
        }
        _ => die!("unknown domains subcommand '{sub}' (list|add|rm|edit)"),
    }
    inst.reload_proxy()
}

/// Another entry, maybe a wildcard, can still allow a removed domain.
fn still_allowed_warnings(inst: &Instance, removed: &[String]) -> Res<()> {
    let config = inst.ctx.config_dir.display();
    let tool = inst.tool_name()?;
    for d in removed {
        for src in Source::ALL {
            let entries = inst.domains_from(src)?;
            let Some(by) = covering(&entries, d) else {
                continue;
            };
            match src {
                Source::Base => warn!(
                    "{d} is still allowed by {by}, for all instances (domains.txt); override {config}/domains.txt to remove it"
                ),
                Source::Tool => warn!(
                    "{d} is still allowed by {by}, for all {tool} instances; override {config}/tools/{tool}/domains.txt to remove it"
                ),
                Source::Instance => {
                    warn!("{d} is still allowed by {by} in the instance allowlist");
                }
            }
        }
    }
    Ok(())
}

/// Removes `given` from `list`; calls `absent` for those not in it.
fn remove_entries(list: &mut Vec<String>, given: &[String], absent: impl Fn(&str)) {
    given.iter().filter(|g| !list.contains(g)).for_each(|g| absent(g));
    list.retain(|e| !given.contains(e));
}

fn saved_info(inst: &Instance, what: &str) {
    if podman::exists("container", &inst.agent()) {
        info!(
            "{what} of '{0}' saved; run 'paddock recreate {0}' to use them (ends sessions in the instance; home volume and workspace are kept)",
            inst.name
        );
    }
}

/// Builds the image for a new package list, then saves the list. A failed
/// build (e.g. an unknown package) leaves the list unchanged.
fn set_packages(inst: &Instance, mut new: Vec<String>) -> Res<()> {
    let name = &inst.name;
    new.sort();
    new.dedup();
    if new == inst.packages()? {
        info!("packages of '{name}' unchanged");
        return Ok(());
    }
    inst.ctx.require_images(&inst.load_tool()?.name)?;
    signals::defer();
    if !inst.build_image(&new)? {
        die!("could not build the image for '{name}' (unknown package?); package list unchanged");
    }
    inst.write_list(Item::Package, &new)?;
    saved_info(inst, "packages");
    Ok(())
}

fn cmd_packages(ctx: &Ctx, args: &[&str]) -> Res<()> {
    let [name, sub, rest @ ..] = args else {
        die!("usage: paddock packages <name> list|add|rm|edit [package...]")
    };
    let inst = ctx.existing_instance(name)?;
    match *sub {
        "list" => {
            no_args(rest, "usage: paddock packages <name> list")?;
            inst.packages()?.iter().for_each(|p| out!("{p}"));
            Ok(())
        }
        "add" | "rm" => {
            if rest.is_empty() {
                die!("usage: paddock packages <name> {sub} <package>...");
            }
            rest.iter().try_for_each(|p| check_package(p))?;
            let given: Vec<String> = rest.iter().map(|p| p.to_string()).collect();
            let mut list = inst.packages()?;
            if *sub == "add" {
                list.extend(given);
            } else {
                remove_entries(&mut list, &given, |p| {
                    warn!("{p} is not in the package list of '{name}'");
                });
            }
            set_packages(&inst, list)
        }
        "edit" => {
            no_args(rest, "usage: paddock packages <name> edit")?;
            if !have_tty() {
                die!("packages edit needs a terminal; use 'packages {name} add|rm' instead");
            }
            let start = fs::read(inst.file(Item::Package))
                .unwrap_or_else(|_| inst.list_header(Item::Package).into_bytes());
            set_packages(&inst, edit_list(Item::Package, &start, "package list")?)
        }
        _ => die!("unknown packages subcommand '{sub}' (list|add|rm|edit)"),
    }
}

fn cmd_settings(ctx: &Ctx, args: &[&str]) -> Res<()> {
    let [name, sub, rest @ ..] = args else {
        die!("usage: paddock settings <name> list|on|off [setting...]")
    };
    let inst = ctx.existing_instance(name)?;
    let tool = inst.tool_name()?;
    let cur = inst.settings()?;
    match *sub {
        "list" => {
            no_args(rest, "usage: paddock settings <name> list")?;
            let mut all = ctx.list_settings(&tool);
            all.extend(cur.iter().cloned());
            all.sort();
            all.dedup();
            for s in all {
                let state = if cur.contains(&s) { "on" } else { "off" };
                out!("{s:<20} {state:<4} {}", ctx.setting_description(&tool, &s));
            }
        }
        "on" | "off" => {
            if rest.is_empty() {
                die!("usage: paddock settings <name> {sub} <setting>...");
            }
            for s in rest {
                // off also removes settings the tool no longer offers.
                if *sub == "on" { ctx.require_setting(&tool, s)? } else { check_setting_name(s)? }
            }
            let given: Vec<String> = rest.iter().map(|s| s.to_string()).collect();
            let mut new = cur.clone();
            if *sub == "on" {
                new.extend(given);
                new.sort();
                new.dedup();
            } else {
                remove_entries(&mut new, &given, |s| warn!("{s} is not on for '{name}'"));
            }
            if new == cur {
                info!("settings of '{name}' unchanged");
                return Ok(());
            }
            inst.write_list(Item::Setting, &new)?;
            saved_info(&inst, "settings");
        }
        _ => die!("unknown settings subcommand '{sub}' (list|on|off)"),
    }
    Ok(())
}

fn cmd_logs(ctx: &Ctx, args: &[&str]) -> Res<()> {
    let (mut name, mut follow, mut raw, mut tail) = (None, false, false, None);
    let mut it = args.iter().copied();
    while let Some(a) = it.next() {
        match a {
            "-f" | "--follow" => follow = true,
            "--raw" => raw = true,
            _ => {
                if a == "-n" {
                    tail = value(a, "-n", &mut it)?;
                } else if let Some(v) = value(a, "--tail", &mut it)? {
                    tail = Some(v);
                } else if a.starts_with('-') {
                    die!("unknown option '{a}'");
                } else {
                    set_once(&mut name, a)?;
                }
            }
        }
    }
    let Some(name) = name else { die!("usage: paddock logs <name> [-f] [-n N] [--raw]") };
    let tail = match tail.as_deref() {
        None | Some("") => None,
        Some(t) => {
            let digits =
                t.len() <= 9 && !t.starts_with('0') && t.bytes().all(|c| c.is_ascii_digit());
            let Some(n) = t.parse::<usize>().ok().filter(|_| digits) else {
                die!("-n needs a positive number, not '{t}'")
            };
            Some(n)
        }
    };
    ctx.existing_instance(&name)?.print_log(follow, raw, tail)
}

fn cmd_build(ctx: &Ctx, args: &[&str]) -> Res<()> {
    let (mut tool, mut version, mut refresh) = (None, None, false);
    let mut it = args.iter().copied();
    while let Some(a) = it.next() {
        if a == "--refresh" {
            refresh = true;
        } else if let Some(v) = value(a, "--version", &mut it)? {
            version = Some(v).filter(|v| !v.is_empty());
        } else if a.starts_with('-') {
            die!("unknown option '{a}'");
        } else {
            set_once(&mut tool, a)?;
        }
    }
    let Some(tool) = tool else {
        die!(
            "usage: paddock build <tool> [--version X] [--refresh] (tools: {})",
            ctx.list_tools().join(" ")
        )
    };
    ctx.build(&tool, version, refresh)
}

fn cmd_tools(ctx: &Ctx, args: &[&str]) -> Res<()> {
    no_args(args, "usage: paddock tools")?;
    out!("{:<12} {:<12} DEFINITION", "TOOL", "IMAGE");
    for t in ctx.list_tools() {
        let version = ctx.tool_version(&t).unwrap_or("(not built)".into());
        let conf = ctx.data_file(&format!("tools/{t}/tool.conf")).unwrap_or_default();
        out!("{t:<12} {version:<12} {}", conf.parent().unwrap_or(&conf).display());
    }
    Ok(())
}

fn cmd_purge(ctx: &Ctx, args: &[&str]) -> Res<()> {
    let (mut force, mut keep_images) = (false, false);
    for a in args {
        match *a {
            "-f" | "--force" => force = true,
            "--keep-images" => keep_images = true,
            _ => die!("usage: paddock purge [--force] [--keep-images]"),
        }
    }
    purge::purge(ctx, force, keep_images)
}

fn usage(ctx: &Ctx) -> String {
    // install.sh --uninstall recognizes the program by the text of the first line.
    let (tools, data) = match &ctx.data_dir {
        Some(d) => (ctx.list_tools().join(" "), d.display().to_string()),
        None => (String::new(), "(not found)".into()),
    };
    format!(
        "paddock {VERSION} - isolated coding-agent instances on rootless Podman

Usage: paddock <command> [args]

  create <tool> <name> <path> [--domains d1,d2,...]   create an instance (not started)
         [--packages p1,p2,...]                       ... with extra pacman packages
         [--settings s1,s2,...]                       ... with tool settings on
  start <name>                                        start proxy, then agent; keeps running
  attach <name> [--yolo] [-- tool args]               run the tool in /workspace
  shell <name>                                        bash in the agent container
  stop <name> | --all                                 stop agent and proxy
  check <name>                                        check the workspace before using git on the host
  rm <name> [--force]                                 remove instance (workspace kept)
  recreate <name>... | --all                          recreate containers (e.g. after build)
  list                                                list instances
  tui                                                 instances and proxy log on one screen;
                                                      also without a command, on a terminal
  domains <name> list|add|rm|edit [domain...]         manage the instance allowlist
  packages <name> list|add|rm|edit [package...]       manage the instance's extra packages
  settings <name> list|on|off [setting...]            turn tool settings on or off (e.g. remote-control)
  logs <name> [-f] [-n N] [--raw]                     proxy log of allowed/denied requests
  build <tool> [--version X] [--refresh]              build proxy, base and tool images
  prune                                               remove old images no instance uses
  tools                                               list available tools
  doctor                                              check that this host can run paddock
  purge [--force] [--keep-images]                     remove all instances, images and config

Tools:   {tools}
Config:  {} (a file here overrides the data dir file at the same path)
Data:    {data}
Domains: example.com (exact) or .example.com (domain + subdomains).
",
        ctx.config_dir.display()
    )
}
