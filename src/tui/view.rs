// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! Drawing the TUI.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, Clear, List, ListItem, Paragraph, Row, Table, Wrap};

use super::app::{App, Dialog, Focus, Pane};
use super::form::LABELS;
use super::mascot;
use crate::config::Summary;
use crate::proxy::Access;

const HELP: &str = "\
Tab          switch between the instances and the pane below
Up/Down j/k  select; also PgUp, PgDn, Home, End

Enter        attach: run the tool in the instance
Y            attach with --yolo: the tool does not ask
b  shell     c  check the workspace before using git on the host
s  start     x  stop
r  recreate  D  remove the instance, with its login
n            new instance

l p t        allowlist, packages, settings of the tool; Esc for the log
             a adds, - removes, Space turns a setting on or off
In the log:
a            allow the host of the selected denied request
             (of the last one if none is selected)
d            show denied requests only
End          follow the log again

m            all messages
q            quit; instances keep running

Actions ask first: y or n, or Up/Down and Enter. Esc is no.";

/// Shown below the mascot.
const VERSION: &str = concat!("paddock ", env!("CARGO_PKG_VERSION"));

const WELCOME: &str = "\
No instances yet. An instance runs a coding agent in its own container: it sees
one directory of yours and reaches only the domains you allow. To make one:

  paddock build claude    in a shell, once: builds the images
  n                       here: asks for the directory and the domains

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
    let mascot = app.pose.is_some() && screen.height >= 24 && screen.width >= 96;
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
        if app.pane == Pane::Log { proxy_log(f, app, log) } else { pane(f, app, log) }
    }
    if messages > 0 {
        message_pane(f, app, bottom);
    }
    status(f, app, keys);
    if let Some(d) = &app.dialog {
        dialog(f, app, d);
    }
}

/// Bytes in GB; a dash as long as they are not known.
fn size(bytes: Option<&u64>) -> String {
    bytes.map_or("-".into(), |&b| format!("{:.1} GB", b as f64 / 1e9))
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
            Cell::new(Line::from(size(app.sizes.get(&s.name))).right_aligned()),
        ];
        if outdated > 0 {
            cells.push(Cell::new(r.outdated.join(",")).fg(Color::Yellow));
        }
        cells.push(Cell::new(s.workspace.clone()));
        Row::new(cells)
    });
    let width = |header: &str, text: fn(&Summary) -> &str| {
        let longest = app.rows.iter().map(|r| text(&r.summary).len()).max().unwrap_or(0);
        Constraint::Length(longest.max(header.len()) as u16)
    };
    let mut widths = vec![
        width("NAME", |s| &s.name),
        width("STATE", |s| &s.state),
        width("TOOL", |s| &s.tool),
        Constraint::Length(7),
        Constraint::Length(4),
        Constraint::Length(8),
    ];
    let mut header = vec!["NAME", "STATE", "TOOL", "DOMAINS", "PKGS", "    SIZE"];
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

/// The allowlist, packages or settings of the selected instance.
fn pane(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(row) = app.row() else {
        return;
    };
    let line = |start: Span<'static>, rest: &str| Line::from(vec![start, rest.to_string().into()]);
    let (what, keys, items): (_, _, Vec<Line>) = match app.pane {
        Pane::Packages => {
            let items = row.packages.iter().map(|p| p.clone().into()).collect();
            ("packages", "a add, - remove", items)
        }
        Pane::Settings => {
            let items = row.settings.iter().map(|s| {
                let on = if s.on { "on   ".fg(Color::Green) } else { "off  ".dim() };
                line(on, &format!("{:<22} {}", s.name, s.description))
            });
            ("settings", "Space turns on or off", items.collect())
        }
        _ => {
            let items = row.allowlist.iter();
            let items = items.map(|(source, d)| line(format!("{:<10}", source.name()).dim(), d));
            ("allowlist", "a add, - remove", items.collect())
        }
    };
    let title = format!(" {what} of {} - {keys}, Esc back ", row.summary.name);
    let b = block(title, app.focus == Focus::Lower);
    if items.is_empty() {
        f.render_widget(Paragraph::new(format!("no {what}")).dim().block(b), area);
        return;
    }
    let list =
        List::new(items).block(b).highlight_style(Style::new().add_modifier(Modifier::REVERSED));
    f.render_stateful_widget(list, area, &mut app.pane_state);
}

