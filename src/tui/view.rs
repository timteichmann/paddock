// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! Drawing the TUI.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, Clear, List, ListItem, Paragraph, Row, Table, Wrap};

use super::app::{App, Dialog, Focus};
use super::mascot;
use crate::proxy::Access;

const HELP: &str = "\
Tab          switch between the instances and the log
Up/Down j/k  select; also PgUp, PgDn, Home, End

Enter        attach: run the tool in the instance
Y            attach with --yolo: the tool does not ask
b            shell (bash) in the instance
s            start the instance; it keeps running
x            stop the instance
c            check the workspace before using git on the host
r            recreate, e.g. after changes of packages or settings
D            remove the instance, with its login

l            allowlist instead of the log, and back;
             there a adds a domain, - removes the selected one

a            allow the host of the selected denied request
             (of the last one if none is selected)
d            show denied requests only
End          follow the log again

m            all messages
q            quit; instances keep running";

/// Shown below the mascot.
const VERSION: &str = concat!("paddock ", env!("CARGO_PKG_VERSION"));

const WELCOME: &str = "\
No instances yet. An instance runs a coding agent in its own container: it sees
one directory of yours and reaches only the domains you allow. To make one:

  paddock build claude                    once, builds the images
  paddock create claude web ~/src/web     an instance 'web' for that directory

It then shows up here, and Enter starts the agent in it. 'paddock doctor' checks
that this host has what paddock needs.";

fn state_style(state: &str) -> Style {
    match state {
        "running" => Style::new().fg(Color::Green),
        "partial" | "missing" => Style::new().fg(Color::Yellow),
        _ => Style::new().add_modifier(Modifier::DIM),
    }
}

fn block(title: String, focused: bool) -> Block<'static> {
    let b = Block::bordered().title(title);
    if focused { b.border_style(Style::new().fg(Color::Cyan)) } else { b }
}

fn message_line(m: &str) -> Line<'static> {
    let l = Line::from(m.to_string());
    if m.starts_with("$ ") {
        l.bold()
    } else if m.contains("error:") {
        l.fg(Color::Red)
    } else if m.contains("warning:") {
        l.fg(Color::Yellow)
    } else {
        l
    }
}

pub fn draw(f: &mut Frame, app: &mut App) {
    // Borders and header around the rows, at most 40% of the screen.
    let table = (app.rows.len() as u16 + 3).clamp(4, (f.area().height * 2 / 5).max(4));
    let welcome = app.loaded && app.rows.is_empty();
    // The mascot stands next to the instances, if there is room for both.
    let screen = f.area();
    let mascot = app.pose.is_some() && screen.height >= 24 && screen.width >= 88;
    let table = match (welcome, mascot) {
        (true, false) => 0,
        (true, true) => mascot::HEIGHT + 1,
        (false, false) => table,
        (false, true) => table.max(mascot::HEIGHT + 1),
    };
    let messages = if app.messages.is_empty() { 0 } else { 6 };
    let [top, log, bottom, keys] = Layout::vertical([
        Constraint::Length(table),
        Constraint::Min(3),
        Constraint::Length(messages),
        Constraint::Length(1),
    ])
    .areas(f.area());
    let [top, corner] = Layout::horizontal([
        Constraint::Fill(1),
        // One column to the left of it.
        Constraint::Length(if mascot { mascot::WIDTH + 1 } else { 0 }),
    ])
    .areas(top);
    if mascot && let (Some(m), Some(pose)) = (&app.mascot, app.pose) {
        let x = if welcome { top.x } else { corner.x } + 1;
        let area = Rect { x, width: mascot::WIDTH, ..corner };
        let mut lines = m.lines(pose);
        lines.push(Line::from(VERSION).dim().centered());
        f.render_widget(Paragraph::new(lines), area);
    }
    if welcome {
        f.render_widget(
            Paragraph::new(WELCOME)
                .block(block(" paddock ".into(), true))
                .wrap(Wrap { trim: false }),
            log,
        );
    } else {
        instances(f, app, top);
        if app.allowlist { allowlist(f, app, log) } else { proxy_log(f, app, log) }
    }
    if messages > 0 {
        message_pane(f, app, bottom);
    }
    status(f, app, keys);
    if let Some(d) = &app.dialog {
        dialog(f, app, d);
    }
}

