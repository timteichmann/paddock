// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! Drawing the TUI.

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, Clear, List, ListItem, Paragraph, Row, Table, Wrap};

use super::app::{App, Dialog, Focus, Order, Pane, Target};
use super::form::LABELS;
use super::mascot;
use crate::config::Summary;
use crate::proxy::Access;

const HELP: &str = "\
Tab          switch between the instances and the pane below
Up/Down j/k  select; also PgUp, PgDn, Home, End
/  filter    o  sort the instances    y  copy the workspace or host
Enter  attach: run the tool in the instance
Y  attach with --yolo: the tool does not ask
   On a wide terminal with tmux, a host shell opens next to it: F6, F7
b  shell     c  check the workspace before using git on the host
s  start     x  stop       X  stop all instances
r  recreate  R  recreate all that need it
n  new       D  remove the instance, with its login
h  blocked hosts: Space marks, a allows them     u  undo an allow
T  tools: build and update their images, remove old ones
l p t i      allowlist, packages, settings, details; Esc for the log
             a adds, - removes, Space turns a setting on or off
In the log:
a  allow the host of the selected denied request, or of the last one
Enter  details of the selected request
/  filter by host     d  denied only     End  follow the log again
m  messages  H  check this host    q  quit; instances keep running
Mouse        click selects, answers or presses a key of the last line;
             hold Shift to mark text
Actions ask first: y or n, or Up/Down and Enter. Esc is no.";

/// Shown below the mascot.
const VERSION: &str = concat!("paddock ", env!("CARGO_PKG_VERSION"));

/// The keys in the last line, which can be clicked.
const KEYS: [(KeyCode, &str); 8] = [
    (KeyCode::Enter, "Enter attach"),
    (KeyCode::Char('s'), "s start"),
    (KeyCode::Char('x'), "x stop"),
    (KeyCode::Char('a'), "a allow"),
    (KeyCode::Char('h'), "h blocked"),
    (KeyCode::Char('n'), "n new"),
    (KeyCode::Char('?'), "? keys"),
    (KeyCode::Char('q'), "q quit"),
];

const WELCOME: &str = "\
No instances yet. An instance runs a coding agent in its own container: it sees
one directory of yours and reaches only the domains you allow. To make one:

  T  shows the tools: b builds the images of one, once
  n  asks for the directory and the domains

It then shows up here, and Enter starts the agent in it. H checks whether
this host has what paddock needs.";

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
    app.targets.clear();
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
        app.targets.push((top, Target::Pane(Focus::Instances)));
        app.targets.push((log, Target::Pane(Focus::Lower)));
        instances(f, app, top);
        if app.pane == Pane::Log { proxy_log(f, app, log) } else { pane(f, app, log) }
    }
    if messages > 0 {
        message_pane(f, app, bottom);
    }
    status(f, app, keys);
    // A filter is typed in the title of what it filters.
    if matches!(app.dialog, Some(Dialog::Filter(_))) {
        app.targets.clear();
    } else if let Some(d) = app.dialog.take() {
        app.targets.clear();
        dialog(f, app, &d);
        app.dialog = Some(d);
    }
}

/// Makes the lines of a list in `area` clickable: `len` entries, of which the
/// one at `offset` is the first that is shown.
fn entries(app: &mut App, area: Rect, offset: usize, len: usize, target: fn(usize) -> Target) {
    for (row, i) in area.rows().zip(offset..len) {
        app.targets.push((row, target(i)));
    }
}

/// Bytes in GB; a dash as long as they are not known.
pub fn size(bytes: Option<&u64>) -> String {
    bytes.map_or("-".into(), |&b| format!("{:.1} GB", b as f64 / 1e9))
}

