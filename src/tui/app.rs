// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! State of the TUI and what the keys do. No I/O here: a key can result in an
//! `Action`, which the main loop carries out.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::time::Duration;

use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use ratatui::widgets::{ListState, TableState};

use super::form::{Form, Outcome, Place, Tool};
use super::mascot::{Mascot, Pose, epoch};
use crate::config::Summary;
use crate::domains::covering;
use crate::proxy::{Access, Source};
use crate::ui::Res;
use crate::validate::{check_package, is_version, normalize_domain};

/// Requests kept of a proxy log.
const MAX_LOG: usize = 2000;
/// Blocked hosts kept of an instance, and how many can be allowed at once: the
/// question has to fit on the screen.
const MAX_BLOCKED: usize = 200;
const MAX_ALLOW: usize = 10;
const MAX_MESSAGES: usize = 500;
/// Title of the question whether to create an instance.
const CREATE: &str = "create";

pub struct Row {
    pub summary: Summary,
    /// State of the proxy container.
    pub proxy: String,
    /// Domains the instance may reach, and where each entry comes from.
    pub allowlist: Vec<(Source, String)>,
    pub packages: Vec<String>,
    /// Settings its tool offers, and those that are on.
    pub settings: Vec<Setting>,
    /// What `attach --yolo` adds to the tool's command; empty if it has none.
    pub yolo_args: String,
    /// Open attach and shell sessions.
    pub sessions: usize,
    /// What changed since the containers were created, for a recreate.
    pub outdated: Vec<&'static str>,
}

impl Row {
    fn domains(&self) -> Vec<String> {
        self.allowlist.iter().map(|(_, d)| d.clone()).collect()
    }
}

/// A host with denied requests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blocked {
    pub host: String,
    pub port: String,
    connect: bool,
    pub count: usize,
    /// Time of the last request.
    pub last: String,
}

impl Blocked {
    fn new(a: &Access) -> Self {
        Blocked {
            host: a.host.to_ascii_lowercase(),
            port: a.port.clone(),
            connect: a.method == "CONNECT",
            count: 0,
            last: a.time.clone(),
        }
    }

    /// Why no allowlist entry can let these requests through.
    pub fn problem(&self) -> Option<String> {
        if normalize_domain(&self.host).is_err() {
            Some("is not a domain name, and only those can be allowed".into())
        } else if self.port != if self.connect { "443" } else { "80" } {
            Some(format!(
                "was denied for its port {}; only HTTPS on 443 and HTTP on 80 can be allowed",
                self.port
            ))
        } else {
            None
        }
    }
}

/// The requests of an instance.
#[derive(Default)]
struct Log {
    entries: VecDeque<(u64, Access)>,
    next_entry: u64,
    /// In the order they were first denied. Kept apart from the entries, where
    /// many other requests push them out.
    blocked: Vec<Blocked>,
    /// Denied requests that came since the instance was last selected.
    unseen: usize,
    /// Requests until this time, in seconds since the epoch, are not new:
    /// following a log begins with old ones.
    old_until: u64,
}

impl Log {
    fn block(&mut self, a: &Access) {
        let new = Blocked::new(a);
        let same =
            |b: &Blocked| (&b.host, &b.port, b.connect) == (&new.host, &new.port, new.connect);
        let i = self.blocked.iter().position(same).unwrap_or_else(|| {
            if self.blocked.len() == MAX_BLOCKED {
                self.blocked.remove(0);
            }
            self.blocked.push(new);
            self.blocked.len() - 1
        });
        self.blocked[i].count += 1;
        self.blocked[i].last = a.time.clone();
    }
}

pub struct Setting {
    pub name: String,
    pub description: String,
    pub on: bool,
}

/// A tool and its image.
pub struct Image {
    pub tool: String,
    /// The version that is built, if any.
    pub built: Option<String>,
    /// Whether its latest version can be looked up.
    pub published: bool,
}

/// What an instance uses now.
pub struct Usage {
    /// Percent of one CPU; None until it was measured twice.
    pub cpu: Option<u64>,
    /// Used memory and its limit.
    pub memory: String,
}

/// Result of `paddock check`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checked {
    /// Warnings; None if it failed.
    pub warnings: Option<usize>,
    /// Seconds since the epoch.
    at: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Instances,
    /// The pane below.
    Lower,
}

/// What the pane below shows of the selected instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    Log,
    /// Hosts that were denied, once each.
    Blocked,
    Allowlist,
    Packages,
    Settings,
    Details,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dialog {
    Help,
    /// The form for a new instance, `App::form`.
    Create,
    /// All messages, scrolled up by this many lines.
    Messages(u16),
    Ask(Question),
    /// Typing what the hosts in the log, or the instances, contain; it filters
    /// at once.
    Filter(Focus),
    /// All there is to know about a request.
    Request(String),
    /// The tools and their images, with the selected one.
    Tools(usize),
    /// Version of a tool to build.
    Version {
        tool: String,
        typed: String,
        error: String,
    },
    /// Removing an instance needs its name typed.
    Remove {
        name: String,
        typed: String,
    },
    /// Domains or packages to add, separated by blanks or commas.
    Add {
        pane: Pane,
        instance: String,
        typed: String,
        error: String,
    },
}

/// Asked before anything happens, so that a key pressed by accident does
/// nothing. n and Esc are the answer no.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub title: &'static str,
    pub text: String,
    /// Key, what it means and what it does.
    pub choices: Vec<(char, String, Action)>,
    /// What Enter answers, an index of `choices`; the one after them is no.
    pub selected: usize,
}

impl Question {
    /// No is selected, so that two keys pressed by accident do nothing either.
    fn new(title: &'static str, text: String, choices: Vec<(char, String, Action)>) -> Self {
        Question { title, text, selected: choices.len(), choices }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Quit,
    /// Run paddock with these arguments (attach or shell, instance, ...) on
    /// the terminal.
    Session(Vec<String>),
    /// Put this on the clipboard.
    Copy(String),
    /// Look up the latest versions of these tools.
    LookUp(Vec<String>),
    /// Run paddock with these arguments in the background.
    Run(Vec<String>),
}

/// What is at some place of the screen, for the mouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Pane(Focus),
    /// An instance, by its row.
    Instance(usize),
    /// A line of the pane below, by its index in the list or in the log.
    Entry(usize),
    /// An answer of a question; the one after the last is no.
    Answer(usize),
    /// A field of the form.
    Field(usize),
    /// Text that stands for a key.
    Key(KeyCode),
}

/// Order of the instances.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    Name,
    /// Running ones first.
    State,
    /// Those with the most new denied requests first.
    Denied,
}

impl Order {
    pub fn name(self) -> &'static str {
        match self {
            Order::Name => "name",
            Order::State => "state",
            Order::Denied => "denied",
        }
    }
}

pub struct App {
    /// In the order they are shown, also those the filter hides.
    pub rows: Vec<Row>,
    pub order: Order,
    /// Part of the names, tools or workspaces that are shown; empty for all.
    pub row_filter: String,
    /// Bytes each instance takes on disk, as far as known.
    pub sizes: HashMap<String, u64>,
    /// Last check of each workspace, if there was one since the start.
    pub checked: HashMap<String, Checked>,
    /// Warnings of the command that runs.
    warnings: usize,
    /// Seconds since the epoch.
    now: u64,
    /// Of the running instances.
    pub usage: HashMap<String, Usage>,
    /// CPUs an instance may use, from the config; empty for all.
    pub cpu_limit: String,
    /// False until the instances were listed once.
    pub loaded: bool,
    pub focus: Focus,
    pub dialog: Option<Dialog>,
    /// Kept until the instance is created, so that nothing is typed twice.
    pub form: Option<Form>,
    /// Tools an instance can be created with.
    pub tools: Vec<Tool>,
    /// All tools.
    pub images: Vec<Image>,
    /// Latest versions that were looked up; None if that failed.
    pub latest: HashMap<String, Option<String>>,
    pub place: Place,
    pub messages: Vec<String>,
    /// Domains that were allowed here, by instance; the last ones can be taken
    /// back.
    allowed: Vec<(String, Vec<String>)>,
    /// The command that runs in the background.
    pub busy: Option<String>,
    /// Leave once the background command ends.
    pub quitting: bool,
    pub denied_only: bool,
    /// Part of the hosts that the log shows; empty for all.
    pub host_filter: String,
    pub pane: Pane,
    /// Selection in the pane, unless that is the log.
    pub pane_state: ListState,
    /// Blocked hosts to allow together.
    pub marked: BTreeSet<String>,
    pub table: TableState,
    pub list: ListState,
    /// None if it is turned off.
    pub mascot: Option<Mascot>,
    pub pose: Option<Pose>,
    /// Set by drawing; later ones are on top.
    pub targets: Vec<(Rect, Target)>,
    /// A request was denied just now, in any instance.
    pub ring: bool,
    /// By the name of the instance.
    logs: HashMap<String, Log>,
    /// When the TUI was started, in seconds since the epoch.
    pub started: u64,
    /// Selected request; None follows the end of the log.
    cursor: Option<u64>,
    /// Name of the selected instance, which stays selected when others come
    /// and go.
    selected: Option<String>,
    /// A new instance, selected once it is listed.
    select_next: Option<String>,
}