fn instances(f: &mut Frame, app: &mut App, area: Rect) {
    let b = block(" paddock instances ".into(), app.focus == Focus::Instances);
    if app.rows.is_empty() {
        f.render_widget(Paragraph::new("loading ...").block(b), area);
        return;
    }
    let outdated = app.rows.iter().map(|r| r.outdated.join(",").len()).max().unwrap_or(0) as u16;
    let rows = app.rows.iter().map(|r| {
        let s = &r.summary;
        let mut cells = vec![
            Cell::new(s.name.clone()),
            Cell::new(s.state.clone()).style(state_style(&s.state)),
            Cell::new(s.tool.clone()),
            Cell::new(s.domains.to_string()),
            Cell::new(s.packages.to_string()),
        ];
        if outdated > 0 {
            cells.push(Cell::new(r.outdated.join(",")).fg(Color::Yellow));
        }
        cells.push(Cell::new(s.workspace.clone()));
        Row::new(cells)
    });
    let name = app.rows.iter().map(|r| r.summary.name.len()).max().unwrap_or(0).max(4) as u16;
    let mut widths = vec![
        Constraint::Length(name),
        Constraint::Length(9),
        Constraint::Length(10),
        Constraint::Length(7),
        Constraint::Length(4),
    ];
    let mut header = vec!["NAME", "STATE", "TOOL", "DOMAINS", "PKGS"];
    if outdated > 0 {
        widths.push(Constraint::Length(outdated.max(8)));
        header.push("RECREATE");
    }
    widths.push(Constraint::Fill(1));
    header.push("WORKSPACE");
    let header = Row::new(header).bold();
    let table = Table::new(rows, widths)
        .header(header)
        .block(b)
        .column_spacing(2)
        .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED));
    f.render_stateful_widget(table, area, &mut app.table);
}

fn access_line(a: &Access) -> Line<'_> {
    let (verdict, color) =
        if a.denied { ("DENIED ", Color::Red) } else { ("ALLOWED", Color::Green) };
    Line::from(vec![
        // The time of day of an ISO 8601 time.
        Span::from(a.time.get(11..19).unwrap_or(&a.time)).dim(),
        Span::from("  "),
        Span::from(verdict).fg(color),
        Span::from(format!("  {:<8}{}:{}", a.method, a.host, a.port)),
        Span::from(format!("  {} {}", a.code, a.status)).dim(),
    ])
}

fn proxy_log(f: &mut Frame, app: &mut App, area: Rect) {
    let name = app.row().map_or("", |r| &r.summary.name);
    let mut title = format!(" proxy log {name} ");
    if app.denied_only {
        title.push_str("- denied only ");
    }
    if !app.following() {
        title.push_str("- End to follow ");
    }
    let focused = app.focus == Focus::Lower;
    let b = block(title, focused);
    let position = app.log_position();
    if position.is_none() {
        f.render_widget(Paragraph::new("no requests").dim().block(b), area);
        return;
    }
    let mut state = std::mem::take(&mut app.list);
    state.select(position);
    let shown = app.shown();
    let items = shown.iter().map(|(_, a)| ListItem::new(access_line(a)));
    let mut list = List::new(items).block(b);
    if focused || !app.following() {
        list = list.highlight_style(Style::new().add_modifier(Modifier::REVERSED));
    }
    f.render_stateful_widget(list, area, &mut state);
    app.list = state;
}

fn allowlist(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(row) = app.row() else {
        return;
    };
    let title = format!(" allowlist {} - a add, - remove, Esc back ", row.summary.name);
    let b = block(title, app.focus == Focus::Lower);
    if row.allowlist.is_empty() {
        f.render_widget(Paragraph::new("no domains").dim().block(b), area);
        return;
    }
    let items: Vec<ListItem> = row
        .allowlist
        .iter()
        .map(|(source, d)| {
            let source = Span::from(format!("{:<10}", source.name()));
            ListItem::new(Line::from(vec![source.dim(), Span::from(d.clone())]))
        })
        .collect();
    let list =
        List::new(items).block(b).highlight_style(Style::new().add_modifier(Modifier::REVERSED));
    f.render_stateful_widget(list, area, &mut app.allowlist_state);
}

