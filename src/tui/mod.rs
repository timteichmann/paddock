// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! `paddock tui`: the instances and the proxy log of the selected one.
//!
//! Everything that changes something runs this program again (`paddock
//! start`, `domains add`, ...), so it behaves like the command line, and its
//! warnings do not end up in the middle of the screen.

mod app;
mod form;
mod mascot;
mod split;
mod view;
mod worker;

use std::collections::HashMap;
use std::io::{IsTerminal, stdin, stdout};
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant, SystemTime};

use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{self, KeyEventKind};
use ratatui::crossterm::execute;
use ratatui::crossterm::style::Print;
use ratatui::crossterm::terminal::{
    Clear, ClearType, EnterAlternateScreen, enable_raw_mode, size as size_of_terminal,
};
use ratatui::{DefaultTerminal, Terminal};

use crate::config::Ctx;
use crate::signals;
use crate::sys;
use crate::ui::{Fail, Res, err_line};
use app::{Action, App};
use form::Place;
use mascot::Mascot;
use worker::{Event, Follower};

/// Least time between two rings of the bell.
const BELL_PAUSE: Duration = Duration::from_secs(5);

/// A proxy log that is followed.
struct Log {
    /// Tells late events of an earlier follower.
    id: u64,
    /// State of the proxy when the follower was started.
    state: String,
    /// Runs until it is dropped.
    _follower: Option<Follower>,
    ended: bool,
}

/// The logs of all instances, by name.
#[derive(Default)]
struct Logs {
    last_id: u64,
    followed: HashMap<String, Log>,
}

impl Logs {
    /// Follows the proxy of each instance. Starts again when its state
    /// changed, or when it still runs but its log ended: then it was
    /// restarted meanwhile.
    fn update(&mut self, app: &mut App, tx: &Sender<Event>) {
        let want: HashMap<String, String> =
            app.rows.iter().map(|r| (r.summary.name.clone(), r.proxy.clone())).collect();
        self.followed
            .retain(|n, l| want.get(n) == Some(&l.state) && !(l.ended && l.state == "running"));
        for (name, state) in want {
            if self.followed.contains_key(&name) {
                continue;
            }
            app.clear_log(&name);
            self.last_id += 1;
            let mut follower = None;
            if state != "missing" {
                match Follower::new(&name, self.last_id, tx.clone()) {
                    Ok(f) => follower = Some(f),
                    Err(e) => app.message(format!("error: {}", e.msg.unwrap_or_default())),
                }
            }
            self.followed
                .insert(name, Log { id: self.last_id, state, _follower: follower, ended: false });
        }
    }

    /// The log that follower `id` of an instance reads, if it is current.
    fn current(&mut self, name: &str, id: u64) -> Option<&mut Log> {
        self.followed.get_mut(name).filter(|l| l.id == id)
    }
}

pub fn run(ctx: Ctx) -> Res<()> {
    if !stdin().is_terminal() || !stdout().is_terminal() {
        die!("tui needs a terminal");
    }
    // Restores the terminal on SIGTERM and SIGHUP; Ctrl-C in a session must
    // not end the TUI.
    signals::defer();
    let mouse = ctx.cfg("mouse") == "yes";
    let mut terminal = ratatui::try_init()?;
    // Runs before the one of ratatui, which restores the rest.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = capture_mouse(false);
        hook(info);
    }));
    let r = main_loop(&mut terminal, Arc::new(ctx), mouse);
    if mouse {
        let _ = capture_mouse(false);
    }
    // ratatui reports errors on stderr, which panics if that is gone too.
    let open = check_terminal();
    if open.is_err() {
        sys::detach_stdio();
    }
    let _ = ratatui::try_restore();
    // Drawing may have failed first if the terminal is gone.
    open.and(r)
}

/// Fails if the terminal was closed. SIGHUP may arrive only later.
fn check_terminal() -> Res<()> {
    if sys::wait_for_input(0) { Ok(()) } else { Err(Fail::silent(128 + libc::SIGHUP)) }
}

/// Turns reports of clicks and the wheel on or off. Not with crossterm's
/// EnableMouseCapture, which also asks for each movement.
fn capture_mouse(on: bool) -> Res<()> {
    let codes = if on { "\x1b[?1000h\x1b[?1006h" } else { "\x1b[?1006l\x1b[?1000l" };
    Ok(execute!(stdout(), Print(codes))?)
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for three in bytes.chunks(3) {
        let n = (0..3).fold(0, |n, i| n << 8 | usize::from(*three.get(i).unwrap_or(&0)));
        for i in 0..4 {
            let digit = DIGITS[n >> (18 - 6 * i) & 63];
            text.push(if i <= three.len() { digit as char } else { '=' });
        }
    }
    text
}