impl App {
    pub fn new() -> Self {
        App {
            rows: Vec::new(),
            order: Order::Name,
            row_filter: String::new(),
            sizes: HashMap::new(),
            checked: HashMap::new(),
            warnings: 0,
            now: 0,
            usage: HashMap::new(),
            cpu_limit: String::new(),
            loaded: false,
            focus: Focus::Instances,
            dialog: None,
            form: None,
            tools: Vec::new(),
            images: Vec::new(),
            latest: HashMap::new(),
            place: Place::default(),
            messages: Vec::new(),
            allowed: Vec::new(),
            busy: None,
            quitting: false,
            denied_only: false,
            host_filter: String::new(),
            pane: Pane::Log,
            pane_state: ListState::default(),
            marked: BTreeSet::new(),
            table: TableState::default(),
            list: ListState::default(),
            mascot: None,
            pose: None,
            targets: Vec::new(),
            ring: false,
            logs: HashMap::new(),
            started: 0,
            cursor: None,
            selected: None,
            select_next: None,
        }
    }

    pub fn row(&self) -> Option<&Row> {
        let name = self.selected.as_ref()?;
        self.rows.iter().find(|r| r.summary.name == *name)
    }

    pub fn set_rows(&mut self, rows: Vec<Row>) {
        self.rows = rows;
        self.loaded = true;
        self.sort();
        let exists = |n: &String| self.rows.iter().any(|r| r.summary.name == *n);
        self.logs.retain(|n, _| exists(n));
        self.checked.retain(|n, _| exists(n));
        self.allowed.retain(|(n, _)| exists(n));
        if let Some(n) =
            self.select_next.take_if(|n| self.rows.iter().any(|r| r.summary.name == *n))
        {
            // It must not be hidden.
            if !self.visible().iter().any(|r| r.summary.name == n) {
                self.row_filter.clear();
            }
            let i = self.visible().iter().position(|r| r.summary.name == n);
            self.select(i.unwrap_or(0));
        }
        self.keep_selected();
    }

    /// Rows the filter lets through.
    pub fn visible(&self) -> Vec<&Row> {
        let shown = |r: &&Row| {
            let s = &r.summary;
            [&s.name, &s.tool, &s.workspace]
                .iter()
                .any(|t| t.to_lowercase().contains(&self.row_filter))
        };
        self.rows.iter().filter(shown).collect()
    }

    /// The selected instance in words: what, and how it is.
    pub fn details(&self) -> Vec<(&'static str, String)> {
        let Some(r) = self.row() else {
            return Vec::new();
        };
        let (s, usage) = (&r.summary, self.usage.get(&r.summary.name));
        let list = |l: Vec<&str>| if l.is_empty() { "none".into() } else { l.join(" ") };
        let sessions = match r.sessions {
            1 => "1 open session".into(),
            n => format!("{n} open sessions"),
        };
        let limit = match self.cpu_limit.as_str() {
            "" => String::new(),
            n => format!(", limited to {n} cores"),
        };
        let cpu = usage.and_then(|u| u.cpu).map(|p| format!("{p}% of a core{limit}"));
        let recreate = match r.outdated.as_slice() {
            [] => "not needed".into(),
            l => format!("needed for the changed {}", l.join(", ")),
        };
        let on = r.settings.iter().filter(|s| s.on).map(|s| s.name.as_str()).collect();
        let check = match self.check_result(&s.name) {
            None => "not since paddock was opened; c checks the workspace".into(),
            // It can write to the workspace all the time.
            Some((c, _)) if s.state == "running" => {
                format!("{c}; check again before using git on the host, as the agent runs")
            }
            Some((c, _)) => c,
        };
        let own = r.allowlist.iter().filter(|(s, _)| *s == Source::Instance).count();
        vec![
            ("State", format!("{}, {sessions}", s.state)),
            ("Tool", s.tool.clone()),
            ("Workspace", s.workspace.clone()),
            ("Check", check),
            ("CPU", cpu.unwrap_or("-".into())),
            ("Memory", usage.map_or("-".into(), |u| u.memory.clone())),
            ("Disk", super::view::size(self.sizes.get(&s.name))),
            ("Allowlist", format!("{} entries, {own} of its own", r.allowlist.len())),
            ("Packages", list(r.packages.iter().map(String::as_str).collect())),
            ("Settings", list(on)),
            ("Recreate", recreate),
        ]
    }

    fn sort(&mut self) {
        let logs = &self.logs;
        let key = |r: &Row| match self.order {
            Order::Name => 0,
            Order::State => match r.summary.state.as_str() {
                "running" => 0,
                "partial" => 1,
                _ => 2,
            },
            Order::Denied => usize::MAX - logs.get(&r.summary.name).map_or(0, |l| l.unseen),
        };
        self.rows
            .sort_by(|a, b| key(a).cmp(&key(b)).then_with(|| a.summary.name.cmp(&b.summary.name)));
    }

    /// Selects a row near the last one if that is gone or hidden.
    fn keep_selected(&mut self) {
        let old = self.table.selected().unwrap_or(0);
        self.sync_table();
        if self.table.selected().is_none() {
            self.select(old);
        }
        self.sync_pane(0);
    }

    fn sync_table(&mut self) {
        let name = self.selected.as_deref();
        let i = self.visible().iter().position(|r| Some(r.summary.name.as_str()) == name);
        self.table.select(i);
    }

    fn select(&mut self, i: usize) {
        let rows = self.visible();
        let row = rows.get(i.min(rows.len().saturating_sub(1)));
        let name = row.map(|r| r.summary.name.clone());
        if name != self.selected {
            self.selected = name;
            self.show_log();
        }
        self.sync_table();
        self.pane_state = ListState::default();
        self.sync_pane(0);
    }

    /// Moves the selection in the pane, and keeps it within the list.
    fn sync_pane(&mut self, by: isize) {
        let len = self.row().map_or(0, |r| match self.pane {
            Pane::Log => 0,
            Pane::Blocked => self.blocked().len(),
            Pane::Allowlist => r.allowlist.len(),
            Pane::Packages => r.packages.len(),
            Pane::Settings => r.settings.len(),
            Pane::Details => self.details().len(),
        });
        let i = self.pane_state.selected().unwrap_or(0).saturating_add_signed(by);
        self.pane_state.select(len.checked_sub(1).map(|last| i.min(last)));
    }

    /// Shows `pane`, or the log again if it is shown already.
    fn show(&mut self, pane: Pane) {
        self.show_pane(if self.pane == pane { Pane::Log } else { pane });
    }

    fn show_pane(&mut self, pane: Pane) {
        self.pane = pane;
        self.focus = if self.pane == Pane::Log { Focus::Instances } else { Focus::Lower };
        self.marked.clear();
        self.pane_state = ListState::default();
        self.sync_pane(0);
    }

    pub fn message(&mut self, m: impl Into<String>) {
        self.messages.push(m.into());
        let extra = self.messages.len().saturating_sub(MAX_MESSAGES);
        self.messages.drain(..extra);
    }

    /// Moves the mascot to its pose at `now`, the time since the epoch. True
    /// if that changed.
    pub fn animate(&mut self, now: Duration) -> bool {
        self.now = now.as_secs();
        // Without instances it is awake, to welcome the user.
        let stopped =
            self.row().is_some_and(|r| !matches!(r.summary.state.as_str(), "running" | "partial"));
        let pose = self.mascot.as_ref().map(|m| m.pose(stopped, now));
        std::mem::replace(&mut self.pose, pose) != pose
    }

    // ---------------------------------------------------------------- log --

    fn log(&self) -> Option<&Log> {
        self.logs.get(self.selected.as_ref()?)
    }

    /// The log of another instance is shown now.
    fn show_log(&mut self) {
        self.cursor = None;
        self.marked.clear();
        self.mascot.iter_mut().for_each(Mascot::reset);
        if let Some(log) = self.selected.as_ref().and_then(|n| self.logs.get_mut(n)) {
            log.unseen = 0;
            for (_, a) in &log.entries {
                self.mascot.iter_mut().for_each(|m| m.request(a));
            }
        }
    }

    /// The log of `name` is read from the start again.
    pub fn clear_log(&mut self, name: &str) {
        if let Some(log) = self.logs.get_mut(name) {
            let last = log.entries.back().and_then(|(_, a)| epoch(&a.time));
            log.old_until = log.old_until.max(last.unwrap_or(0));
            log.entries.clear();
            log.blocked.clear();
        }
        if self.selected.as_deref() == Some(name) {
            self.show_log();
        }
    }