/// The end of the messages, wrapped, scrolled up by `up` lines.
fn message_text(app: &App, area: Rect, up: u16) -> Paragraph<'static> {
    let lines: Vec<Line> = app.messages.iter().map(|m| message_line(m)).collect();
    let p = Paragraph::new(lines).wrap(Wrap { trim: false });
    let inside = area.height.saturating_sub(2);
    let messages = app.messages.iter().map(String::as_str);
    let last =
        (wrapped_lines(messages, area.width.saturating_sub(2)) as u16).saturating_sub(inside);
    p.scroll((last.saturating_sub(up), 0))
}

/// Lines that text takes at this width, as the paragraph wraps them.
fn wrapped_lines<'a>(lines: impl Iterator<Item = &'a str>, width: u16) -> usize {
    let width = usize::from(width.max(1));
    let wrapped = |m: &str| {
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
    lines.map(wrapped).sum()
}

fn message_pane(f: &mut Frame, app: &App, area: Rect) {
    f.render_widget(message_text(app, area, 0).block(block(" messages ".into(), false)), area);
}

fn status(f: &mut Frame, app: &App, area: Rect) {
    let line = match &app.busy {
        Some(b) if app.quitting => Line::from(format!("quitting when '{b}' is done")).yellow(),
        Some(b) => Line::from(format!("running '{b}' ...")).yellow(),
        None => {
            Line::from("Enter attach  s start  x stop  a allow  l allowlist  n new  ? keys  q quit")
                .dim()
        }
    };
    f.render_widget(line, area);
}

fn plain(text: &str) -> Vec<Line<'static>> {
    text.split('\n').map(|l| Line::from(l.to_string())).collect()
}