fn main_loop(terminal: &mut DefaultTerminal, ctx: Arc<Ctx>, mouse: bool) -> Res<()> {
    if mouse {
        capture_mouse(true)?;
    }
    let (tx, events) = channel();
    let mut app = App::new();
    app.started = SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default().as_secs();
    if ctx.cfg("mascot") == "yes" {
        let truecolor =
            std::env::var("COLORTERM").is_ok_and(|c| matches!(c.as_str(), "truecolor" | "24bit"));
        app.mascot = Some(Mascot::new(truecolor));
    }
    app.cpu_limit = ctx.cfg("agent_cpus").into();
    app.place = Place {
        home: ctx.home.display().to_string(),
        dir: std::env::current_dir().unwrap_or_default().display().to_string(),
    };
    let bell = ctx.cfg("bell") == "yes";
    let mut rang: Option<Instant> = None;
    let wake = worker::poll(ctx.clone(), &tx);
    let mut logs = Logs::default();
    let mut redraw = true;
    // crossterm loses keys that arrive together with SIGWINCH, until the next
    // key. The first poll sets its handler; without it, the loop below looks at
    // the size.
    event::poll(Duration::ZERO)?;
    sys::reset_signal(libc::SIGWINCH);
    let mut size = None;
    loop {
        signals::check()?;
        while let Ok(e) = events.try_recv() {
            redraw = true;
            match e {
                Event::Latest(tool, latest) => drop(app.latest.insert(tool, latest)),
                Event::Instances(rows, tools, images) => {
                    app.tools = tools;
                    app.images = images;
                    app.set_rows(rows);
                    logs.update(&mut app, &tx);
                }
                Event::Usage(usage) => app.usage = usage,
                Event::Sizes(sizes) => app.sizes = sizes,
                Event::Log(name, id, a) => {
                    if logs.current(&name, id).is_some() {
                        app.add_access(&name, a);
                    }
                }
                Event::LogEnded(name, id) => {
                    logs.current(&name, id).into_iter().for_each(|l| l.ended = true);
                }
                Event::Output(l) => app.output(l),
                Event::Done(ok) => {
                    if app.finished(ok) {
                        return Ok(());
                    }
                    wake.iter().for_each(|w| w.send(()).unwrap_or_default());
                }
            }
        }
        // Not for each of many requests in a row.
        if std::mem::take(&mut app.ring) && bell && rang.is_none_or(|t| t.elapsed() > BELL_PAUSE) {
            execute!(stdout(), Print('\x07'))?;
            rang = Some(Instant::now());
        }
        redraw |= app.animate(SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default());
        let now = size_of_terminal().ok();
        redraw |= now != size;
        size = now;
        if redraw {
            terminal.draw(|f| view::draw(f, &mut app))?;
            redraw = false;
        }
        // Read here and not in a thread, which would take input from sessions.
        // crossterm would read a terminal that was closed forever.
        check_terminal()?;
        // Has the rest of what was read before, so wait only without that.
        if !event::poll(Duration::ZERO)? {
            sys::wait_for_input(100);
            continue;
        }
        redraw = true;
        let action = match event::read()? {
            event::Event::Key(k) if k.kind != KeyEventKind::Release => app.key(k),
            event::Event::Mouse(m) => app.mouse(m),
            _ => None,
        };
        match action {
            Some(Action::Quit) => return Ok(()),
            Some(Action::Copy(text)) => {
                // OSC 52: works over SSH too, and needs no clipboard program.
                execute!(stdout(), Print(format!("\x1b]52;c;{}\x07", base64(text.as_bytes()))))?;
            }
            Some(Action::LookUp(tools)) => worker::look_up(&ctx, tools, &tx),
            Some(Action::Session(args)) => {
                // Followed again with the next list of instances.
                logs.followed.clear();
                if mouse {
                    capture_mouse(false)?;
                }
                session(terminal, &ctx, &args)?;
                if mouse {
                    capture_mouse(true)?;
                }
                wake.iter().for_each(|w| w.send(()).unwrap_or_default());
            }
            Some(Action::Run(args)) => {
                // Shows that it runs, even if it ends at once.
                terminal.draw(|f| view::draw(f, &mut app))?;
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                if let Err(e) = worker::run_command(&args, tx.clone()) {
                    app.busy = None;
                    app.message(format!("error: {}", e.msg.unwrap_or_default()));
                }
            }
            None => {}
        }
    }
}

/// Hands the terminal to `paddock attach` or `shell`, then takes it back.
fn session(terminal: &mut DefaultTerminal, ctx: &Ctx, args: &[String]) -> Res<()> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let _ = ratatui::try_restore();
    let split = split::command(ctx, &args);
    let is_split = matches!(split, Ok(Some(_)));
    let status = split
        .and_then(|c| c.map_or_else(|| worker::paddock(&args), Ok))
        .and_then(|mut c| c.status().map_err(Fail::from))
        .inspect_err(Fail::report);
    signals::forget_interrupt();
    signals::check()?;
    // The session's last output can hold warnings about the workspace.
    let how = match &status {
        Ok(s) if !s.success() => format!(" with {s}"),
        _ => String::new(),
    };
    // The pane of the agent has asked already.
    if !(is_split && status.is_ok_and(|s| s.success())) {
        err_line(&format!(
            "\nSession of '{}' ended{how}. Press Enter to return to paddock.",
            args[1]
        ));
        let _ = stdin().read_line(&mut String::new());
    }
    signals::forget_interrupt();
    signals::check()?;
    check_terminal()?;
    enable_raw_mode()?;
    execute!(stdout(), EnterAlternateScreen, Clear(ClearType::All))?;
    // A new one draws everything. Not terminal.clear(): that asks the terminal
    // for the cursor position and fails if it does not answer in time.
    *terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn base64() {
        let encoded =
            ["", "f", "fo", "foo", "foob", "\u{ff}?>"].map(|s| super::base64(s.as_bytes()));
        assert_eq!(encoded, ["", "Zg==", "Zm8=", "Zm9v", "Zm9vYg==", "w78/Pg=="]);
    }
}