    pub fn add_access(&mut self, name: &str, a: Access) {
        let old_until = self.started;
        let log =
            self.logs.entry(name.into()).or_insert_with(|| Log { old_until, ..Log::default() });
        let selected = self.selected.as_deref() == Some(name);
        if selected {
            self.mascot.iter_mut().for_each(|m| m.request(&a));
        }
        if a.denied && epoch(&a.time).is_some_and(|t| t > log.old_until) {
            log.unseen += usize::from(!selected);
            self.ring = true;
        }
        if a.denied {
            log.block(&a);
        }
        if log.entries.len() == MAX_LOG {
            log.entries.pop_front();
        }
        log.entries.push_back((log.next_entry, a));
        log.next_entry += 1;
        if selected && self.pane == Pane::Blocked {
            self.sync_pane(0);
        }
    }

    /// Hosts the selected instance was denied, without those that are allowed
    /// by now.
    pub fn blocked(&self) -> Vec<&Blocked> {
        let (Some(row), Some(log)) = (self.row(), self.log()) else {
            return Vec::new();
        };
        let allowed = row.domains();
        let still = |b: &&Blocked| b.problem().is_some() || covering(&allowed, &b.host).is_none();
        log.blocked.iter().filter(still).collect()
    }

    /// Denied requests of an instance that came since it was last selected.
    pub fn unseen(&self, name: &str) -> usize {
        self.logs.get(name).map_or(0, |l| l.unseen)
    }