fn instances(f: &mut Frame, app: &mut App, area: Rect) {
    let mut title = " paddock instances ".to_string();
    if app.order != Order::Name {
        title.push_str(&format!("by {} ", app.order.name()));
    }
    if app.dialog == Some(Dialog::Filter(Focus::Instances)) {
        title.push_str(&format!("- with: {}_ - Enter keep, Esc all ", app.row_filter));
    } else if !app.row_filter.is_empty() {
        title.push_str(&format!("- with: {} - Esc all ", app.row_filter));
    }
    let b = block(title, app.focus == Focus::Instances);
    if app.rows.is_empty() {
        f.render_widget(Paragraph::new("loading ...").block(b), area);
        return;
    }
    let outdated = app.rows.iter().map(|r| r.outdated.join(",").len()).max().unwrap_or(0) as u16;
    let usage = area.width >= 100;
    let checked = !app.checked.is_empty();
    let denied = app.rows.iter().any(|r| app.unseen(&r.summary.name) > 0);
    let visible = app.visible();
    let len = visible.len();
    let rows = visible.into_iter().map(|r| {
        let s = &r.summary;
        let mut cells = vec![
            Cell::new(s.name.clone()),
            Cell::new(s.state.clone()).style(state_style(&s.state)),
            Cell::new(s.tool.clone()),
            Cell::new(s.domains.to_string()),
            Cell::new(s.packages.to_string()),
            Cell::new(Line::from(size(app.sizes.get(&s.name))).right_aligned()),
        ];
        if usage {
            let u = app.usage.get(&s.name);
            let cpu = u.and_then(|u| u.cpu).map_or("-".into(), |p| format!("{p}%"));
            // Without the limit.
            let memory = u.and_then(|u| u.memory.split(" / ").next()).unwrap_or("-");
            for text in [cpu, memory.to_string()] {
                cells.push(Cell::new(Line::from(text).right_aligned()));
            }
        }
        if denied {
            let n = Some(app.unseen(&s.name)).filter(|n| *n > 0);
            let n = n.map_or(String::new(), |n| n.to_string());
            cells.push(Cell::new(Line::from(n).right_aligned()).fg(Color::Red));
        }
        if checked {
            let (text, ok) = app.check_result(&s.name).unwrap_or_default();
            let cell = Cell::new(text);
            // An agent that runs may have changed the workspace since.
            cells.push(match (ok, s.state.as_str()) {
                (false, _) => cell.fg(Color::Yellow),
                (true, "running") => cell.dim(),
                (true, _) => cell.fg(Color::Green),
            });
        }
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
    if usage {
        widths.extend([Constraint::Length(5), Constraint::Length(8)]);
        header.extend(["  CPU", "  MEMORY"]);
    }
    if denied {
        widths.push(Constraint::Length(6));
        header.push("DENIED");
    }
    if checked {
        widths.push(Constraint::Length(11));
        header.push("CHECK");
    }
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
    // Without the borders and the header.
    let inside = area.inner(Margin::new(1, 1));
    let below = Rect { y: inside.y + 1, height: inside.height.saturating_sub(1), ..inside };
    entries(app, below, app.table.offset(), len, Target::Instance);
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
    if app.dialog == Some(Dialog::Filter(Focus::Lower)) {
        title.push_str(&format!("- hosts with: {}_ - Enter keep, Esc all ", app.host_filter));
    } else if !app.host_filter.is_empty() {
        title.push_str(&format!("- hosts with: {} - Esc all ", app.host_filter));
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
    let (offset, len) = (state.offset(), shown.len());
    app.list = state;
    entries(app, area.inner(Margin::new(1, 1)), offset, len, Target::Entry);
}

/// The allowlist, packages or settings of the selected instance.
fn pane(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(row) = app.row() else {
        return;
    };
    let line = |start: Span<'static>, rest: &str| Line::from(vec![start, rest.to_string().into()]);
    let (what, keys, items): (_, _, Vec<Line>) = match app.pane {
        Pane::Blocked => {
            let items = app.blocked().into_iter().map(|b| {
                let mark = if app.marked.contains(&b.host) { "[x] " } else { "[ ] " };
                let last = b.last.get(11..19).unwrap_or(&b.last).to_string();
                Line::from(vec![
                    if b.problem().is_some() { "    ".into() } else { mark.into() },
                    last.dim(),
                    format!("{:>5}x  ", b.count).into(),
                    b.host.clone().fg(Color::Red),
                    format!(":{}", b.port).into(),
                    if b.problem().is_some() { "  cannot be allowed".dim() } else { "".into() },
                ])
            });
            ("blocked hosts", "Space marks, a allows", items.collect())
        }
        Pane::Details => {
            let items = app.details().into_iter();
            let items = items.map(|(what, text)| line(format!("{what:<11}").dim(), &text));
            ("details", "live", items.collect())
        }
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
    let len = items.len();
    let list =
        List::new(items).block(b).highlight_style(Style::new().add_modifier(Modifier::REVERSED));
    f.render_stateful_widget(list, area, &mut app.pane_state);
    entries(app, area.inner(Margin::new(1, 1)), app.pane_state.offset(), len, Target::Entry);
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

fn status(f: &mut Frame, app: &mut App, area: Rect) {
    let line = match &app.busy {
        Some(b) if app.quitting => Line::from(format!("quitting when '{b}' is done")).yellow(),
        Some(b) => Line::from(format!("running '{b}' ...")).yellow(),
        None => {
            let mut x = area.x;
            for (key, text) in KEYS {
                let place = Rect { x, width: text.len() as u16, ..area }.intersection(area);
                app.targets.push((place, Target::Key(key)));
                x += text.len() as u16 + 2;
            }
            Line::from(KEYS.map(|(_, text)| text).join("  ")).dim()
        }
    };
    f.render_widget(line, area);
}

fn plain(text: &str) -> Vec<Line<'static>> {
    text.split('\n').map(|l| Line::from(l.to_string())).collect()
}

fn dialog(f: &mut Frame, app: &mut App, d: &Dialog) {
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
            let keys = format!("Up/Down  other field\nEnter  {enter}\nEsc    close");
            (" new instance ".into(), plain(&format!("{text}\n{hint}\n{error}\n{keys}")))
        }
        Dialog::Help => (" keys ".into(), plain(HELP)),
        Dialog::Filter(_) => return,
        Dialog::Version { tool, typed, error } => (
            " build a version ".into(),
            plain(&format!(
                "Version of {tool} to build. This can take minutes:\n\n{typed}_\n{error}\nEnter  build\nEsc    cancel"
            )),
        ),
        Dialog::Tools(selected) => {
            let mut lines: Vec<Line> = app
                .images
                .iter()
                .enumerate()
                .map(|(i, image)| {
                    let built = image.built.as_deref().unwrap_or("not built");
                    let latest = match app.latest.get(&image.tool) {
                        _ if !image.published => String::new(),
                        None => "looking up the latest ...".into(),
                        Some(None) => "latest unknown".into(),
                        Some(Some(v)) if Some(v) == image.built.as_ref() => "is the latest".into(),
                        Some(Some(v)) => format!("latest {v}"),
                    };
                    let l = Line::from(format!("{:<16}{built:<16}{latest}", image.tool));
                    if i == *selected { l.reversed() } else { l }
                })
                .collect();
            if lines.is_empty() {
                lines.push("no tools".into());
            }
            lines.extend(plain(
                "\nb    build or update it\nv    build another version\np    remove old images\nEsc  close",
            ));
            (" tools ".into(), lines)
        }
        Dialog::Request(text) => (" request ".into(), plain(text)),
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
    let inside = area.inner(Margin::new(1, 1));
    let mut y = inside.y;
    for (i, text) in texts.iter().enumerate() {
        let height = wrapped_lines([text.as_str()].into_iter(), inside.width) as u16;
        let target = match d {
            // The answers are the last lines.
            Dialog::Ask(q) => i.checked_sub(texts.len() - q.choices.len() - 1).map(Target::Answer),
            Dialog::Create if i < LABELS.len() => Some(Target::Field(i)),
            Dialog::Help => None,
            Dialog::Tools(_) if i < app.images.len() => Some(Target::Entry(i)),
            Dialog::Tools(_) if text.starts_with(['b', 'v', 'p']) => {
                text.chars().next().map(|c| Target::Key(KeyCode::Char(c)))
            }
            Dialog::Request(_) if text.starts_with("a  ") => Some(Target::Key(KeyCode::Char('a'))),
            _ if text.starts_with("Enter  ") => Some(Target::Key(KeyCode::Enter)),
            _ if text.starts_with("Esc  ") => Some(Target::Key(KeyCode::Esc)),
            _ => None,
        };
        if let Some(t) = target {
            app.targets.push((Rect { y, height, ..inside }.intersection(inside), t));
        }
        y = y.saturating_add(height);
    }
    let p = Paragraph::new(lines).wrap(Wrap { trim: false });
    f.render_widget(p.block(block(title, true)), area);
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    use super::super::app::tests::{access, app, press};
    use super::super::app::{Action, Image, Usage};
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
        a.add_access("api", access("CONNECT api.anthropic.com 443 TCP_TUNNEL 200"));
        a.add_access("api", access("CONNECT example.com 443 TCP_DENIED 403"));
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

    /// Draws the screen and clicks on `text`, or turns the wheel there.
    fn mouse(app: &mut App, kind: MouseEventKind, text: &str) -> Option<Action> {
        let s = screen(app, 90, 30);
        let find = |(y, l): (usize, &str)| Some((l[..l.find(text)?].chars().count(), y));
        let (x, y) = s.lines().enumerate().find_map(find).unwrap_or_else(|| panic!("{text}: {s}"));
        let modifiers = KeyModifiers::NONE;
        app.mouse(MouseEvent { kind, column: x as u16, row: y as u16, modifiers })
    }

    #[test]
    fn mouse_clicks() {
        let click =
            |a: &mut App, text: &str| mouse(a, MouseEventKind::Down(MouseButton::Left), text);
        let run = |args: &[&str]| Some(Action::Run(args.iter().map(|s| s.to_string()).collect()));
        let mut a = app();
        for i in 0..50 {
            a.add_access("api", access(&format!("CONNECT h{i}.org 443 TCP_DENIED 403")));
        }
        click(&mut a, "web ");
        assert_eq!(a.table.selected(), Some(1));
        click(&mut a, "api ");
        assert_eq!(a.table.selected(), Some(0));
        // The log is scrolled to its end.
        click(&mut a, "h45.org");
        assert_eq!((a.log_position(), a.focus), (Some(45), Focus::Lower));
        mouse(&mut a, MouseEventKind::ScrollUp, "h45.org");
        assert_eq!(a.log_position(), Some(42));
        mouse(&mut a, MouseEventKind::ScrollDown, "api ");
        assert_eq!((a.table.selected(), a.focus), (Some(1), Focus::Instances));
        click(&mut a, "api ");
        click(&mut a, "h43.org");
        press(&mut a, "\n");
        click(&mut a, "a    allow the host");
        a.key(KeyCode::Esc.into());
        click(&mut a, "a allow");
        // Only the answers can be clicked now, not what is around them.
        assert_eq!((click(&mut a, "Let 'api'"), click(&mut a, "web ")), (None, None));
        assert!(a.dialog.is_some() && a.table.selected() == Some(0));
        assert_eq!(click(&mut a, "w  yes"), run(&["domains", "api", "add", ".h43.org"]));
        a.busy = None;
        click(&mut a, "x stop");
        assert_eq!((click(&mut a, "n  no"), a.dialog.clone()), (None, None));
        click(&mut a, "x stop");
        assert_eq!(click(&mut a, "y  yes"), run(&["stop", "api"]));
        a.busy = None;
        press(&mut a, "p");
        click(&mut a, "tree");
        assert_eq!(press(&mut a, "-y"), run(&["packages", "api", "rm", "tree"]));
        a.busy = None;
        press(&mut a, "a");
        click(&mut a, "Esc    cancel");
        assert_eq!(a.dialog, None);
        a.tools = vec![Tool { name: "claude".into(), settings: vec![] }];
        click(&mut a, "n new");
        click(&mut a, "Workspace");
        press(&mut a, "/w");
        assert_eq!(a.form.as_ref().unwrap().fields[2], "/w");
        click(&mut a, "Esc    close");
        click(&mut a, "? keys");
        click(&mut a, "Tab  ");
        assert_eq!(a.dialog, None);
    }

    #[test]
    fn long_answers_can_be_clicked() {
        let mut a = app();
        let host = format!("{}.org", ["a".repeat(60), "b".repeat(60)].join("."));
        a.add_access("api", access(&format!("CONNECT {host} 443 TCP_DENIED 403")));
        press(&mut a, "a");
        let click = MouseEventKind::Down(MouseButton::Left);
        assert_eq!((mouse(&mut a, click, "n  no"), a.dialog.clone()), (None, None));
        press(&mut a, "a");
        let want = ["domains", "api", "add", &format!(".{host}")].map(String::from);
        assert_eq!(mouse(&mut a, click, "w  yes"), Some(Action::Run(want.into())));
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
    fn log_filter() {
        let mut a = app();
        a.add_access("api", access("CONNECT x.org 443 TCP_DENIED 403"));
        press(&mut a, "\t/y");
        let s = screen(&mut a, 90, 20);
        assert!(s.contains("hosts with: y_ ") && s.contains("no requests"), "{s}");
        press(&mut a, "\n\to/we");
        let s = screen(&mut a, 90, 20);
        assert!(s.contains("by state - with: we_ ") && !s.contains("api "), "{s}");
    }

    #[test]
    fn denied_column() {
        let mut a = app();
        assert!(!screen(&mut a, 90, 20).contains("DENIED"));
        a.add_access("web", access("CONNECT x.org 443 TCP_DENIED 403"));
        let s = screen(&mut a, 90, 20);
        assert!(s.contains("SIZE  DENIED  WORK") && s.contains("-       1  /home"), "{s}");
    }

    #[test]
    fn blocked_hosts() {
        let mut a = app();
        a.add_access("api", access("CONNECT x.org 443 TCP_DENIED 403"));
        a.add_access("api", access("CONNECT x.org 443 TCP_DENIED 403"));
        a.add_access("api", access("CONNECT 1.2.3.4 443 TCP_DENIED 403"));
        press(&mut a, "h ");
        let s = screen(&mut a, 90, 20);
        println!("{s}");
        assert!(s.contains("[x] 10:00:00    2x  x.org:443"));
        assert!(s.contains("    10:00:00    1x  1.2.3.4:443  cannot be allowed"));
    }

    #[test]
    fn usage() {
        let mut a = app();
        let usage = Usage { cpu: Some(145), memory: "312.5MB / 4.295GB".into() };
        a.usage.insert("api".into(), usage);
        a.cpu_limit = "8".into();
        a.rows[0].sessions = 2;
        press(&mut a, "i");
        let s = screen(&mut a, 120, 20);
        println!("{s}");
        assert!(s.contains("  145%   312.5MB  /home") && s.contains("    -         -  /home"));
        assert!(s.contains("State      running, 2 open sessions"));
        assert!(s.contains("CPU        145% of a core, limited to 8 cores"));
        assert!(!screen(&mut a, 90, 20).contains("MEMORY"));
    }

    #[test]
    fn check_column() {
        let mut a = app();
        assert!(!screen(&mut a, 90, 20).contains("CHECK"));
        press(&mut a, "cy");
        a.output("paddock: warning: x".into());
        a.finished(false);
        let s = screen(&mut a, 90, 20);
        assert!(s.contains("CHECK") && s.contains("1 warn now   /home"), "{s}");
    }

    fn image(tool: &str, built: Option<&str>) -> Image {
        Image { tool: tool.into(), built: built.map(String::from), published: true }
    }

    #[test]
    fn tools() {
        let mut a = app();
        a.images = vec![image("claude", Some("2.0.0")), image("codex", None)];
        a.latest.insert("claude".into(), Some("2.1.0".into()));
        press(&mut a, "T");
        let s = screen(&mut a, 90, 20);
        println!("{s}");
        assert!(s.contains("claude          2.0.0           latest 2.1.0"));
        assert!(s.contains("codex           not built       looking up"));
        let click = MouseEventKind::Down(MouseButton::Left);
        mouse(&mut a, click, "codex ");
        mouse(&mut a, click, "b    build");
        assert!(screen(&mut a, 90, 20).contains("the latest version of codex"));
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
        a.add_access("api", access("CONNECT x\u{1b}[2J\u{7}.org 443 TCP_DENIED 403"));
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
                "", "?", "m", "x", "a", "h", "h a", "/", "/ex", "\t/ex", "\t^\n", "Y", "r", "D",
                "l", "la", "p", "pa", "p-", "i", "T", "Tb", "TV", "Tp", "t", "t ", "n", "q", "\n",
            ] {
                let mut a = app();
                a.tools = vec![Tool { name: "claude".into(), settings: vec![] }];
                a.images = vec![image("claude", Some("2.0.0"))];
                a.add_access("api", access("CONNECT example.com 443 TCP_DENIED 403"));
                press(&mut a, keys);
                screen(&mut a, w, h);
            }
        }
        let mut a = App::new();
        assert!(screen(&mut a, 80, 24).contains("loading"));
        a.set_rows(Vec::new());
        assert!(screen(&mut a, 80, 24).contains("b builds the images"));
    }
}
