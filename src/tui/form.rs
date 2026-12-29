// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! The form for a new instance.

use std::path::Path;

use ratatui::crossterm::event::KeyCode;

use crate::ui::{Fail, Res};
use crate::validate::{check_name, check_package, normalize_domain};

/// A tool whose image is built, and the settings it offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tool {
    pub name: String,
    pub settings: Vec<String>,
}

/// Where paddock runs: `~` and relative paths in the form refer to it.
#[derive(Clone, Debug, Default)]
pub struct Place {
    pub home: String,
    pub dir: String,
}

pub const LABELS: [&str; 6] = ["Tool", "Name", "Workspace", "Domains", "Packages", "Settings"];
const TOOL: usize = 0;
const NAME: usize = 1;
const WORKSPACE: usize = 2;
const DOMAINS: usize = 3;
const PACKAGES: usize = 4;
const SETTINGS: usize = 5;

#[derive(Clone, Debug)]
pub struct Form {
    /// By the numbers above.
    pub fields: [String; 6],
    pub focus: usize,
    pub error: String,
}

/// What a key did to the form.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    Close,
    Submit,
}

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split([' ', ',']).filter(|w| !w.is_empty())
}

impl Form {
    /// Suggests an instance for the current directory, unless that is $HOME.
    pub fn new(tool: &Tool, place: &Place) -> Self {
        let mut fields: [String; 6] = Default::default();
        fields[TOOL] = tool.name.clone();
        if place.dir != place.home {
            let base = Path::new(&place.dir).file_name().and_then(|n| n.to_str()).unwrap_or("");
            fields[NAME] = Some(base).filter(|n| check_name(n).is_ok()).unwrap_or("").into();
            fields[WORKSPACE] = place.dir.clone();
        }
        Form { fields, focus: NAME, error: String::new() }
    }

    pub fn key(&mut self, key: KeyCode, tools: &[Tool]) -> Outcome {
        let last = LABELS.len() - 1;
        match key {
            KeyCode::Esc => return Outcome::Close,
            KeyCode::Enter if self.focus == last => return Outcome::Submit,
            KeyCode::Enter | KeyCode::Tab | KeyCode::Down => {
                self.focus = (self.focus + 1).min(last)
            }
            KeyCode::BackTab | KeyCode::Up => self.focus = self.focus.saturating_sub(1),
            _ if self.focus == TOOL => {
                let n = tools.len().max(1);
                let i = tools.iter().position(|t| t.name == self.fields[TOOL]).unwrap_or(0);
                let i = match key {
                    KeyCode::Left => i + n - 1,
                    KeyCode::Right | KeyCode::Char(' ') => i + 1,
                    _ => i,
                };
                if let Some(t) = tools.get(i % n) {
                    self.fields[TOOL] = t.name.clone();
                }
            }
            _ => {
                super::app::edit(&mut self.fields[self.focus], key);
                self.error.clear();
            }
        }
        Outcome::Stay
    }

    /// What to know about the focused field.
    pub fn hint(&self, tools: &[Tool]) -> String {
        match self.focus {
            TOOL => "Left and Right choose; 'paddock build <tool>' adds more".into(),
            NAME => "e.g. web".into(),
            WORKSPACE => {
                "the directory the agent works in; it is created if it does not exist".into()
            }
            DOMAINS => "optional, e.g. pypi.org .example.com (with all subdomains)".into(),
            PACKAGES => "optional Arch packages, e.g. jq godot; built into an own image".into(),
            _ => {
                let offered = tools.iter().find(|t| t.name == self.fields[TOOL]);
                match offered.map(|t| t.settings.join(" ")).unwrap_or_default() {
                    s if s.is_empty() => "the tool has none".into(),
                    s => format!("optional; the tool offers: {s}"),
                }
            }
        }
    }