    /// Requests that are shown, with their numbers.
    pub fn shown(&self) -> Vec<&(u64, Access)> {
        let entries = self.log().into_iter().flat_map(|l| &l.entries);
        let shown = |a: &Access| {
            (a.denied || !self.denied_only)
                && a.host.to_ascii_lowercase().contains(&self.host_filter)
        };
        entries.filter(|(_, a)| shown(a)).collect()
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
        } else if k.code == KeyCode::Char('y') {
            self.copy()
        } else if k.code == KeyCode::Char('T') {
            self.open_tools()
        } else {
            self.main_key(k.code);
            None
        }
    }

    /// A click selects what it hits, or answers a question. The wheel scrolls.
    pub fn mouse(&mut self, m: MouseEvent) -> Option<Action> {
        let at = Position::new(m.column, m.row);
        let target = self.targets.iter().rev().find(|(r, _)| r.contains(at)).map(|(_, t)| *t);
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => self.click(target),
            MouseEventKind::ScrollUp => self.scroll(at, -1),
            MouseEventKind::ScrollDown => self.scroll(at, 1),
            _ => None,
        }
    }

    fn click(&mut self, target: Option<Target>) -> Option<Action> {
        match target {
            Some(Target::Key(k)) => return self.key(k.into()),
            Some(Target::Answer(i)) => match self.dialog.take() {
                Some(Dialog::Ask(q)) => return self.answer(q, i),
                d => self.dialog = d,
            },
            Some(Target::Entry(i)) if matches!(self.dialog, Some(Dialog::Tools(_))) => {
                self.dialog = Some(Dialog::Tools(i));
            }
            Some(Target::Field(i)) => self.form.iter_mut().for_each(|f| f.focus = i),
            // These close with any key, so with any click too.
            _ if matches!(
                self.dialog,
                Some(Dialog::Help | Dialog::Messages(_) | Dialog::Request(_))
            ) =>
            {
                self.dialog = None;
            }
            _ if self.dialog.is_some() => {}
            Some(Target::Pane(f)) => self.focus = f,
            Some(Target::Instance(i)) => {
                self.focus = Focus::Instances;
                self.select(i);
            }
            Some(Target::Entry(i)) => {
                self.focus = Focus::Lower;
                if self.pane == Pane::Log {
                    self.cursor = self.shown().get(i).map(|(n, _)| *n);
                } else {
                    self.pane_state.select(Some(i));
                    self.sync_pane(0);
                }
            }
            None => {}
        }
        None
    }

    fn scroll(&mut self, at: Position, by: isize) -> Option<Action> {
        match self.dialog {
            Some(Dialog::Messages(_)) => {
                let key = if by < 0 { KeyCode::Up } else { KeyCode::Down };
                return self.key(key.into());
            }
            Some(_) => return None,
            None => {}
        }
        let pane = self.targets.iter().find_map(|(r, t)| match t {
            Target::Pane(f) if r.contains(at) => Some(*f),
            _ => None,
        });
        if let Some(f) = pane {
            self.focus = f;
            self.move_by(if f == Focus::Lower { 3 * by } else { by });
        }
        None
    }

    fn main_key(&mut self, key: KeyCode) {
        match key {
            KeyCode::Char('q') => {
                let text = "Quit paddock? Instances keep running.".into();
                self.ask("quit", text, "quit", Action::Quit);
            }
            KeyCode::Char('n') => self.open_form(),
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
            KeyCode::End if self.focus == Focus::Lower && self.pane == Pane::Log => {
                self.cursor = None
            }
            KeyCode::End => self.move_by(isize::MAX),
            KeyCode::Char('d') if self.pane == Pane::Log => self.denied_only = !self.denied_only,
            KeyCode::Char('/') => {
                if self.focus == Focus::Lower {
                    self.show_pane(Pane::Log);
                    self.focus = Focus::Lower;
                }
                self.dialog = Some(Dialog::Filter(self.focus));
            }
            KeyCode::Char('o') => {
                self.order = match self.order {
                    Order::Name => Order::State,
                    Order::State => Order::Denied,
                    Order::Denied => Order::Name,
                };
                self.sort();
                self.sync_table();
            }
            KeyCode::Char('h') => self.show(Pane::Blocked),
            KeyCode::Char('l') => self.show(Pane::Allowlist),
            KeyCode::Char('p') => self.show(Pane::Packages),
            KeyCode::Char('t') => self.show(Pane::Settings),
            KeyCode::Char('i') => self.show(Pane::Details),
            KeyCode::Esc if self.focus == Focus::Instances && !self.row_filter.is_empty() => {
                self.row_filter.clear();
                self.keep_selected();
            }
            KeyCode::Esc if self.pane == Pane::Log => self.host_filter.clear(),
            KeyCode::Esc => self.show(Pane::Log),
            KeyCode::Char('a') => match self.pane {
                Pane::Log => self.ask_allow(),
                Pane::Blocked => self.ask_allow_blocked(),
                Pane::Allowlist | Pane::Packages => {
                    let (typed, error) = Default::default();
                    let pane = self.pane;
                    let add = |instance| Dialog::Add { pane, instance, typed, error };
                    self.dialog = self.name().map(add);
                }
                Pane::Settings | Pane::Details => {}
            },
            KeyCode::Char('-') | KeyCode::Delete => match self.pane {
                Pane::Allowlist => self.remove_domain(),
                Pane::Packages => self.remove_package(),
                Pane::Log | Pane::Blocked | Pane::Settings | Pane::Details => {}
            },
            KeyCode::Char(' ') if self.pane == Pane::Blocked => self.mark(),
            KeyCode::Char(' ') if self.pane == Pane::Settings => self.toggle_setting(),
            KeyCode::Enter if self.focus == Focus::Lower && self.pane == Pane::Log => {
                self.show_request();
            }
            KeyCode::Enter => self.ask_about("attach", "Run the tool in", "", &[]),
            KeyCode::Char('Y') => self.ask_yolo(),
            KeyCode::Char('b') => self.ask_about("shell", "Open a shell in", "", &[]),
            KeyCode::Char('s') => {
                self.ask_about("start", "Start", "It keeps running until you stop it.", &[]);
            }
            KeyCode::Char('x') => {
                let note = self.row().map(|r| ends(r.sessions)).unwrap_or_default();
                self.ask_about("stop", "Stop", &note, &[]);
            }
            KeyCode::Char('c') => {
                self.ask_about("check", "Check the workspace of", "This changes nothing.", &[]);
            }
            KeyCode::Char('r') => {
                let note = format!(
                    "This stops it. {} The workspace and the home volume with the login are kept.",
                    self.row().map(|r| ends(r.sessions)).unwrap_or_default()
                );
                self.ask_about("recreate", "Recreate the containers of", &note, &[]);
            }
            KeyCode::Char('u') => self.ask_undo(),
            KeyCode::Char('H') => {
                let text = "Check whether this host has what paddock needs? This changes nothing.";
                self.ask("doctor", text.into(), "check it", Action::Run(vec!["doctor".into()]));
            }
            KeyCode::Char('X') => self.ask_stop_all(),
            KeyCode::Char('R') => self.ask_recreate_outdated(),
            KeyCode::Char('D') => {
                self.dialog = self.name().map(|name| Dialog::Remove { name, typed: String::new() });
            }
            _ => {}
        }
    }

    fn name(&self) -> Option<String> {
        self.row().map(|r| r.summary.name.clone())
    }

    fn ask(&mut self, title: &'static str, text: String, yes: &str, action: Action) {
        let choices = vec![('y', format!("yes, {yes}"), action)];
        self.dialog = Some(Dialog::Ask(Question::new(title, text, choices)));
    }

    /// Asks whether to run `paddock COMMAND <selected instance> ARGS`: "WHAT
    /// '<instance>'? NOTE"
    fn ask_about(&mut self, command: &'static str, what: &str, note: &str, args: &[&str]) {
        let Some(name) = self.name() else {
            return;
        };
        let text = format!("{what} '{name}'? {note}");
        let mut command_line = vec![command.to_string(), name];
        command_line.extend(args.iter().map(|a| a.to_string()));
        let action = match command {
            "attach" | "shell" => Action::Session(command_line),
            _ => Action::Run(command_line),
        };
        self.ask(command, text, command, action);
    }

    /// Remembers what can be taken back.
    fn domains_changed(&mut self, name: &str, added: bool, domains: &[&str]) {
        if added {
            // The list of instances is from before; what it has already stays.
            let row = self.rows.iter().find(|r| r.summary.name == name);
            let old = |d: &str| {
                let entries = row.iter().flat_map(|r| &r.allowlist);
                entries.into_iter().any(|(s, e)| *s == Source::Instance && e == d)
            };
            let new: Vec<String> =
                domains.iter().filter(|d| !old(d)).map(|d| d.to_string()).collect();
            if !new.is_empty() {
                self.allowed.push((name.into(), new));
            }
        } else {
            for (_, l) in self.allowed.iter_mut().filter(|(n, _)| n == name) {
                l.retain(|d| !domains.contains(&d.as_str()));
            }
            self.allowed.retain(|(_, l)| !l.is_empty());
        }
    }

    /// Asks whether to take back what was allowed last, in any instance.
    fn ask_undo(&mut self) {
        let Some((name, domains)) = self.allowed.last() else {
            return self.message("nothing was allowed since paddock was opened");
        };
        let text = format!("No longer let '{name}' reach {}?", domains.join(", "));
        let mut args = ["domains", name, "rm"].map(String::from).to_vec();
        args.extend_from_slice(domains);
        self.ask("undo", text, "take it back", Action::Run(args));
    }

    fn ask_stop_all(&mut self) {
        let runs = |r: &&Row| matches!(r.summary.state.as_str(), "running" | "partial");
        let rows: Vec<&Row> = self.rows.iter().filter(runs).collect();
        if rows.is_empty() {
            return self.message("no instance is running");
        }
        let names: Vec<&str> = rows.iter().map(|r| r.summary.name.as_str()).collect();
        let sessions = rows.iter().map(|r| r.sessions).sum();
        let text = format!("Stop all instances: {}? {}", names.join(", "), ends(sessions));
        let args = ["stop", "--all"].map(String::from);
        self.ask("stop", text, "stop them", Action::Run(args.into()));
    }

    /// Asks whether to recreate every instance that needs it.
    fn ask_recreate_outdated(&mut self) {
        let rows: Vec<&Row> = self.rows.iter().filter(|r| !r.outdated.is_empty()).collect();
        if rows.is_empty() {
            return self.message("no instance needs to be recreated");
        }
        let names: Vec<String> = rows.iter().map(|r| r.summary.name.clone()).collect();
        let text = format!(
            "Recreate the containers of {}? This stops them. {} Workspaces and home volumes with the logins are kept.",
            names.join(", "),
            ends(rows.iter().map(|r| r.sessions).sum())
        );
        let args = [vec!["recreate".to_string()], names].concat();
        self.ask("recreate", text, "recreate them", Action::Run(args));
    }

    fn ask_yolo(&mut self) {
        match self.row() {
            Some(r) if r.yolo_args.is_empty() => {
                let m = format!("tool '{}' has no --yolo mode", r.summary.tool);
                self.message(m);
            }
            _ => self.ask_about(
                "attach",
                "Run the tool without its permission prompts in",
                "It will run commands and edit files in the workspace without asking.",
                &["--yolo"],
            ),
        }
    }

    /// Does what was confirmed; an action for the main loop is returned.
    fn perform(&mut self, action: Action) -> Option<Action> {
        match action {
            Action::Run(args) => self.run(&args.iter().map(String::as_str).collect::<Vec<_>>()),
            Action::Quit if self.busy.is_some() => {
                self.quitting = true;
                None
            }
            a => Some(a),
        }
    }

    fn move_by(&mut self, by: isize) {
        match self.focus {
            Focus::Lower if self.pane != Pane::Log => self.sync_pane(by),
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
            (Dialog::Ask(q), key) => return self.question_key(q, key),
            (Dialog::Filter(_), KeyCode::Enter) => {}
            (Dialog::Filter(of), key) => {
                let text = match of {
                    Focus::Instances => &mut self.row_filter,
                    Focus::Lower => &mut self.host_filter,
                };
                if edit(text, key) {
                    *text = text.to_lowercase();
                    self.dialog = Some(Dialog::Filter(of));
                } else {
                    text.clear();
                }
                self.keep_selected();
            }
            (Dialog::Request(_), KeyCode::Char('a')) => self.ask_allow(),
            (Dialog::Create, key) => {
                let form = self.form.as_mut()?;
                match form.key(key, &self.tools) {
                    Outcome::Close => {}
                    Outcome::Stay => self.dialog = Some(Dialog::Create),
                    Outcome::Submit => self.ask_create(),
                }
            }
            (Dialog::Tools(i), key) => self.tools_key(i, key),
            (Dialog::Version { tool, typed, .. }, KeyCode::Enter) => {
                let version = typed.trim();
                if is_version(version) {
                    return self.run(&["build", &tool, "--version", version]);
                }
                let error = "a version looks like 2.1.0".into();
                self.dialog = Some(Dialog::Version { tool, typed, error });
            }
            (Dialog::Version { tool, mut typed, .. }, key) => {
                if edit(&mut typed, key) {
                    let error = String::new();
                    self.dialog = Some(Dialog::Version { tool, typed, error });
                }
            }
            (Dialog::Remove { name, mut typed }, key) => match key {
                KeyCode::Enter if typed == name => return self.run(&["rm", &name, "--force"]),
                _ => {
                    if edit(&mut typed, key) {
                        self.dialog = Some(Dialog::Remove { name, typed });
                    }
                }
            },
            (Dialog::Add { pane, instance, typed, .. }, KeyCode::Enter) => {
                let words = typed.split([' ', ',']).filter(|w| !w.is_empty());
                let checked: Res<Vec<String>> = words
                    .map(|w| match pane {
                        Pane::Packages => check_package(w).map(|()| w.into()),
                        _ => normalize_domain(w),
                    })
                    .collect();
                let error = match checked {
                    Ok(l) if !l.is_empty() => {
                        let what = if pane == Pane::Packages { "packages" } else { "domains" };
                        let mut args = vec![what, &instance, "add"];
                        args.extend(l.iter().map(String::as_str));
                        return self.run(&args);
                    }
                    Ok(_) => String::new(),
                    Err(e) => e.msg.unwrap_or_default(),
                };
                self.dialog = Some(Dialog::Add { pane, instance, typed, error });
            }
            (Dialog::Add { pane, instance, mut typed, .. }, key) => {
                if edit(&mut typed, key) {
                    let error = String::new();
                    self.dialog = Some(Dialog::Add { pane, instance, typed, error });
                }
            }
            // Any other key closes the dialog.
            _ => {}
        }
        None
    }

    fn question_key(&mut self, mut q: Question, key: KeyCode) -> Option<Action> {
        let no = q.choices.len();
        let by_letter = q.choices.iter().position(|(k, ..)| key == KeyCode::Char(*k));
        match key {
            KeyCode::Enter => {
                let selected = q.selected;
                return self.answer(q, selected);
            }
            KeyCode::Char('n') | KeyCode::Esc => return self.answer(q, no),
            _ if by_letter.is_some() => return self.answer(q, by_letter?),
            KeyCode::Up | KeyCode::Char('k') => q.selected = q.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => q.selected = (q.selected + 1).min(no),
            // Other keys neither answer nor close it.
            _ => {}
        }
        self.dialog = Some(Dialog::Ask(q));
        None
    }

    fn answer(&mut self, mut q: Question, i: usize) -> Option<Action> {
        if i < q.choices.len() {
            return self.perform(q.choices.swap_remove(i).2);
        }
        if q.title == CREATE {
            // Back to the form.
            self.dialog = Some(Dialog::Create);
        }
        None
    }

    /// Copies the selected line's host or name, or the instance's workspace.
    fn copy(&mut self) -> Option<Action> {
        let row = self.row()?;
        let i = self.pane_state.selected();
        let text = match (self.focus, self.pane) {
            (Focus::Instances, _) => {
                let ws = &row.summary.workspace;
                ws.strip_prefix('~').map_or(ws.clone(), |rest| format!("{}{rest}", self.place.home))
            }
            (_, Pane::Log) => self.shown().get(self.log_position()?)?.1.host.clone(),
            (_, Pane::Blocked) => self.blocked().get(i?)?.host.clone(),
            (_, Pane::Allowlist) => row.allowlist.get(i?)?.1.clone(),
            (_, Pane::Packages) => row.packages.get(i?)?.clone(),
            (_, Pane::Settings) => row.settings.get(i?)?.name.clone(),
            (_, Pane::Details) => self.details().get(i?)?.1.clone(),
        };
        self.message(format!("copied {text} (if the terminal supports it)"));
        Some(Action::Copy(text))
    }

    /// Shows the tools. Looks up their latest versions, unless that is done.
    fn open_tools(&mut self) -> Option<Action> {
        self.dialog = Some(Dialog::Tools(0));
        let unknown =
            |i: &&Image| i.published && !matches!(self.latest.get(&i.tool), Some(Some(_)));
        let tools: Vec<String> =
            self.images.iter().filter(unknown).map(|i| i.tool.clone()).collect();
        // One that failed is looked up again.
        tools.iter().for_each(|t| drop(self.latest.remove(t)));
        (!tools.is_empty()).then_some(Action::LookUp(tools))
    }

    fn tools_key(&mut self, i: usize, key: KeyCode) {
        let i = i.min(self.images.len().saturating_sub(1));
        let last = self.images.len().saturating_sub(1);
        let image = self.images.get(i);
        self.dialog = Some(Dialog::Tools(match key {
            KeyCode::Up | KeyCode::Char('k') => i.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => (i + 1).min(last),
            _ => i,
        }));
        match key {
            KeyCode::Esc | KeyCode::Char('q') => self.dialog = None,
            KeyCode::Char('p') => self.ask(
                "prune",
                "Remove the images of old tool versions and untagged ones? Those that a container still uses are kept.".into(),
                "remove them",
                Action::Run(vec!["prune".into()]),
            ),
            KeyCode::Char('b') => self.ask_build(i),
            KeyCode::Char('v') => {
                let version = |i: &Image| Dialog::Version {
                    tool: i.tool.clone(),
                    typed: String::new(),
                    error: String::new(),
                };
                self.dialog = image.map(version).or(self.dialog.take());
            }
            _ => {}
        }
    }

    fn ask_build(&mut self, i: usize) {
        let Some(image) = self.images.get(i) else {
            return;
        };
        let tool = &image.tool;
        // Without a package only a given version can be built.
        let (what, version) = match (image.published, &image.built) {
            (true, _) => ("the latest version", None),
            (false, Some(v)) => (v.as_str(), Some(format!("--version={v}"))),
            (false, None) => return self.tools_key(i, KeyCode::Char('v')),
        };
        let text = format!(
            "Build {what} of {tool}? This can take minutes. Instances use it after a recreate.\n\nWithout the cache, the Arch packages in the image are updated too."
        );
        let choice = |key, what: &str, more: &[&str]| {
            let mut args = vec!["build".to_string(), tool.clone()];
            args.extend(version.clone());
            args.extend(more.iter().map(|a| a.to_string()));
            (key, format!("yes, {what}"), Action::Run(args))
        };
        let choices =
            vec![choice('y', "build it", &[]), choice('w', "without the cache", &["--refresh"])];
        self.dialog = Some(Dialog::Ask(Question::new("build", text, choices)));
    }

    fn open_form(&mut self) {
        let Some(tool) = self.tools.first() else {
            if self.loaded {
                self.message("no tool is built yet; press T and then b to build one");
            }
            return;
        };
        self.form.get_or_insert_with(|| Form::new(tool, &self.place));
        self.dialog = Some(Dialog::Create);
    }

    fn ask_create(&mut self) {
        let taken: Vec<&str> = self.rows.iter().map(|r| r.summary.name.as_str()).collect();
        let arguments = |f: &mut Form| f.arguments(&self.tools, &taken, &self.place);
        let Some(args) = self.form.as_mut().and_then(arguments) else {
            self.dialog = Some(Dialog::Create);
            return;
        };
        let mut text = format!("Create the {} instance '{}' for {}?", args[1], args[2], args[3]);
        for option in &args[4..] {
            text.push_str(&format!("\n{}", option.trim_start_matches('-').replace('=', ": ")));
        }
        self.ask(CREATE, text, "create it", Action::Run(args));
    }

    /// A line the background command printed.
    pub fn output(&mut self, line: String) {
        self.warnings += usize::from(line.starts_with("paddock: warning: "));
        self.message(line);
    }

    /// The last check of an instance in a few letters, and if all was well.
    pub fn check_result(&self, name: &str) -> Option<(String, bool)> {
        let c = self.checked.get(name)?;
        let what = match c.warnings {
            Some(0) => "ok".into(),
            Some(n) => format!("{n} warn"),
            None => "failed".into(),
        };
        let age = match self.now.saturating_sub(c.at) / 60 {
            0 => "now".into(),
            m @ ..60 => format!("{m}m"),
            m @ ..1440 => format!("{}h", m / 60),
            m => format!("{}d", m / 1440),
        };
        Some((format!("{what} {age}"), c.warnings == Some(0)))
    }

    /// The background command ended. True if paddock should quit now.
    pub fn finished(&mut self, ok: bool) -> bool {
        let command = self.busy.take().unwrap_or_default();
        let words: Vec<&str> = command.split(' ').collect();
        if let (true, ["paddock", "domains", name, change, domains @ ..]) = (ok, &words[..]) {
            self.domains_changed(name, *change == "add", domains);
        }
        if ok && command.starts_with("paddock create ") {
            self.select_next = self.form.take().map(|f| f.fields[1].trim().into());
        }
        // `check` fails when it warns, which says enough.
        let check = command.strip_prefix("paddock check ");
        if let Some(name) = check {
            let warnings = (ok || self.warnings > 0).then_some(self.warnings);
            self.checked.insert(name.into(), Checked { warnings, at: self.now });
        }
        let doctor = command == "paddock doctor";
        if doctor && self.dialog.is_none() {
            // More than fits below.
            self.dialog = Some(Dialog::Messages(0));
        }
        if !ok && check.is_none() && !doctor {
            self.message(format!("error: '{command}' failed"));
        }
        self.quitting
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
        self.warnings = 0;
        Some(Action::Run(args.iter().map(|a| a.to_string()).collect()))
    }

    /// Removes the selected entry of the allowlist, if it is the instance's own.
    fn remove_domain(&mut self) {
        let Some((row, i)) = self.row().zip(self.pane_state.selected()) else {
            return;
        };
        let Some((source, domain)) = row.allowlist.get(i).cloned() else {
            return;
        };
        let file = match source {
            Source::Instance => {
                let text = format!("No longer let '{}' reach {domain}?", row.summary.name);
                let args = ["domains", &row.summary.name, "rm", &domain].map(String::from);
                return self.ask("remove a domain", text, "remove it", Action::Run(args.into()));
            }
            Source::Tool => format!("tools/{}/domains.txt", row.summary.tool),
            Source::Base => "domains.txt".into(),
        };
        self.message(format!(
            "{domain} is not from the instance's own list but from {file}, for other instances too; to change that, put your own {file} into the config dir"
        ));
    }

    fn remove_package(&mut self) {
        let Some((row, i)) = self.row().zip(self.pane_state.selected()) else {
            return;
        };
        let (Some(package), name) = (row.packages.get(i), &row.summary.name) else {
            return;
        };
        let text = format!(
            "Remove the package {package} from '{name}'? This builds its image without it, and takes effect with the next recreate."
        );
        let args = ["packages", name, "rm", package].map(String::from);
        self.ask("remove a package", text, "remove it", Action::Run(args.into()));
    }

    fn toggle_setting(&mut self) {
        let Some((row, i)) = self.row().zip(self.pane_state.selected()) else {
            return;
        };
        let (Some(s), name) = (row.settings.get(i), &row.summary.name) else {
            return;
        };
        let to = if s.on { "off" } else { "on" };
        let text = format!(
            "Turn {} {to} for '{name}'? It takes effect with the next recreate.\n\n{}: {}",
            s.name, s.name, s.description
        );
        let args = ["settings", name, to, &s.name].map(String::from);
        self.ask("change a setting", text, &format!("turn it {to}"), Action::Run(args.into()));
    }

    fn show_request(&mut self) {
        let shown = self.shown();
        let entry = self.log_position().and_then(|i| shown.get(i));
        let (Some((n, a)), Some(row)) = (entry, self.row()) else {
            return;
        };
        let (n, b) = (*n, Blocked::new(a));
        let domains = row.domains();
        let by = covering(&domains, &b.host);
        let by = row.allowlist.iter().find(|(_, d)| Some(d.as_str()) == by);
        let by = by.map(|(source, d)| format!("{d} ({})", source.name()));
        let end = match (a.denied, b.problem(), &by) {
            (false, ..) => "Esc  close".into(),
            (true, Some(p), _) => format!("The host {p}.\n\nEsc  close"),
            (true, None, Some(_)) => "It may have been denied before the allowlist had this entry, or because the name resolves to a private address.\n\nEsc  close".into(),
            (true, None, None) => "a    allow the host\nEsc  close".into(),
        };
        let text = format!(
            "Time       {}\nRequest    {} {}:{}\nResult     {}\nSquid      {} {}\nAllowlist  {}\n\n{end}",
            a.time,
            a.method,
            a.host,
            a.port,
            if a.denied { "denied" } else { "allowed" },
            a.code,
            a.status,
            by.as_deref().unwrap_or("has no entry for this host"),
        );
        // It stays selected while others come in.
        self.cursor = Some(n);
        self.dialog = Some(Dialog::Request(text));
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
        let (n, denied, b) = (*n, a.denied, Blocked::new(a));
        let problem = if denied {
            b.problem().or_else(|| {
                covering(&row.domains(), &b.host).map(|by| {
                    format!("is already allowed by {by}; it may have been denied before that, or because it resolves to a private address")
                })
            })
        } else {
            Some("was not denied".into())
        };
        self.cursor = Some(n);
        match problem {
            Some(p) => self.message(format!("{} {p}", b.host)),
            None => self.ask_allow_hosts(&[b.host]),
        }
    }

    fn mark(&mut self) {
        let i = self.pane_state.selected();
        let Some(b) = i.and_then(|i| self.blocked().get(i).cloned().cloned()) else {
            return;
        };
        if let Some(p) = b.problem() {
            return self.message(format!("{} {p}", b.host));
        }
        if !self.marked.remove(&b.host) {
            self.marked.insert(b.host);
        }
        self.sync_pane(1);
    }

    /// Asks whether to allow the marked hosts, or else the selected one.
    fn ask_allow_blocked(&mut self) {
        let blocked = self.blocked();
        let selected = self.pane_state.selected().and_then(|i| blocked.get(i));
        // A mark stays when its host is no longer blocked.
        let marked = |b: &&&Blocked| self.marked.contains(&b.host) && b.problem().is_none();
        let mut hosts: Vec<String> =
            blocked.iter().filter(marked).map(|b| b.host.clone()).collect();
        // A host can be there twice, for HTTP and HTTPS.
        hosts.sort();
        hosts.dedup();
        if hosts.is_empty() {
            let Some(b) = selected else {
                return self.message("no blocked host to allow");
            };
            if let Some(p) = b.problem() {
                let m = format!("{} {p}", b.host);
                return self.message(m);
            }
            hosts.push(b.host.clone());
        }
        if hosts.len() > MAX_ALLOW {
            return self.message(format!("allow at most {MAX_ALLOW} hosts at once"));
        }
        self.ask_allow_hosts(&hosts);
    }

    fn ask_allow_hosts(&mut self, hosts: &[String]) {
        let Some(instance) = self.name() else {
            return;
        };
        let choice = |key, what: String, domains: &[String]| {
            let mut args = vec!["domains".to_string(), instance.clone(), "add".into()];
            args.extend_from_slice(domains);
            (key, format!("yes, {what}"), Action::Run(args))
        };
        let (title, choices) = match hosts {
            [host] => {
                let all = format!(".{host}");
                let what = format!("{all} (with all subdomains)");
                (
                    "allow a domain",
                    vec![choice('y', host.clone(), hosts), choice('w', what, &[all])],
                )
            }
            _ => ("allow domains", vec![choice('y', format!("these {}", hosts.len()), hosts)]),
        };
        let sep = if hosts.len() == 1 { " " } else { "\n" };
        let text = format!(
            "Let '{instance}' reach{sep}{}? The agent can then also send data to {}.",
            hosts.join("\n"),
            if hosts.len() == 1 { "it" } else { "them" }
        );
        self.dialog = Some(Dialog::Ask(Question::new(title, text, choices)));
    }
}

