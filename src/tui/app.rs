// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! State of the TUI and what the keys do. No I/O here: a key can result in an
//! `Action`, which the main loop carries out.

use std::collections::VecDeque;
use std::time::Duration;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::{ListState, TableState};

use super::mascot::{Mascot, Pose};
use crate::config::Summary;
use crate::domains::covering;
use crate::proxy::{Access, Source};
use crate::validate::normalize_domain;

/// Requests kept of a proxy log.
const MAX_LOG: usize = 2000;
const MAX_MESSAGES: usize = 500;

pub struct Row {
    pub summary: Summary,
    /// State of the proxy container.
    pub proxy: String,
    /// Domains the instance may reach, and where each entry comes from.
    pub allowlist: Vec<(Source, String)>,
    /// What `attach --yolo` adds to the tool's command; empty if it has none.
    pub yolo_args: String,
    /// What changed since the containers were created, for a recreate.
    pub outdated: Vec<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Instances,
    /// The pane below: the log or the allowlist.
    Lower,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dialog {
    Help,
    /// All messages, scrolled up by this many lines.
    Messages(u16),
    Stop(String),
    Yolo(String),
    Recreate(String),
    /// Removing an instance needs its name typed.
    Remove {
        name: String,
        typed: String,
    },
    Allow {
        instance: String,
        host: String,
    },
    AddDomain {
        instance: String,
        typed: String,
        error: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Quit,
    /// Run paddock with these arguments (attach or shell, instance, ...) on
    /// the terminal.
    Session(Vec<String>),
    /// Run paddock with these arguments in the background.
    Run(Vec<String>),
}

pub struct App {
    pub rows: Vec<Row>,
    /// False until the instances were listed once.
    pub loaded: bool,
    pub focus: Focus,
    pub dialog: Option<Dialog>,
    pub messages: Vec<String>,
    /// The command that runs in the background.
    pub busy: Option<String>,
    /// Leave once the background command ends.
    pub quitting: bool,
    pub denied_only: bool,
    /// Show the allowlist instead of the log.
    pub allowlist: bool,
    pub allowlist_state: ListState,
    pub table: TableState,
    pub list: ListState,
    /// None if it is turned off.
    pub mascot: Option<Mascot>,
    pub pose: Option<Pose>,
    log: VecDeque<(u64, Access)>,
    next_entry: u64,
    /// Selected request; None follows the end of the log.
    cursor: Option<u64>,
    /// Name of the selected instance, which stays selected when others come
    /// and go.
    selected: Option<String>,
}

impl App {
    pub fn new() -> Self {
        App {
            rows: Vec::new(),
            loaded: false,
            focus: Focus::Instances,
            dialog: None,
            messages: Vec::new(),
            busy: None,
            quitting: false,
            denied_only: false,
            allowlist: false,
            allowlist_state: ListState::default(),
            table: TableState::default(),
            list: ListState::default(),
            mascot: None,
            pose: None,
            log: VecDeque::new(),
            next_entry: 0,
            cursor: None,
            selected: None,
        }
    }

    pub fn row(&self) -> Option<&Row> {
        let name = self.selected.as_ref()?;
        self.rows.iter().find(|r| r.summary.name == *name)
    }

    pub fn set_rows(&mut self, rows: Vec<Row>) {
        let old = self.table.selected().unwrap_or(0);
        self.rows = rows;
        self.loaded = true;
        if self.row().is_none() {
            self.selected = None;
            self.select(old);
        }
        self.sync_table();
        self.sync_allowlist(0);
    }

    fn sync_table(&mut self) {
        let name = self.selected.as_deref();
        self.table.select(self.rows.iter().position(|r| Some(r.summary.name.as_str()) == name));
    }

    fn select(&mut self, i: usize) {
        let row = self.rows.get(i.min(self.rows.len().saturating_sub(1)));
        self.selected = row.map(|r| r.summary.name.clone());
        self.sync_table();
        self.allowlist_state = ListState::default();
        self.sync_allowlist(0);
    }

    /// Moves the selection in the allowlist, and keeps it within the list.
    fn sync_allowlist(&mut self, by: isize) {
        let last = self.row().and_then(|r| r.allowlist.len().checked_sub(1));
        let i = self.allowlist_state.selected().unwrap_or(0).saturating_add_signed(by);
        self.allowlist_state.select(last.map(|last| i.min(last)));
    }

    pub fn message(&mut self, m: impl Into<String>) {
        self.messages.push(m.into());
        let extra = self.messages.len().saturating_sub(MAX_MESSAGES);
        self.messages.drain(..extra);
    }

    /// Moves the mascot to its pose at `now`, the time since the epoch. True
    /// if that changed.
    pub fn animate(&mut self, now: Duration) -> bool {
        // Without instances it is awake, to welcome the user.
        let stopped =
            self.row().is_some_and(|r| !matches!(r.summary.state.as_str(), "running" | "partial"));
        let pose = self.mascot.as_ref().map(|m| m.pose(stopped, now));
        std::mem::replace(&mut self.pose, pose) != pose
    }

    // ---------------------------------------------------------------- log --

    pub fn clear_log(&mut self) {
        self.log.clear();
        self.mascot.iter_mut().for_each(Mascot::reset);
        self.cursor = None;
    }

    pub fn add_access(&mut self, a: Access) {
        self.mascot.iter_mut().for_each(|m| m.request(&a));
        if self.log.len() == MAX_LOG {
            self.log.pop_front();
        }
        self.log.push_back((self.next_entry, a));
        self.next_entry += 1;
    }

    /// Requests that are shown, with their numbers.
    pub fn shown(&self) -> Vec<&(u64, Access)> {
        self.log.iter().filter(|(_, a)| a.denied || !self.denied_only).collect()
    }

    pub fn following(&self) -> bool {
        self.cursor.is_none()
    }

    /// Index in `shown` of the selected request, or of the next one if it is
    /// no longer shown; the last one while following.
    pub fn log_position(&self) -> Option<usize> {
        let shown = self.shown();
        let last = shown.len().checked_sub(1)?;
        let i = self.cursor.and_then(|c| shown.iter().position(|(n, _)| *n >= c));
        Some(i.unwrap_or(last))
    }

    fn move_cursor(&mut self, by: isize) {
        let Some(i) = self.log_position() else {
            return;
        };
        let shown = self.shown();
        let i = i.saturating_add_signed(by);
        // Moving past the end follows the log again.
        self.cursor = shown.get(i).map(|(n, _)| *n);
    }

    // --------------------------------------------------------------- keys --

    pub fn key(&mut self, k: KeyEvent) -> Option<Action> {
        if k.modifiers.contains(KeyModifiers::CONTROL) {
            return (k.code == KeyCode::Char('c')).then_some(Action::Quit);
        }
        if let Some(d) = self.dialog.take() {
            self.dialog_key(d, k.code)
        } else {
            self.main_key(k.code)
        }
    }

    fn main_key(&mut self, key: KeyCode) -> Option<Action> {
        match key {
            KeyCode::Char('q') if self.busy.is_some() => self.quitting = true,
            KeyCode::Char('q') => return Some(Action::Quit),
            KeyCode::Char('?') => self.dialog = Some(Dialog::Help),
            KeyCode::Char('m') => self.dialog = Some(Dialog::Messages(0)),
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus = match self.focus {
                    Focus::Instances => Focus::Lower,
                    Focus::Lower => Focus::Instances,
                }
            }
            KeyCode::Up | KeyCode::Char('k') => self.move_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_by(1),
            KeyCode::PageUp => self.move_by(-10),
            KeyCode::PageDown => self.move_by(10),
            KeyCode::Home => self.move_by(isize::MIN),
            KeyCode::End if self.focus == Focus::Lower && !self.allowlist => self.cursor = None,
            KeyCode::End => self.move_by(isize::MAX),
            KeyCode::Char('d') if !self.allowlist => self.denied_only = !self.denied_only,
            KeyCode::Char('l') => {
                self.allowlist = !self.allowlist;
                self.focus = if self.allowlist { Focus::Lower } else { Focus::Instances };
            }
            KeyCode::Esc if self.allowlist => {
                (self.allowlist, self.focus) = (false, Focus::Instances);
            }
            KeyCode::Char('a') if self.allowlist => {
                let (typed, error) = Default::default();
                self.dialog =
                    self.name().map(|instance| Dialog::AddDomain { instance, typed, error });
            }
            KeyCode::Char('a') => self.ask_allow(),
            KeyCode::Char('-') | KeyCode::Delete if self.allowlist => return self.remove_domain(),
            KeyCode::Enter => return self.session("attach"),
            KeyCode::Char('b') => return self.session("shell"),
            KeyCode::Char('Y') => {
                if self.row()?.yolo_args.is_empty() {
                    let m = format!("tool '{}' has no --yolo mode", self.row()?.summary.tool);
                    self.message(m);
                } else {
                    self.dialog = self.name().map(Dialog::Yolo);
                }
            }
            KeyCode::Char('c') => {
                let name = self.name()?;
                return self.run(&["check", &name]);
            }
            KeyCode::Char('r') => self.dialog = self.name().map(Dialog::Recreate),
            KeyCode::Char('D') => {
                self.dialog = self.name().map(|name| Dialog::Remove { name, typed: String::new() });
            }
            KeyCode::Char('s') => {
                let name = self.name()?;
                return self.run(&["start", &name]);
            }
            KeyCode::Char('x') => self.dialog = self.name().map(Dialog::Stop),
            _ => {}
        }
        None
    }

    fn name(&self) -> Option<String> {
        self.row().map(|r| r.summary.name.clone())
    }

    /// `paddock COMMAND <selected instance>`, on the terminal.
    fn session(&self, command: &str) -> Option<Action> {
        Some(Action::Session(vec![command.into(), self.name()?]))
    }

    fn move_by(&mut self, by: isize) {
        match self.focus {
            Focus::Lower if self.allowlist => self.sync_allowlist(by),
            Focus::Lower => self.move_cursor(by),
            Focus::Instances => {
                self.select(self.table.selected().unwrap_or(0).saturating_add_signed(by));
            }
        }
    }

    fn dialog_key(&mut self, d: Dialog, key: KeyCode) -> Option<Action> {
        match (d, key) {
            (Dialog::Messages(n), KeyCode::Up | KeyCode::Char('k')) => {
                self.dialog = Some(Dialog::Messages(n.saturating_add(1)));
            }
            (Dialog::Messages(n), KeyCode::Down | KeyCode::Char('j')) => {
                self.dialog = Some(Dialog::Messages(n.saturating_sub(1)));
            }
            (Dialog::Stop(name), KeyCode::Char('y')) => return self.run(&["stop", &name]),
            (Dialog::Allow { instance, host }, KeyCode::Char('y')) => {
                return self.run(&["domains", &instance, "add", &host]);
            }
            (Dialog::Allow { instance, host }, KeyCode::Char('w')) => {
                return self.run(&["domains", &instance, "add", &format!(".{host}")]);
            }
            (Dialog::Recreate(name), KeyCode::Char('y')) => return self.run(&["recreate", &name]),
            // The dialog names the instance; the selection can have changed.
            (Dialog::Yolo(name), KeyCode::Char('y')) => {
                return Some(Action::Session(vec!["attach".into(), name, "--yolo".into()]));
            }
            (Dialog::Remove { name, mut typed }, key) => match key {
                KeyCode::Enter if typed == name => return self.run(&["rm", &name, "--force"]),
                _ => {
                    if edit(&mut typed, key) {
                        self.dialog = Some(Dialog::Remove { name, typed });
                    }
                }
            },
            (Dialog::AddDomain { instance, mut typed, .. }, KeyCode::Enter) => {
                // Without surrounding blanks, as pasted.
                typed = typed.trim().into();
                match normalize_domain(&typed) {
                    Ok(d) => return self.run(&["domains", &instance, "add", &d]),
                    Err(e) => {
                        let error = e.msg.unwrap_or_default();
                        self.dialog = Some(Dialog::AddDomain { instance, typed, error });
                    }
                }
            }
            (Dialog::AddDomain { instance, mut typed, .. }, key) => {
                if edit(&mut typed, key) {
                    let error = String::new();
                    self.dialog = Some(Dialog::AddDomain { instance, typed, error });
                }
            }
            // Any other key closes the dialog.
            _ => {}
        }
        None
    }

    /// Runs a command in the background, one at a time.
    fn run(&mut self, args: &[&str]) -> Option<Action> {
        if let Some(b) = &self.busy {
            let m = format!("'{b}' is still running; try again when it is done");
            self.message(m);
            return None;
        }
        let command = format!("paddock {}", args.join(" "));
        self.message(format!("$ {command}"));
        self.busy = Some(command);
        Some(Action::Run(args.iter().map(|a| a.to_string()).collect()))
    }

    /// Removes the selected entry of the allowlist, if it is the instance's own.
    fn remove_domain(&mut self) -> Option<Action> {
        let name = self.name()?;
        let (source, domain) = self.row()?.allowlist.get(self.allowlist_state.selected()?)?.clone();
        let file = match source {
            Source::Instance => return self.run(&["domains", &name, "rm", &domain]),
            Source::Tool => format!("tools/{}/domains.txt", self.row()?.summary.tool),
            Source::Base => "domains.txt".into(),
        };
        self.message(format!(
            "{domain} is not from the instance's own list but from {file}, for other instances too; to change that, put your own {file} into the config dir"
        ));
        None
    }

    /// Asks whether to allow the host of the selected request; while
    /// following, of the last one that was denied.
    fn ask_allow(&mut self) {
        let shown = self.shown();
        let entry = match (self.cursor, self.log_position()) {
            (Some(_), Some(i)) => shown.get(i),
            _ => shown.iter().rfind(|(_, a)| a.denied),
        };
        let (Some((n, a)), Some(row)) = (entry, self.row()) else {
            return self.message("no denied request to allow");
        };
        let (n, host) = (*n, a.host.clone());
        let problem = if !a.denied {
            Some("was not denied".to_string())
        } else if normalize_domain(&host).is_err() {
            Some("is not a domain name, and only those can be allowed".into())
        } else if a.port != if a.method == "CONNECT" { "443" } else { "80" } {
            Some(format!(
                "was denied for its port {}; only HTTPS on 443 and HTTP on 80 can be allowed",
                a.port
            ))
        } else {
            let allowed: Vec<String> = row.allowlist.iter().map(|(_, d)| d.clone()).collect();
            covering(&allowed, &host.to_ascii_lowercase()).map(|by| {
                format!("is already allowed by {by}; it may have been denied before that, or because it resolves to a private address")
            })
        };
        let instance = row.summary.name.clone();
        self.cursor = Some(n);
        match problem {
            Some(p) => self.message(format!("{host} {p}")),
            None => {
                let host = host.to_ascii_lowercase();
                self.dialog = Some(Dialog::Allow { instance, host });
            }
        }
    }
}

/// Types `key` into a text field. False if it closes the dialog.
fn edit(text: &mut String, key: KeyCode) -> bool {
    match key {
        KeyCode::Char(c) if text.len() < 300 => text.push(c),
        KeyCode::Backspace => drop(text.pop()),
        KeyCode::Esc => return false,
        _ => {}
    }
    true
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn row(name: &str, state: &str, allowlist: &[&str]) -> Row {
        Row {
            summary: Summary {
                name: name.into(),
                state: state.into(),
                tool: "claude".into(),
                domains: allowlist.len(),
                packages: 0,
                workspace: format!("/home/u/src/{name}"),
            },
            proxy: state.into(),
            allowlist: allowlist.iter().map(|s| (Source::Instance, s.to_string())).collect(),
            yolo_args: "--dangerous".into(),
            outdated: Vec::new(),
        }
    }

    pub fn access(line: &str) -> Access {
        Access::parse(format!("paddock-access 2026-01-01T10:00:00+0000 10.0.0.2 {line}").as_bytes())
            .unwrap()
    }

    pub fn app() -> App {
        let mut a = App::new();
        a.set_rows(vec![row("api", "running", &[".ok.org"]), row("web", "created", &[])]);
        a
    }

    pub fn press(a: &mut App, keys: &str) -> Option<Action> {
        let mut r = None;
        for c in keys.chars() {
            let code = match c {
                '\t' => KeyCode::Tab,
                '\n' => KeyCode::Enter,
                '^' => KeyCode::Up,
                'v' => KeyCode::Down,
                c => KeyCode::Char(c),
            };
            r = a.key(code.into());
        }
        r
    }

    fn run(args: &[&str]) -> Option<Action> {
        Some(Action::Run(args.iter().map(|s| s.to_string()).collect()))
    }

    fn session(args: &[&str]) -> Option<Action> {
        Some(Action::Session(args.iter().map(|s| s.to_string()).collect()))
    }

    #[test]
    fn sessions() {
        let mut a = app();
        assert_eq!(press(&mut a, "b"), session(&["shell", "api"]));
        assert_eq!(press(&mut a, "Y"), None);
        assert_eq!(press(&mut a, "n"), None);
        assert_eq!(press(&mut a, "Yy"), session(&["attach", "api", "--yolo"]));
        a.rows[0].yolo_args.clear();
        press(&mut a, "Y");
        assert_eq!(a.dialog, None);
        assert!(a.messages[0].contains("no --yolo"));
    }

    #[test]
    fn remove_needs_the_name() {
        let mut a = app();
        assert_eq!(press(&mut a, "Dy\n"), None);
        assert_eq!(press(&mut a, "\n"), None);
        a.key(KeyCode::Backspace.into());
        // The dialog keeps its instance when that is gone from the list.
        press(&mut a, "ap");
        a.set_rows(vec![row("web", "created", &[])]);
        assert_eq!(press(&mut a, "i\n"), run(&["rm", "api", "--force"]));
        a.busy = None;
        press(&mut a, "Dweb");
        a.key(KeyCode::Esc.into());
        assert_eq!((a.dialog.clone(), press(&mut a, "ry")), (None, run(&["recreate", "web"])));
        a.busy = None;
        assert_eq!(press(&mut a, "c"), run(&["check", "web"]));
    }

    #[test]
    fn allowlist() {
        let mut a = app();
        a.rows[0].allowlist =
            vec![(Source::Tool, "t.org".into()), (Source::Instance, "i.org".into())];
        assert_eq!(press(&mut a, "l-"), None);
        assert!(a.messages[0].contains("tools/claude/domains.txt"));
        assert_eq!(press(&mut a, "vv-"), run(&["domains", "api", "rm", "i.org"]));
        a.busy = None;
        assert_eq!(press(&mut a, "ax/y\n"), None);
        assert!(matches!(&a.dialog, Some(Dialog::AddDomain { error, .. }) if !error.is_empty()));
        for _ in 0..5 {
            a.key(KeyCode::Backspace.into());
        }
        assert_eq!(press(&mut a, " .N.org\n"), run(&["domains", "api", "add", ".n.org"]));
        // The selection stays within a list that got shorter.
        a.set_rows(vec![row("api", "running", &["x.org"])]);
        assert_eq!(a.allowlist_state.selected(), Some(0));
        a.set_rows(vec![row("api", "running", &[])]);
        a.busy = None;
        assert_eq!(press(&mut a, "-"), None);
        a.key(KeyCode::Esc.into());
        assert!(!a.allowlist && a.dialog.is_none());
    }

    #[test]
    fn selection_follows_the_instance() {
        let mut a = app();
        assert_eq!(press(&mut a, "\n"), session(&["attach", "api"]));
        press(&mut a, "vvv");
        assert_eq!(press(&mut a, "\n"), session(&["attach", "web"]));
        a.set_rows(vec![
            row("a", "running", &[]),
            row("b", "running", &[]),
            row("web", "created", &[]),
        ]);
        assert_eq!((a.table.selected(), a.name().as_deref()), (Some(2), Some("web")));
        a.set_rows(vec![row("a", "running", &[])]);
        assert_eq!(a.name().as_deref(), Some("a"));
        a.set_rows(vec![]);
        assert_eq!(
            (press(&mut a, "\n"), press(&mut a, "s"), press(&mut a, "x")),
            (None, None, None)
        );
        assert_eq!(a.dialog, None);
    }

    #[test]
    fn stop_asks_and_commands_run_one_at_a_time() {
        let mut a = app();
        assert_eq!(press(&mut a, "xn"), None);
        assert_eq!(press(&mut a, "x\n"), None);
        assert_eq!(press(&mut a, "xy"), run(&["stop", "api"]));
        assert_eq!(press(&mut a, "s"), None);
        assert!(a.messages.last().unwrap().contains("still running"));
        assert_eq!((press(&mut a, "q"), a.quitting), (None, true));
        a.busy = None;
        assert_eq!(press(&mut a, "q"), Some(Action::Quit));
    }

    #[test]
    fn allow_needs_a_confirmed_denied_domain() {
        let mut a = app();
        press(&mut a, "a");
        assert_eq!(a.dialog, None);
        a.add_access(access("CONNECT New.example.com 443 TCP_DENIED 403"));
        a.add_access(access("CONNECT x.ok.org 443 TCP_TUNNEL 200"));
        press(&mut a, "a");
        // A request that arrives now must not change what is confirmed.
        a.add_access(access("CONNECT evil.org 443 TCP_DENIED 403"));
        assert_eq!(press(&mut a, "\n"), None);
        press(&mut a, "a");
        assert_eq!(press(&mut a, "y"), run(&["domains", "api", "add", "new.example.com"]));
        a.busy = None;
        press(&mut a, "a");
        assert_eq!(press(&mut a, "w"), run(&["domains", "api", "add", ".new.example.com"]));
    }

    #[test]
    fn some_requests_cannot_be_allowed() {
        for (line, why) in [
            ("CONNECT 1.2.3.4 443 TCP_DENIED 403", "not a domain name"),
            ("CONNECT a.org 8443 TCP_DENIED 403", "port 8443"),
            ("GET a.org 443 TCP_DENIED 403", "port 443"),
            ("CONNECT x.ok.org 443 TCP_DENIED 403", "already allowed by .ok.org"),
        ] {
            let mut a = app();
            a.add_access(access(line));
            press(&mut a, "a");
            assert_eq!(a.dialog, None, "{line}");
            assert!(a.messages[0].contains(why), "{:?}", a.messages);
        }
        let mut a = app();
        a.add_access(access("CONNECT x.ok.org 443 TCP_TUNNEL 200"));
        press(&mut a, "\t^a");
        assert!(a.messages[0].contains("not denied"));
    }

    #[test]
    fn log_cursor() {
        let mut a = app();
        for i in 0..5 {
            let code = if i % 2 == 0 { "TCP_DENIED" } else { "TCP_TUNNEL" };
            a.add_access(access(&format!("CONNECT h{i}.org 443 {code} 1")));
        }
        assert_eq!((a.log_position(), a.following()), (Some(4), true));
        press(&mut a, "\t^^");
        a.add_access(access("CONNECT h5.org 443 TCP_TUNNEL 1"));
        assert_eq!((a.log_position(), a.following()), (Some(2), false));
        press(&mut a, "d");
        assert_eq!((a.shown().len(), a.log_position()), (3, Some(1)));
        press(&mut a, "vv");
        assert!(a.following());
        for _ in 0..MAX_LOG + 5 {
            a.add_access(access("CONNECT x.org 443 TCP_DENIED 1"));
        }
        assert_eq!(a.log.len(), MAX_LOG);
    }
}
