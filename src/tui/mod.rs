// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! `paddock tui`: the instances and the proxy log of the selected one.
//!
//! Everything that changes something runs this program again (`paddock
//! start`, `domains add`, ...), so it behaves like the command line, and its
//! warnings do not end up in the middle of the screen.

mod app;
mod mascot;
mod view;
mod worker;

use std::io::{IsTerminal, stdin, stdout};
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, SystemTime};

use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{self, KeyEventKind};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{Clear, ClearType, EnterAlternateScreen, enable_raw_mode};
use ratatui::{DefaultTerminal, Terminal};

use crate::config::Ctx;
use crate::signals;
use crate::ui::{Fail, Res, err_line};
use app::{Action, App};
use mascot::Mascot;
use worker::{Event, Follower};

/// The log that is shown.
#[derive(Default)]
struct Log {
    /// Counts the followers, to tell late events of an earlier one.
    id: u64,
    /// Instance and state of its proxy when the follower was started.
    of: Option<(String, String)>,
    follower: Option<Follower>,
    ended: bool,
}

impl Log {
    /// Follows the proxy of the selected instance. Starts again when that, or
    /// the state of its proxy, changed.
    fn update(&mut self, app: &mut App, tx: &Sender<Event>) {
        let want = app.row().map(|r| (r.summary.name.clone(), r.proxy.clone()));
        if want == self.of {
            return;
        }
        *self = Log { id: self.id + 1, ..Log::default() };
        app.clear_log();
        if let Some((name, state)) = &want
            && state != "missing"
        {
            match Follower::new(&format!("pd-{name}-proxy"), self.id, tx.clone()) {
                Ok(f) => self.follower = Some(f),
                Err(e) => app.message(format!("error: {}", e.msg.unwrap_or_default())),
            }
        }
        self.of = want;
    }

    /// Makes the next update start again.
    fn reset(&mut self) {
        self.follower = None;
        self.of = None;
    }
}

pub fn run(ctx: Ctx) -> Res<()> {
    if !stdin().is_terminal() || !stdout().is_terminal() {
        die!("tui needs a terminal");
    }
    // Restores the terminal on SIGTERM and SIGHUP; Ctrl-C in a session must
    // not end the TUI.
    signals::defer();
    let mut terminal = ratatui::try_init()?;
    let r = main_loop(&mut terminal, Arc::new(ctx));
    ratatui::restore();
    r
}

fn main_loop(terminal: &mut DefaultTerminal, ctx: Arc<Ctx>) -> Res<()> {
    let (tx, events) = channel();
    let mut app = App::new();
    if ctx.cfg("mascot") == "yes" {
        let truecolor =
            std::env::var("COLORTERM").is_ok_and(|c| matches!(c.as_str(), "truecolor" | "24bit"));
        app.mascot = Some(Mascot::new(truecolor));
    }
    let wake = worker::poll(ctx, &tx);
    let mut log = Log::default();
    let mut redraw = true;
    loop {
        signals::check()?;
        while let Ok(e) = events.try_recv() {
            redraw = true;
            match e {
                Event::Instances(rows) => {
                    app.set_rows(rows);
                    // The proxy still runs, so it was restarted meanwhile.
                    if log.ended && app.row().is_some_and(|r| r.proxy == "running") {
                        log.reset();
                    }
                }
                Event::Sizes(sizes) => app.sizes = sizes,
                Event::Log(id, a) if id == log.id => app.add_access(a),
                Event::LogEnded(id) if id == log.id => log.ended = true,
                Event::Log(..) | Event::LogEnded(_) => {}
                Event::Output(l) => app.message(l),
                Event::Done(ok) => {
                    // `check` fails when it warns, which says enough.
                    let failed = |b: &String| !ok && !b.starts_with("paddock check ");
                    if let Some(b) = app.busy.take().filter(failed) {
                        app.message(format!("error: '{b}' failed"));
                    }
                    if app.quitting {
                        return Ok(());
                    }
                    wake.iter().for_each(|w| w.send(()).unwrap_or_default());
                }
            }
        }
        log.update(&mut app, &tx);
        redraw |= app.animate(SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default());
        if redraw {
            terminal.draw(|f| view::draw(f, &mut app))?;
            redraw = false;
        }
        // Read here and not in a thread, which would take input from sessions.
        if !event::poll(Duration::from_millis(100))? {
            continue;
        }
        redraw = true;
        let action = match event::read()? {
            event::Event::Key(k) if k.kind != KeyEventKind::Release => app.key(k),
            _ => None,
        };
        match action {
            Some(Action::Quit) => return Ok(()),
            Some(Action::Session(args)) => {
                log.reset();
                session(terminal, &args)?;
                wake.iter().for_each(|w| w.send(()).unwrap_or_default());
            }
            Some(Action::Run(args)) => {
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
fn session(terminal: &mut DefaultTerminal, args: &[String]) -> Res<()> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    ratatui::restore();
    let status = worker::paddock(&args)
        .and_then(|mut c| c.status().map_err(Fail::from))
        .inspect_err(Fail::report);
    signals::forget_interrupt();
    signals::check()?;
    // The session's last output can hold warnings about the workspace.
    let how = match status {
        Ok(s) if !s.success() => format!(" with {s}"),
        _ => String::new(),
    };
    err_line(&format!("\nSession of '{}' ended{how}. Press Enter to return to paddock.", args[1]));
    let _ = stdin().read_line(&mut String::new());
    signals::forget_interrupt();
    enable_raw_mode()?;
    execute!(stdout(), EnterAlternateScreen, Clear(ClearType::All))?;
    // A new one draws everything. Not terminal.clear(): that asks the terminal
    // for the cursor position and fails if it does not answer in time.
    *terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
    Ok(())
}