/// What stopping does to the open sessions.
fn ends(sessions: usize) -> String {
    match sessions {
        0 => "No session is open.".into(),
        1 => "This ends the open session.".into(),
        n => format!("This ends the {n} open sessions."),
    }
}

/// Types `key` into a text field. False if it closes the dialog.
pub fn edit(text: &mut String, key: KeyCode) -> bool {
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
            packages: vec!["jq".into(), "tree".into()],
            settings: ["one", "two"]
                .map(|s| Setting { name: s.into(), description: "does it".into(), on: s == "two" })
                .into(),
            yolo_args: "--dangerous".into(),
            sessions: 0,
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
        assert_eq!(press(&mut a, "by"), session(&["shell", "api"]));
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
        assert_eq!(press(&mut a, "cy"), run(&["check", "web"]));
    }

    #[test]
    fn allowlist() {
        let mut a = app();
        a.rows[0].allowlist =
            vec![(Source::Tool, "t.org".into()), (Source::Instance, "i.org".into())];
        assert_eq!(press(&mut a, "l-"), None);
        assert!(a.messages[0].contains("tools/claude/domains.txt"));
        assert_eq!(press(&mut a, "vv-y"), run(&["domains", "api", "rm", "i.org"]));
        a.busy = None;
        assert_eq!(press(&mut a, "ax/y\n"), None);
        assert!(matches!(&a.dialog, Some(Dialog::Add { error, .. }) if !error.is_empty()));
        for _ in 0..5 {
            a.key(KeyCode::Backspace.into());
        }
        assert_eq!(press(&mut a, " .N.org\n"), run(&["domains", "api", "add", ".n.org"]));
        // The selection stays within a list that got shorter.
        a.set_rows(vec![row("api", "running", &["x.org"])]);
        assert_eq!(a.pane_state.selected(), Some(0));
        a.set_rows(vec![row("api", "running", &[])]);
        a.busy = None;
        assert_eq!(press(&mut a, "-"), None);
        a.key(KeyCode::Esc.into());
        assert!(a.pane == Pane::Log && a.dialog.is_none());
    }

    #[test]
    fn packages_and_settings() {
        let mut a = app();
        assert_eq!(press(&mut a, "pv-y"), run(&["packages", "api", "rm", "tree"]));
        a.busy = None;
        assert_eq!(press(&mut a, "a\n"), None);
        assert_eq!(press(&mut a, "gtk4, -x\n"), None);
        assert!(matches!(&a.dialog, Some(Dialog::Add { error, .. }) if error.contains("-x")));
        a.key(KeyCode::Backspace.into());
        a.key(KeyCode::Backspace.into());
        assert_eq!(press(&mut a, "go\n"), run(&["packages", "api", "add", "gtk4", "go"]));
        a.busy = None;
        // Neither adds nor allows anything.
        assert_eq!(press(&mut a, "ta-"), None);
        assert_eq!((a.pane, a.dialog.clone()), (Pane::Settings, None));
        assert_eq!(press(&mut a, " y"), run(&["settings", "api", "on", "one"]));
        a.busy = None;
        assert_eq!(press(&mut a, "v y"), run(&["settings", "api", "off", "two"]));
        press(&mut a, "t");
        assert_eq!((a.pane, a.focus), (Pane::Log, Focus::Instances));
    }

    #[test]
    fn create() {
        let mut a = app();
        press(&mut a, "n");
        assert!(a.dialog.is_none() && a.messages[0].contains("press T"));
        a.tools = vec![Tool { name: "claude".into(), settings: vec![] }];
        a.place = Place { home: "/home/u".into(), dir: "/home/u/New".into() };
        press(&mut a, "nwEb\n\n\n\n\n");
        // Back at the name, with an error.
        assert_eq!((a.dialog.clone(), a.form.as_ref().unwrap().focus), (Some(Dialog::Create), 1));
        a.key(KeyCode::Backspace.into());
        a.key(KeyCode::Backspace.into());
        // "no" goes back to the form, and closing it keeps the text.
        press(&mut a, "2\n\n\n\n\nn");
        a.key(KeyCode::Esc.into());
        let want = run(&["create", "claude", "w2", "/home/u/New"]);
        assert_eq!(press(&mut a, "n\ny"), want);
        assert!(!a.finished(false) && a.form.is_some());
        assert_eq!(press(&mut a, "n\ny"), want);
        a.finished(true);
        assert!(a.form.is_none() && a.name().unwrap() == "api");
        let rows = || vec![row("api", "running", &[]), row("w2", "created", &[])];
        a.set_rows(rows());
        assert_eq!(a.name().unwrap(), "w2");
        press(&mut a, "^");
        a.set_rows(rows());
        assert_eq!(a.name().unwrap(), "api");
    }

    #[test]
    fn selection_follows_the_instance() {
        let mut a = app();
        assert_eq!(press(&mut a, "\ny"), session(&["attach", "api"]));
        press(&mut a, "vvv");
        assert_eq!(press(&mut a, "\ny"), session(&["attach", "web"]));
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
        // Only the keys that are offered answer.
        assert_eq!(press(&mut a, "x xq"), None);
        assert!(matches!(&a.dialog, Some(Dialog::Ask(q)) if q.title == "stop"));
        a.key(KeyCode::Esc.into());
        assert_eq!(a.dialog, None);
        assert_eq!(press(&mut a, "s"), None);
        press(&mut a, "n");
        for (sessions, note) in [(0, "No session"), (1, "the open"), (2, "the 2 open")] {
            a.rows[0].sessions = sessions;
            for key in ["x", "r"] {
                press(&mut a, key);
                assert!(matches!(&a.dialog, Some(Dialog::Ask(q)) if q.text.contains(note)));
                press(&mut a, "n");
            }
        }
        // Enter is no, unless yes was selected.
        assert_eq!((press(&mut a, "x\n"), a.dialog.clone()), (None, None));
        assert_eq!((press(&mut a, "x^^vv\n"), a.dialog.clone()), (None, None));
        assert_eq!(press(&mut a, "xk\n"), run(&["stop", "api"]));
        a.busy = None;
        assert_eq!(press(&mut a, "xy"), run(&["stop", "api"]));
        assert_eq!(press(&mut a, "sy"), None);
        assert!(a.messages.last().unwrap().contains("still running"));
        assert_eq!((press(&mut a, "qy"), a.quitting), (None, true));
        a.busy = None;
        assert_eq!(press(&mut a, "q"), None);
        assert_eq!(press(&mut a, "y"), Some(Action::Quit));
    }

    #[test]
    fn allow_needs_a_confirmed_denied_domain() {
        let mut a = app();
        press(&mut a, "a");
        assert_eq!(a.dialog, None);
        a.add_access("api", access("CONNECT New.example.com 443 TCP_DENIED 403"));
        a.add_access("api", access("CONNECT x.ok.org 443 TCP_TUNNEL 200"));
        press(&mut a, "a");
        // A request that arrives now must not change what is confirmed.
        a.add_access("api", access("CONNECT evil.org 443 TCP_DENIED 403"));
        assert_eq!(press(&mut a, " q"), None);
        assert_eq!(press(&mut a, "y"), run(&["domains", "api", "add", "new.example.com"]));
        a.busy = None;
        press(&mut a, "a");
        assert_eq!(press(&mut a, "w"), run(&["domains", "api", "add", ".new.example.com"]));
        a.busy = None;
        press(&mut a, "a");
        assert_eq!(press(&mut a, "^^\n"), run(&["domains", "api", "add", "new.example.com"]));
    }

    #[test]
    fn blocked_hosts() {
        let mut a = app();
        press(&mut a, "h a");
        assert_eq!(a.dialog, None);
        for line in [
            "CONNECT A.org 443 TCP_DENIED 403",
            "CONNECT x.ok.org 443 TCP_DENIED 403",
            "CONNECT b.org 443 TCP_DENIED 403",
            "GET a.org 80 TCP_DENIED 403",
            "CONNECT c.org 22 TCP_DENIED 403",
            "CONNECT fine.org 443 TCP_TUNNEL 200",
            "CONNECT a.org 443 TCP_DENIED 403",
        ] {
            a.add_access("api", access(line));
        }
        let shown: Vec<_> = a.blocked().iter().map(|b| (b.host.clone(), b.count)).collect();
        let want = [("a.org", 2), ("b.org", 1), ("a.org", 1), ("c.org", 1)];
        assert_eq!(shown, want.map(|(h, n)| (h.to_string(), n)));
        // The selected one, as none is marked.
        assert_eq!(press(&mut a, "va"), None);
        assert_eq!(press(&mut a, "y"), run(&["domains", "api", "add", "b.org"]));
        a.busy = None;
        // Marks a.org, takes that back at its other entry, and marks two.
        press(&mut a, "^ v v ");
        assert!(a.messages.last().unwrap().contains("port 22"));
        press(&mut a, "^^^  ");
        assert_eq!(press(&mut a, "ay"), run(&["domains", "api", "add", "a.org", "b.org"]));
        a.busy = None;
        // Marks are gone with the instance they are for.
        a.select(1);
        a.select(0);
        assert!(a.marked.is_empty());
        for i in 0..MAX_BLOCKED {
            a.add_access("api", access(&format!("CONNECT h{i}.org 443 TCP_DENIED 403")));
        }
        assert_eq!(a.blocked().len(), MAX_BLOCKED);
        press(&mut a, &" ".repeat(MAX_ALLOW + 1));
        press(&mut a, "a");
        assert!(a.dialog.is_none() && a.messages.last().unwrap().contains("at most"));
    }

    #[test]
    fn filter_the_log() {
        let mut a = app();
        for host in ["a.org", "b.org", "x.B.org"] {
            a.add_access("api", access(&format!("CONNECT {host} 443 TCP_DENIED 403")));
        }
        press(&mut a, "p/B.q");
        assert_eq!(a.dialog, Some(Dialog::Filter(Focus::Lower)));
        assert_eq!((a.pane, a.shown().len()), (Pane::Log, 0));
        a.key(KeyCode::Backspace.into());
        assert_eq!((a.host_filter.as_str(), a.shown().len()), ("b.", 2));
        // Enter keeps it, and Esc takes it back, also later.
        press(&mut a, "\n^");
        assert_eq!((a.dialog.clone(), a.log_position(), a.shown().len()), (None, Some(0), 2));
        a.key(KeyCode::Esc.into());
        assert_eq!((a.shown().len(), a.log_position()), (3, Some(1)));
        press(&mut a, "/b");
        a.key(KeyCode::Esc.into());
        assert_eq!((a.dialog.clone(), a.shown().len()), (None, 3));
    }

    #[test]
    fn filter_and_sort_the_instances() {
        let names = |a: &App| -> String {
            a.visible().iter().map(|r| r.summary.name.as_str()).collect::<Vec<_>>().join(" ")
        };
        let mut a = app();
        let rows = || {
            vec![row("api", "created", &[]), row("db", "running", &[]), row("web", "running", &[])]
        };
        a.set_rows(rows());
        assert_eq!((names(&a).as_str(), a.name().unwrap().as_str()), ("api db web", "api"));
        press(&mut a, "o");
        assert_eq!((names(&a).as_str(), a.table.selected()), ("db web api", Some(2)));
        a.add_access("web", access("CONNECT x.org 443 TCP_DENIED 403"));
        press(&mut a, "o");
        a.set_rows(rows());
        assert_eq!((names(&a).as_str(), a.name().unwrap().as_str()), ("web api db", "api"));
        // Another one is selected when the filter hides it.
        press(&mut a, "/SRC/D");
        assert_eq!((names(&a).as_str(), a.name().unwrap().as_str()), ("db", "db"));
        press(&mut a, "x");
        assert_eq!((names(&a).as_str(), a.name()), ("", None));
        a.set_rows(rows());
        assert_eq!(press(&mut a, "\nx\n"), None);
        a.key(KeyCode::Esc.into());
        assert_eq!(names(&a), "web api db");
        assert_eq!(a.name().as_deref(), Some("web"));
        // A new instance is never hidden.
        press(&mut a, "o/web\n");
        a.select_next = Some("db".into());
        a.set_rows(rows());
        assert_eq!((names(&a).as_str(), a.name().unwrap().as_str()), ("api db web", "db"));
    }

    #[test]
    fn tools() {
        let image = |tool: &str, built: Option<&str>, published| Image {
            tool: tool.into(),
            built: built.map(String::from),
            published,
        };
        let look_up = |t: &str| Some(Action::LookUp(vec![t.into()]));
        let mut a = app();
        assert_eq!(press(&mut a, "Tbvj"), None);
        a.key(KeyCode::Esc.into());
        a.images = vec![
            image("claude", Some("2.0.0"), true),
            image("own", None, false),
            image("sh", Some("1.0.0"), false),
        ];
        assert_eq!(press(&mut a, "T"), look_up("claude"));
        a.latest.insert("claude".into(), None);
        press(&mut a, "q");
        assert_eq!(press(&mut a, "T"), look_up("claude"));
        a.latest.insert("claude".into(), Some("2.1.0".into()));
        press(&mut a, "q");
        assert_eq!(press(&mut a, "T"), None);
        assert_eq!(press(&mut a, "by"), run(&["build", "claude"]));
        a.busy = None;
        assert_eq!(press(&mut a, "Tbw"), run(&["build", "claude", "--refresh"]));
        a.busy = None;
        // No version to build is known for this one.
        assert_eq!(press(&mut a, "Tvb-x\n"), None);
        assert!(matches!(&a.dialog, Some(Dialog::Version { error, .. }) if !error.is_empty()));
        a.key(KeyCode::Esc.into());
        press(&mut a, "T");
        a.key(KeyCode::Down.into());
        assert_eq!(press(&mut a, "b1.2.3\n"), run(&["build", "own", "--version", "1.2.3"]));
        a.busy = None;
        press(&mut a, "Tjjj");
        assert_eq!(press(&mut a, "by"), run(&["build", "sh", "--version=1.0.0"]));
        a.busy = None;
        assert_eq!(press(&mut a, "Tpy"), run(&["prune"]));
    }

    #[test]
    fn copy() {
        let mut a = app();
        a.place.home = "/home/u".into();
        a.rows[0].summary.workspace = "~/src/api".into();
        let copied = |s: &str| Some(Action::Copy(s.into()));
        assert_eq!(press(&mut a, "y"), copied("/home/u/src/api"));
        assert_eq!(press(&mut a, "\ty"), None);
        a.add_access("api", access("CONNECT x.org 443 TCP_DENIED 403"));
        assert_eq!(press(&mut a, "y"), copied("x.org"));
        for (pane, want) in
            [("h", "x.org"), ("l", ".ok.org"), ("p", "jq"), ("t", "one"), ("iv", "claude")]
        {
            press(&mut a, pane);
            assert_eq!(press(&mut a, "y"), copied(want));
        }
    }

    #[test]
    fn undo() {
        let mut a = app();
        assert_eq!((press(&mut a, "u"), a.dialog.clone()), (None, None));
        // It has .ok.org already, so that is not taken back.
        press(&mut a, "la.ok.org a.org b.org\n");
        a.finished(true);
        press(&mut a, "ac.org\n");
        a.finished(true);
        press(&mut a, "ad.org\n");
        a.finished(false);
        assert_eq!(press(&mut a, "uy"), run(&["domains", "api", "rm", "c.org"]));
        // Still there, as removing it failed.
        a.finished(false);
        assert_eq!(press(&mut a, "uy"), run(&["domains", "api", "rm", "c.org"]));
        a.finished(true);
        assert_eq!(press(&mut a, "uy"), run(&["domains", "api", "rm", "a.org", "b.org"]));
        a.finished(true);
        press(&mut a, "u");
        assert_eq!(a.dialog, None);
    }

    #[test]
    fn doctor() {
        let mut a = app();
        assert_eq!(press(&mut a, "Hy"), run(&["doctor"]));
        a.finished(false);
        assert_eq!((a.dialog.clone(), a.messages.len()), (Some(Dialog::Messages(0)), 1));
    }

    #[test]
    fn stop_all() {
        let mut a = app();
        assert_eq!(press(&mut a, "Xy"), run(&["stop", "--all"]));
        a.set_rows(vec![row("api", "exited", &[])]);
        press(&mut a, "X");
        assert_eq!(a.dialog, None);
    }

    #[test]
    fn recreate_the_outdated() {
        let mut a = app();
        press(&mut a, "R");
        assert_eq!(a.dialog, None);
        for r in &mut a.rows {
            (r.outdated, r.sessions) = (vec!["version"], 1);
        }
        press(&mut a, "R");
        assert!(matches!(&a.dialog, Some(Dialog::Ask(q)) if q.text.contains("the 2 open")));
        assert_eq!(press(&mut a, "y"), run(&["recreate", "api", "web"]));
    }

    #[test]
    fn check_results() {
        let mut a = app();
        let result = |a: &App| a.check_result("api");
        assert_eq!(result(&a), None);
        press(&mut a, "cy");
        a.output("paddock: no problems found in /w".into());
        a.finished(true);
        assert_eq!(result(&a), Some(("ok now".into(), true)));
        a.animate(Duration::from_secs(7300));
        assert_eq!(result(&a), Some(("ok 2h".into(), true)));
        press(&mut a, "cy");
        for m in ["paddock: warning: a", "  more on it", "paddock: warning: b"] {
            a.output(m.into());
        }
        a.finished(false);
        assert_eq!(result(&a), Some(("2 warn now".into(), false)));
        press(&mut a, "cy");
        a.output("paddock: error: no".into());
        a.finished(false);
        assert_eq!(result(&a), Some(("failed now".into(), false)));
        assert!(a.messages.iter().all(|m| !m.contains("' failed")));
        a.set_rows(vec![row("web", "created", &[])]);
        assert!(a.checked.is_empty());
    }

    #[test]
    fn request_details() {
        let details = |a: &mut App, line: &str| {
            a.add_access("api", access(line));
            press(a, "v\n");
            match &a.dialog {
                Some(Dialog::Request(text)) => text.clone(),
                d => panic!("{d:?}"),
            }
        };
        let mut a = app();
        press(&mut a, "\t\n");
        assert_eq!(a.dialog, None);
        let text = details(&mut a, "CONNECT x.ok.org 443 TCP_TUNNEL 200");
        assert!(text.contains("Allowlist  .ok.org (instance)"), "{text}");
        press(&mut a, "q");
        assert_eq!(a.dialog, None);
        assert!(details(&mut a, "CONNECT x.org 22 TCP_DENIED 403").contains("port 22"));
        press(&mut a, "q");
        assert!(details(&mut a, "CONNECT x.org 443 TCP_DENIED 403").contains("has no entry"));
        assert_eq!(press(&mut a, "ay"), run(&["domains", "api", "add", "x.org"]));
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
            a.add_access("api", access(line));
            press(&mut a, "a");
            assert_eq!(a.dialog, None, "{line}");
            assert!(a.messages[0].contains(why), "{:?}", a.messages);
        }
        let mut a = app();
        a.add_access("api", access("CONNECT x.ok.org 443 TCP_TUNNEL 200"));
        press(&mut a, "\t^a");
        assert!(a.messages[0].contains("not denied"));
    }

    #[test]
    fn denials_of_other_instances() {
        let mut a = app();
        let denied = |a: &mut App, name: &str, time: &str| {
            let line = format!("paddock-access {time} 10.0.0.2 CONNECT x.org 443 TCP_DENIED 403");
            a.add_access(name, Access::parse(line.as_bytes()).unwrap());
        };
        let unseen = |a: &App| ["api", "web"].map(|n| a.unseen(n));
        a.started = epoch("2026-01-01T10:00:00+0000").unwrap();
        // Older than the TUI, or of the instance that is shown.
        denied(&mut a, "web", "2026-01-01T10:59:59+0100");
        assert!(!a.ring);
        denied(&mut a, "api", "2026-01-01T10:00:01+0000");
        assert_eq!((unseen(&a), a.ring), ([0, 0], true));
        denied(&mut a, "web", "2026-01-01T10:00:01+0000");
        denied(&mut a, "web", "2026-01-01T10:00:01+0000");
        assert_eq!((unseen(&a), a.shown().len()), ([0, 2], 1));
        // Reading the log again does not count them again.
        a.clear_log("web");
        denied(&mut a, "web", "2026-01-01T10:00:01+0000");
        denied(&mut a, "web", "2026-01-01T10:00:02+0000");
        assert_eq!(unseen(&a), [0, 3]);
        press(&mut a, "v");
        assert_eq!((unseen(&a), a.shown().len()), ([0, 0], 2));
        press(&mut a, "^");
        assert_eq!((unseen(&a), a.shown().len()), ([0, 0], 1));
        a.set_rows(vec![row("api", "running", &[])]);
        assert_eq!(a.logs.len(), 1);
    }

    #[test]
    fn log_cursor() {
        let mut a = app();
        for i in 0..5 {
            let code = if i % 2 == 0 { "TCP_DENIED" } else { "TCP_TUNNEL" };
            a.add_access("api", access(&format!("CONNECT h{i}.org 443 {code} 1")));
        }
        assert_eq!((a.log_position(), a.following()), (Some(4), true));
        press(&mut a, "\t^^");
        a.add_access("api", access("CONNECT h5.org 443 TCP_TUNNEL 1"));
        assert_eq!((a.log_position(), a.following()), (Some(2), false));
        press(&mut a, "d");
        assert_eq!((a.shown().len(), a.log_position()), (3, Some(1)));
        press(&mut a, "vv");
        assert!(a.following());
        for _ in 0..MAX_LOG + 5 {
            a.add_access("api", access("CONNECT x.org 443 TCP_DENIED 1"));
        }
        assert_eq!(a.logs["api"].entries.len(), MAX_LOG);
    }
}