/// The end of the messages, wrapped, scrolled up by `up` lines.
fn message_text(app: &App, area: Rect, up: u16) -> Paragraph<'static> {
    let lines: Vec<Line> = app.messages.iter().map(|m| message_line(m)).collect();
    let p = Paragraph::new(lines).wrap(Wrap { trim: false });
    let inside = area.height.saturating_sub(2);
    let last = (wrapped_lines(app, area.width.saturating_sub(2)) as u16).saturating_sub(inside);
    p.scroll((last.saturating_sub(up), 0))
}

/// Lines the messages take at this width, as the paragraph wraps them.
fn wrapped_lines(app: &App, width: u16) -> usize {
    let width = usize::from(width.max(1));
    let lines = |m: &String| {
        let (mut n, mut used) = (1, 0);
        for word in m.split_inclusive(' ') {
            let full = Span::raw(word).width();
            let len = Span::raw(word.trim_end()).width();
            if used + len > width && used > 0 {
                n += 1;
                used = 0;
            }
            // A word longer than a line is broken.
            n += len.saturating_sub(1) / width;
            used = if len > width { (full - 1) % width + 1 } else { used + full };
        }
        n
    };
    app.messages.iter().map(lines).sum()
}

fn message_pane(f: &mut Frame, app: &App, area: Rect) {
    f.render_widget(message_text(app, area, 0).block(block(" messages ".into(), false)), area);
}

fn status(f: &mut Frame, app: &App, area: Rect) {
    let line = match &app.busy {
        Some(b) if app.quitting => Line::from(format!("quitting when '{b}' is done")).yellow(),
        Some(b) => Line::from(format!("running '{b}' ...")).yellow(),
        None => Line::from(
            "Enter attach  b shell  s start  x stop  a allow host  l allowlist  ? all keys  q quit",
        )
        .dim(),
    };
    f.render_widget(line, area);
}