    /// The arguments of paddock that create the instance. On an error, the
    /// form shows it at its field.
    pub fn arguments(
        &mut self,
        tools: &[Tool],
        taken: &[&str],
        place: &Place,
    ) -> Option<Vec<String>> {
        let field = |i: usize| self.fields[i].trim();
        let check = |i: usize| -> Res<String> {
            let v = field(i);
            let list = |l: Res<Vec<String>>| l.map(|l| l.join(","));
            match i {
                NAME if taken.contains(&v) => Err(Fail::new(format!("there is a '{v}' already"))),
                NAME => check_name(v).map(|()| v.into()),
                WORKSPACE if v.is_empty() => Err(Fail::new("the workspace is missing")),
                WORKSPACE => {
                    let path = match v.strip_prefix('~') {
                        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                            format!("{}{rest}", place.home)
                        }
                        // An absolute path replaces the directory.
                        _ => Path::new(&place.dir).join(v).display().to_string(),
                    };
                    Ok(path)
                }
                DOMAINS => list(words(v).map(normalize_domain).collect()),
                PACKAGES => {
                    list(words(v).map(|p| check_package(p).map(|()| p.to_string())).collect())
                }
                SETTINGS => {
                    let offered = tools.iter().find(|t| t.name == field(TOOL));
                    let known =
                        |s: &str| offered.is_some_and(|t| t.settings.iter().any(|o| o == s));
                    let setting = |s: &str| match known(s) {
                        true => Ok(s.to_string()),
                        false => Err(Fail::new(format!("the tool has no setting '{s}'"))),
                    };
                    list(words(v).map(setting).collect())
                }
                _ => Ok(v.into()),
            }
        };
        let mut values = Vec::new();
        for i in 0..LABELS.len() {
            match check(i) {
                Ok(v) => values.push(v),
                Err(e) => {
                    (self.focus, self.error) = (i, e.msg.unwrap_or_default());
                    return None;
                }
            }
        }
        let mut args = vec!["create".to_string()];
        args.extend_from_slice(&values[..DOMAINS]);
        for (i, option) in [(DOMAINS, "domains"), (PACKAGES, "packages"), (SETTINGS, "settings")] {
            if !values[i].is_empty() {
                args.push(format!("--{option}={}", values[i]));
            }
        }
        Some(args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools() -> Vec<Tool> {
        [("claude", vec!["remote-control".to_string()]), ("codex", vec![])]
            .map(|(n, settings)| Tool { name: n.into(), settings })
            .into()
    }

    fn place(dir: &str) -> Place {
        Place { home: "/home/u".into(), dir: dir.into() }
    }

    #[test]
    fn suggestions_and_tool() {
        let fields = |dir| Form::new(&tools()[0], &place(dir)).fields;
        assert_eq!(fields("/home/u/src/web")[..3], ["claude", "web", "/home/u/src/web"]);
        assert_eq!(fields("/home/u/My Dir")[..3], ["claude", "", "/home/u/My Dir"]);
        assert_eq!(fields("/home/u")[..3], ["claude", "", ""]);
        let mut f = Form::new(&tools()[0], &place("/home/u"));
        f.key(KeyCode::Up, &tools());
        f.key(KeyCode::Left, &tools());
        assert_eq!(f.fields[TOOL], "codex");
        f.key(KeyCode::Right, &tools());
        assert_eq!(f.fields[TOOL], "claude");
    }

    #[test]
    fn arguments() {
        let args = |fields: [&str; 6]| {
            let mut f = Form::new(&tools()[0], &place("/srv/x"));
            f.fields = fields.map(String::from);
            f.arguments(&tools(), &["old"], &place("/srv/x")).ok_or(LABELS[f.focus])
        };
        assert_eq!(
            args(["claude", "a", "~/b c", "", "", ""]).unwrap(),
            ["create", "claude", "a", "/home/u/b c"]
        );
        assert_eq!(
            args(["claude", " a ", "-w", "B.org, .c.org", "jq go", "remote-control"]).unwrap(),
            [
                "create",
                "claude",
                "a",
                "/srv/x/-w",
                "--domains=b.org,.c.org",
                "--packages=jq,go",
                "--settings=remote-control"
            ]
        );
        assert_eq!(args(["claude", "a", "/w", "", "", ""]).unwrap()[3], "/w");
        for (fields, wrong) in [
            (["claude", "A b", "/w", "", "", ""], "Name"),
            (["claude", "old", "/w", "", "", ""], "Name"),
            (["claude", "a", " ", "", "", ""], "Workspace"),
            (["claude", "a", "/w", "http://x", "", ""], "Domains"),
            (["claude", "a", "/w", "", "-rf", ""], "Packages"),
            (["codex", "a", "/w", "", "", "remote-control"], "Settings"),
        ] {
            assert_eq!(args(fields), Err(wrong));
        }
    }
}