fn dialog(f: &mut Frame, app: &App, d: &Dialog) {
    let screen = f.area();
    let (title, lines): (String, Vec<Line>) = match d {
        Dialog::Messages(up) => {
            f.render_widget(Clear, screen);
            let b = block(" messages - Up/Down to scroll, any other key closes ".into(), true);
            f.render_widget(message_text(app, screen, *up).block(b), screen);
            return;
        }
        Dialog::Create => {
            let Some(form) = &app.form else {
                return;
            };
            let mut text = String::new();
            for (i, (label, value)) in LABELS.iter().zip(&form.fields).enumerate() {
                let focused = i == form.focus;
                let (mark, end) = if focused { ('>', "_") } else { (' ', "") };
                let value = if i == 0 { format!("< {value} >") } else { format!("{value}{end}") };
                text.push_str(&format!("{mark} {label:<10} {value}\n"));
            }
            let last = form.focus + 1 == LABELS.len();
            let enter = if last { "create" } else { "next" };
            let (hint, error) = (form.hint(&app.tools), &form.error);
            let keys = format!("Enter  {enter}     Up/Down  other field     Esc  close");
            (" new instance ".into(), plain(&format!("{text}\n{hint}\n{error}\n{keys}")))
        }
        Dialog::Help => (" keys ".into(), plain(HELP)),
        Dialog::Ask(q) => {
            let choices = q.choices.iter().map(|(k, what, _)| format!("{k}  {what}"));
            let choices = choices.chain(["n  no".into()]).enumerate().map(|(i, l)| {
                let l = Line::from(l);
                if i == q.selected { l.reversed() } else { l }
            });
            let mut lines = plain(&q.text);
            lines.push(Line::default());
            lines.extend(choices);
            (format!(" {} ", q.title), lines)
        }
        Dialog::Remove { name, typed } => (
            " remove ".into(),
            plain(&format!(
                "Remove '{name}'? This deletes its home volume with the login and the agent's history, and its configuration. The workspace is kept.\n\nType the name to confirm: {typed}_\n\nEnter  remove\nEsc    cancel"
            )),
        ),
        Dialog::Add { pane, instance, typed, error } => {
            let (title, text) = match pane {
                Pane::Packages => (
                    " add packages ",
                    format!(
                        "Arch packages for '{instance}'. This builds its image, which can take minutes, and takes effect with the next recreate:"
                    ),
                ),
                _ => (
                    " add a domain ",
                    format!(
                        "Domain that '{instance}' may reach (.example.com with all subdomains):"
                    ),
                ),
            };
            let text = format!("{text}\n\n{typed}_\n{error}\nEnter  add\nEsc    cancel");
            (title.into(), plain(&text))
        }
    };
    let width = 74.min(screen.width);
    let texts: Vec<String> = lines.iter().map(Line::to_string).collect();
    let height = wrapped_lines(texts.iter().map(String::as_str), width.saturating_sub(2));
    let height = (height as u16 + 2).min(screen.height);
    let area =
        Rect { x: (screen.width - width) / 2, y: (screen.height - height) / 2, width, height };
    f.render_widget(Clear, area);
    let p = Paragraph::new(lines).wrap(Wrap { trim: false });
    f.render_widget(p.block(block(title, true)), area);
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyCode;

    use super::super::app::tests::{access, app, press};
    use super::super::form::Tool;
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
        a.sizes.insert("api".into(), 2_345_678_901);
        let s = screen(&mut a, 90, 20);
        println!("{s}");
        for want in [
            "api   running  claude  1        0       2.3 GB  /home/u/src/api",
            "web   created  claude  0        0            -  /home/u/src/web",
            "10:00:00  ALLOWED  CONNECT api.anthropic.com:443  TCP_TUNNEL 200",
            "10:00:00  DENIED   CONNECT example.com:443  TCP_DENIED 403",
            "$ paddock start api",
            "? keys  q quit",
        ] {
            assert!(s.contains(want), "{want}");
        }
        press(&mut a, "a");
        let s = screen(&mut a, 90, 20);
        println!("{s}");
        assert!(
            s.contains("y  yes, example.com ")
                && s.contains("w  yes, .example.com (with all")
                && s.contains("n  no")
        );
    }

    #[test]
    fn help_fits_and_panes() {
        let mut a = app();
        press(&mut a, "?");
        assert!(screen(&mut a, 80, 24).contains("Actions ask first"));
        press(&mut a, "np");
        let s = screen(&mut a, 90, 20);
        assert!(s.contains("packages of api") && s.contains("│tree "), "{s}");
        press(&mut a, "t");
        let s = screen(&mut a, 90, 20);
        assert!(s.contains("on   two") && s.contains("off  one"), "{s}");
        a.tools = vec![Tool { name: "claude".into(), settings: vec!["one".into()] }];
        press(&mut a, "nweb\n~/web\n\n\n");
        let s = screen(&mut a, 90, 20);
        println!("{s}");
        assert!(s.contains("  Tool       < claude >") && s.contains("  Workspace  ~/web "));
        assert!(
            s.contains("> Settings   _")
                && s.contains("offers: one")
                && s.contains("Enter  create")
        );
        a.key(KeyCode::Esc.into());
        a.rows[0].settings.clear();
        assert!(screen(&mut a, 90, 20).contains("no settings"));
    }

    #[test]
    fn allowlist_and_outdated() {
        let mut a = app();
        assert!(!screen(&mut a, 90, 20).contains("RECREATE"));
        a.rows[1].outdated = vec!["packages", "version"];
        press(&mut a, "l");
        let s = screen(&mut a, 90, 20);
        println!("{s}");
        assert!(s.contains("instance  .ok.org") && s.contains("-  packages,version  /home"));
        press(&mut a, "D");
        press(&mut a, "ap");
        let s = screen(&mut a, 90, 20);
        assert!(s.contains("to confirm: ap_") && s.contains("Esc    cancel"), "{s}");
    }

    #[test]
    fn sizes() {
        assert_eq!([None, Some(&0), Some(&1_960_000_000)].map(size), ["-", "0.0 GB", "2.0 GB"]);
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
            for keys in [
                "", "?", "m", "x", "a", "Y", "r", "D", "l", "la", "p", "pa", "p-", "t", "t ", "n",
                "q", "\n",
            ] {
                let mut a = app();
                a.tools = vec![Tool { name: "claude".into(), settings: vec![] }];
                a.add_access(access("CONNECT example.com 443 TCP_DENIED 403"));
                press(&mut a, keys);
                screen(&mut a, w, h);
            }
        }
        let mut a = App::new();
        assert!(screen(&mut a, 80, 24).contains("loading"));
        a.set_rows(Vec::new());
        assert!(screen(&mut a, 80, 24).contains("paddock build claude"));
    }
}