fn dialog(f: &mut Frame, app: &App, d: &Dialog) {
    let screen = f.area();
    let (title, text) = match d {
        Dialog::Messages(up) => {
            f.render_widget(Clear, screen);
            let b = block(" messages - Up/Down to scroll, any other key closes ".into(), true);
            f.render_widget(message_text(app, screen, *up).block(b), screen);
            return;
        }
        Dialog::Help => (" keys ", HELP.to_string()),
        Dialog::Stop(name) => (
            " stop ",
            format!("Stop '{name}'? This ends its sessions.\n\ny  stop\nany other key  cancel"),
        ),
        Dialog::Yolo(name) => (
            " attach with --yolo ",
            format!(
                "Run the tool in '{name}' without its permission prompts? It will run commands and edit files in the workspace without asking.\n\ny  attach\nany other key  cancel"
            ),
        ),
        Dialog::Recreate(name) => (
            " recreate ",
            format!(
                "Recreate the containers of '{name}'? This ends its sessions and stops it. The workspace and the home volume with the login are kept.\n\ny  recreate\nany other key  cancel"
            ),
        ),
        Dialog::Remove { name, typed } => (
            " remove ",
            format!(
                "Remove '{name}'? This deletes its home volume with the login and the agent's history, and its configuration. The workspace is kept.\n\nType the name to confirm: {typed}_\n\nEnter  remove\nEsc    cancel"
            ),
        ),
        Dialog::AddDomain { instance, typed, error } => (
            " add a domain ",
            format!(
                "Domain that '{instance}' may reach (.example.com with all subdomains):\n\n{typed}_\n{error}\nEnter  add\nEsc    cancel"
            ),
        ),
        Dialog::Allow { instance, host } => (
            " allow a domain ",
            format!(
                "Let '{instance}' reach this domain? The agent can then also send data to it.\n\n\
                 y  {host}\nw  .{host} (with all subdomains)\nany other key  cancel"
            ),
        ),
    };
    let width = 74.min(screen.width);
    let inside = usize::from(width.saturating_sub(2)).max(1);
    let height: usize = text.lines().map(|l| l.len() / inside + 1).sum();
    let height = (height as u16 + 2).min(screen.height);
    let area =
        Rect { x: (screen.width - width) / 2, y: (screen.height - height) / 2, width, height };
    f.render_widget(Clear, area);
    let p = Paragraph::new(text).wrap(Wrap { trim: false });
    f.render_widget(p.block(block(title.into(), true)), area);
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::super::app::tests::{access, app, press};
    use super::*;

    fn screen(app: &mut App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| draw(f, app)).unwrap();
        let b = t.backend().buffer();
        let line = |y| (0..w).map(|x| b[(x, y)].symbol()).collect::<String>();
        (0..h).map(|y| line(y).trim_end().to_string() + "\n").collect()
    }

    #[test]
    fn main_screen() {
        let mut a = app();
        a.add_access(access("CONNECT api.anthropic.com 443 TCP_TUNNEL 200"));
        a.add_access(access("CONNECT example.com 443 TCP_DENIED 403"));
        a.message("$ paddock start api");
        let s = screen(&mut a, 90, 20);
        println!("{s}");
        for want in [
            "api   running    claude      1        0     /home/u/src/api",
            "10:00:00  ALLOWED  CONNECT api.anthropic.com:443  TCP_TUNNEL 200",
            "10:00:00  DENIED   CONNECT example.com:443  TCP_DENIED 403",
            "$ paddock start api",
            "? all keys",
        ] {
            assert!(s.contains(want), "{want}");
        }
        press(&mut a, "a");
        let s = screen(&mut a, 90, 20);
        println!("{s}");
        assert!(
            s.contains("y  example.com ") && s.contains("w  .example.com (with all subdomains)")
        );
    }

    #[test]
    fn allowlist_and_outdated() {
        let mut a = app();
        assert!(!screen(&mut a, 90, 20).contains("packages"));
        a.rows[1].outdated = vec!["packages", "version"];
        press(&mut a, "l");
        let s = screen(&mut a, 90, 20);
        println!("{s}");
        assert!(s.contains("instance  .ok.org") && s.contains("0     packages,version  /home"));
        press(&mut a, "D");
        press(&mut a, "ap");
        let s = screen(&mut a, 90, 20);
        assert!(s.contains("to confirm: ap_") && s.contains("Esc    cancel"), "{s}");
    }

    #[test]
    fn mascot_has_room() {
        let mut a = app();
        a.mascot = Some(mascot::Mascot::new(true));
        assert!(a.animate(Duration::ZERO) && !a.animate(Duration::ZERO));
        let s = screen(&mut a, 100, 24);
        println!("{s}");
        assert!(s.contains('▄') && s.contains("/home/u/src/web") && s.contains(VERSION));
        assert!(!screen(&mut a, 80, 24).contains('▄') && !screen(&mut a, 100, 20).contains('▄'));
        a.set_rows(Vec::new());
        let s = screen(&mut a, 100, 24);
        println!("{s}");
        assert!(
            s.contains('▄')
                && s.contains("this host has what paddock needs")
                && s.contains(VERSION)
        );
        a.mascot = None;
        a.animate(Duration::ZERO);
        assert!(!screen(&mut a, 100, 24).contains('▄'));
    }

    #[test]
    fn control_characters_are_not_drawn() {
        let mut a = app();
        a.add_access(access("CONNECT x\u{1b}[2J\u{7}.org 443 TCP_DENIED 403"));
        a.message("bad \u{1b}[31m");
        assert!(!screen(&mut a, 90, 20).contains(|c: char| c.is_control() && c != '\n'));
    }

    #[test]
    fn newest_message_is_visible_when_wrapped() {
        for w in [30, 47, 80] {
            let mut a = app();
            for i in 0..20 {
                a.message(format!(
                    "warning: a long message {} number {i}",
                    "with/a/path ".repeat(i)
                ));
            }
            a.message("x".repeat(200));
            a.message("THE END");
            assert!(screen(&mut a, w, 24).contains("THE END"), "{w}");
            press(&mut a, "m");
            assert!(screen(&mut a, w, 24).contains("THE END"), "{w}");
        }
    }

    #[test]
    fn small_screens_and_all_dialogs() {
        for (w, h) in [(1, 1), (10, 5), (40, 10), (200, 60)] {
            for keys in ["", "?", "m", "x", "a", "Y", "r", "D", "l", "la"] {
                let mut a = app();
                a.add_access(access("CONNECT example.com 443 TCP_DENIED 403"));
                press(&mut a, keys);
                screen(&mut a, w, h);
            }
        }
        let mut a = App::new();
        assert!(screen(&mut a, 80, 24).contains("loading"));
        a.set_rows(Vec::new());
        assert!(screen(&mut a, 80, 24).contains("paddock create claude"));
    }
}
