// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! Configuration, data files, tool definitions and per-instance files.
//!
//! Shipped defaults (config, domains, Containerfiles, tool definitions) live
//! in the data dir. A file at the same relative path under the config dir
//! replaces the shipped one; `config` is merged key by key instead.

use std::collections::{BTreeSet, HashMap};
use std::env;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::fsutil::{self, atomic_write, subdirs};
use crate::sys;
use crate::ui::{Context, Fail, Res};
use crate::validate::{self, Item, check_setting_name, is_name, parse_list};

type Map = HashMap<String, String>;

/// Where paddock's files are, and the settings from `config`.
pub struct Ctx {
    pub home: PathBuf,
    pub config_dir: PathBuf,
    pub instances_dir: PathBuf,
    pub data_dir: Option<PathBuf>,
    cfg: Map,
}

/// What `paddock list` shows of an instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    pub name: String,
    pub state: String,
    pub tool: String,
    pub domains: usize,
    pub packages: usize,
    pub workspace: String,
}

/// A tool definition, tools/<tool>/tool.conf.
pub struct Tool {
    pub name: String,
    pub command: String,
    pub yolo_args: String,
    pub npm_package: String,
    pub protect_paths: Vec<ProtectPath>,
}

/// A name directly in the workspace that is mounted read-only in the agent.
/// A directory is created if missing; a file is protected only if it exists.
pub struct ProtectPath {
    pub name: String,
    pub is_dir: bool,
}

/// The path in variable `name`. A relative one is ignored, as the XDG
/// specification demands: in a workspace it would lead to files of the agent.
fn env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute())
}

pub fn exe_dir() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    Some(fs::canonicalize(&exe).unwrap_or(exe).parent()?.to_owned())
}

fn find_data_dir(home: &Path) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = env_path("PADDOCK_DATA_DIR").into_iter().collect();
    if let Some(d) = exe_dir() {
        dirs.push(d.join("share"));
        // <prefix>/bin/paddock -> <prefix>/share/paddock covers any install prefix.
        dirs.extend(d.parent().map(|p| p.join("share/paddock")));
        // <checkout>/target/[<triple>/]release/paddock -> <checkout>/share
        dirs.extend(
            d.ancestors()
                .find(|a| a.ends_with("target"))
                .and_then(Path::parent)
                .filter(|c| c.join("Cargo.toml").is_file())
                .map(|c| c.join("share")),
        );
    }
    dirs.push(
        env_path("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share")).join("paddock"),
    );
    dirs.push("/usr/local/share/paddock".into());
    dirs.push("/usr/share/paddock".into());
    dirs.into_iter().find(|d| d.join("config").is_file() && d.join("tools").is_dir())
}

/// Parses KEY=VALUE lines of file `f` into `kv`. Unknown keys are an error
/// unless `new_keys` is set.
fn parse_kv(f: &Path, kv: &mut Map, new_keys: bool) -> Res<()> {
    let text = fs::read(f).context(|| f.display().to_string())?;
    for (n, line) in String::from_utf8_lossy(&text).split('\n').enumerate() {
        let at = || format!("{}:{}", f.display(), n + 1);
        let line = line.split('#').next().unwrap_or_default().trim_matches(is_space);
        if line.is_empty() {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else { die!("{}: expected KEY=VALUE", at()) };
        if key.is_empty() || !key.bytes().all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_')) {
            die!("{}: invalid key '{key}'", at());
        }
        if !new_keys && !kv.contains_key(key) {
            die!("{}: unknown setting '{key}'", at());
        }
        kv.insert(key.into(), val.into());
    }
    Ok(())
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t'..='\r')
}

/// Merges KEY=VALUE lines of env file `f` into `env`, which keeps the order.
/// Like podman's --env-file, but a line without '=' (which podman would take
/// from the host) is an error.
fn merge_env_file(f: &Path, env: &mut Vec<(String, String)>) -> Res<()> {
    let text = fs::read(f).context(|| f.display().to_string())?;
    let Ok(text) = String::from_utf8(text) else { die!("{}: not valid UTF-8", f.display()) };
    for (n, line) in text.split('\n').enumerate() {
        let start = line.trim_start_matches(is_space);
        if start.is_empty() || start.starts_with('#') {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            die!("{}:{}: expected KEY=VALUE", f.display(), n + 1)
        };
        if key.is_empty()
            || key.as_bytes()[0].is_ascii_digit()
            || !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            die!("{}:{}: invalid variable name '{key}'", f.display(), n + 1);
        }
        match env.iter_mut().find(|(k, _)| k == key) {
            Some(e) => e.1 = val.into(),
            None => env.push((key.into(), val.into())),
        }
    }
    Ok(())
}

impl Ctx {
    /// Finds the directories. Creates and checks nothing, so `data_dir` may
    /// be missing and `config` is not loaded.
    pub fn locate() -> Res<Self> {
        let Some(home) = env_path("HOME") else { die!("HOME is not set to an absolute path") };
        if env::var_os("PADDOCK_DATA_DIR")
            .is_some_and(|d| !d.is_empty() && Path::new(&d).is_relative())
        {
            die!("PADDOCK_DATA_DIR must be an absolute path");
        }
        let config_dir =
            env_path("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config")).join("paddock");
        Ok(Ctx {
            instances_dir: config_dir.join("instances"),
            data_dir: find_data_dir(&home),
            home,
            config_dir,
            cfg: Map::new(),
        })
    }

    /// Creates the config dir and loads `config`.
    pub fn init(&mut self) -> Res<()> {
        let dir = &self.config_dir;
        sys::set_umask(0o077);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.instances_dir)
            .and_then(|()| fs::set_permissions(dir, fs::Permissions::from_mode(0o700)))
            .context(|| format!("cannot create {}", dir.display()))?;
        sys::set_umask(0o022);
        self.load_config()
    }

    pub fn load_config(&mut self) -> Res<()> {
        let mut cfg = Map::new();
        parse_kv(&self.data_dir()?.join("config"), &mut cfg, true)?;
        // agents_md is no longer used; accepted so that old configs still load.
        cfg.entry("agents_md".into()).or_default();
        let user = self.config_dir.join("config");
        if user.is_file() {
            parse_kv(&user, &mut cfg, false)?;
        }
        self.cfg = cfg;
        if !self.cfg("agents_md").is_empty() {
            warn!(
                "config: agents_md is no longer used (paddock does not write AGENTS.md into workspaces); remove it from {}",
                user.display()
            );
        }
        if !matches!(self.cfg("relabel"), "" | "z" | "Z") {
            die!("config: relabel must be empty, 'z' or 'Z'");
        }
        for k in ["stop_on_exit", "mascot", "mouse", "bell"] {
            if !matches!(self.cfg(k), "yes" | "no") {
                die!("config: {k} must be 'yes' or 'no'");
            }
        }
        for k in ["agent_pids_limit", "proxy_pids_limit", "split_width"] {
            if !self.cfg(k).bytes().all(|c| c.is_ascii_digit()) {
                die!("config: {k} must be a number or empty");
            }
        }
        Ok(())
    }

    /// Value of a key of `config`; empty if unset.
    pub fn cfg(&self, key: &str) -> &str {
        self.cfg.get(key).map_or("", String::as_str)
    }

    /// `opts` for a podman -v argument, plus the SELinux relabel flag.
    pub fn mount_opt(&self, opts: &str) -> String {
        match self.cfg("relabel") {
            "" => opts.into(),
            r => format!("{opts},{r}"),
        }
    }

    pub fn data_dir(&self) -> Res<&Path> {
        self.data_dir.as_deref().ok_or_else(|| {
            Fail::new("paddock data dir not found (set PADDOCK_DATA_DIR or install share/ to ~/.local/share/paddock)")
        })
    }

    /// Path of a data file: the user's override if present, else the shipped
    /// file, if there is one.
    pub fn data_file(&self, rel: &str) -> Option<PathBuf> {
        [Some(&self.config_dir), self.data_dir.as_ref()]
            .into_iter()
            .flatten()
            .map(|d| d.join(rel))
            .find(|p| p.is_file())
    }

    // -------------------------------------------------------------- tools --

    fn images_file(&self) -> PathBuf {
        self.config_dir.join("images")
    }

    /// Built image version of a tool, from <config dir>/images (tool=version).
    pub fn tool_version(&self, tool: &str) -> Option<String> {
        let text = fs::read_to_string(self.images_file()).ok()?;
        text.lines()
            .filter_map(|l| l.strip_prefix(tool)?.strip_prefix('='))
            .next_back()
            .filter(|v| !v.is_empty())
            .map(Into::into)
    }

    pub fn set_tool_version(&self, tool: &str, version: &str) -> Res<()> {
        let old = fs::read_to_string(self.images_file()).unwrap_or_default();
        let prefix = format!("{tool}=");
        let mut text: String =
            old.lines().filter(|l| !l.starts_with(&prefix)).map(|l| format!("{l}\n")).collect();
        text.push_str(&format!("{tool}={version}\n"));
        atomic_write(&self.images_file(), text.as_bytes())
    }

    /// Tools with a tool.conf in the data dir or the config dir.
    pub fn list_tools(&self) -> Vec<String> {
        let mut found = BTreeSet::new();
        for d in self.data_dir.iter().chain([&self.config_dir]) {
            let d = d.join("tools");
            for t in subdirs(&d, false) {
                if d.join(&t).join("tool.conf").is_file() {
                    found.insert(t.to_string_lossy().into_owned());
                }
            }
        }
        found.into_iter().collect()
    }

    pub fn load_tool(&self, name: &str) -> Res<Tool> {
        if !is_name(name) || matches!(name, "base" | "proxy" | "inst") {
            die!("invalid tool name '{name}'");
        }
        let Some(f) = self.data_file(&format!("tools/{name}/tool.conf")) else {
            die!("unknown tool '{name}' (available: {})", self.list_tools().join(" "))
        };
        let mut kv: Map = ["command", "yolo_args", "npm_package", "protect_paths"]
            .map(|k| (k.to_string(), String::new()))
            .into();
        parse_kv(&f, &mut kv, false)?;
        let mut take = |k| kv.remove(k).unwrap_or_default();
        let command = take("command");
        if command.is_empty() {
            die!("{}: command is required", f.display());
        }
        let mut protect_paths = Vec::new();
        for p in take("protect_paths").split_ascii_whitespace() {
            let name = p.strip_suffix('/').unwrap_or(p);
            // One top-level name: a mount point cannot be renamed, but the
            // agent could rename a parent directory of a deeper one and put
            // its own in place.
            if name.is_empty()
                || matches!(name, "." | ".." | ".git")
                || !name.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            {
                die!(
                    "{}: invalid protect_paths entry '{p}' (a file or dir/ directly in the workspace, not .git)",
                    f.display()
                );
            }
            protect_paths.push(ProtectPath { name: name.into(), is_dir: p.ends_with('/') });
        }
        Ok(Tool {
            name: name.into(),
            command,
            yolo_args: take("yolo_args"),
            npm_package: take("npm_package"),
            protect_paths,
        })
    }

    // Tool settings: tools/<tool>/settings/<setting>.env holds KEY=VALUE lines
    // applied over tools/<tool>/env when the setting is on for an instance
    // (instances/<name>/settings.txt). Its first comment line describes it.

    /// Settings a tool offers, from the data dir and the config dir.
    pub fn list_settings(&self, tool: &str) -> Vec<String> {
        let mut found = BTreeSet::new();
        for d in self.data_dir.iter().chain([&self.config_dir]) {
            let d = d.join("tools").join(tool).join("settings");
            for e in fs::read_dir(d).into_iter().flatten().flatten() {
                let f = e.file_name();
                let name = f.to_str().and_then(|f| f.strip_suffix(".env"));
                found.extend(name.filter(|n| is_name(n)).map(String::from));
            }
        }
        found.into_iter().collect()
    }

    fn setting_file(&self, tool: &str, setting: &str) -> Option<PathBuf> {
        self.data_file(&format!("tools/{tool}/settings/{setting}.env"))
    }

    pub fn setting_description(&self, tool: &str, setting: &str) -> String {
        let text = self.setting_file(tool, setting).and_then(|f| fs::read_to_string(f).ok());
        text.iter()
            .flat_map(|t| t.lines())
            .find_map(|l| l.strip_prefix('#'))
            .map_or("", |l| l.trim_start_matches(is_space))
            .into()
    }

    /// Fails unless the tool offers the setting.
    pub fn require_setting(&self, tool: &str, setting: &str) -> Res<()> {
        check_setting_name(setting)?;
        if self.setting_file(tool, setting).is_none() {
            die!(
                "tool '{tool}' has no setting '{setting}' (available: {})",
                self.list_settings(tool).join(" ")
            );
        }
        Ok(())
    }

    // ---------------------------------------------------------- instances --

    /// An instance by its name, which must be valid; it need not exist.
    pub fn instance(&self, name: &str) -> Res<Instance<'_>> {
        validate::check_name(name)?;
        Ok(Instance { ctx: self, name: name.into(), dir: self.instances_dir.join(name) })
    }

    pub fn existing_instance(&self, name: &str) -> Res<Instance<'_>> {
        let i = self.instance(name)?;
        if !i.dir.is_dir() {
            die!("no such instance '{name}' (see 'paddock list')");
        }
        Ok(i)
    }

    /// Names of the configured instances, sorted.
    pub fn configured_instances(&self) -> Vec<String> {
        subdirs(&self.instances_dir, false)
            .into_iter()
            .filter_map(|n| n.into_string().ok())
            .filter(|n| is_name(n))
            .collect()
    }
}

/// An instance and its files in <config dir>/instances/<name>.
pub struct Instance<'a> {
    pub ctx: &'a Ctx,
    pub name: String,
    pub dir: PathBuf,
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v.dedup();
    v
}

/// Entries of a list file; none if the file does not exist.
pub fn read_list(f: &Path, item: Item) -> Res<Vec<String>> {
    if !f.is_file() {
        return Ok(Vec::new());
    }
    let text = fs::read(f).context(|| f.display().to_string())?;
    match parse_list(&text, &f.display().to_string(), item) {
        (_, Some(e)) => Err(e),
        (l, None) => Ok(l),
    }
}

impl Instance<'_> {
    pub fn agent(&self) -> String {
        format!("pd-{}-agent", self.name)
    }
    pub fn proxy(&self) -> String {
        format!("pd-{}-proxy", self.name)
    }
    pub fn int_net(&self) -> String {
        format!("pd-{}-int", self.name)
    }
    pub fn ext_net(&self) -> String {
        format!("pd-{}-ext", self.name)
    }
    pub fn home_vol(&self) -> String {
        format!("pd-{}-home", self.name)
    }

    /// Marker of an instance started with `paddock start`: it keeps running
    /// after the last attach/shell session ends. Removed when the instance
    /// stops, and when attach/shell start it.
    pub fn keep_marker(&self) -> PathBuf {
        self.dir.join("keep-running")
    }

    /// The instance's workspace as recorded, not checked.
    pub fn recorded_workspace(&self) -> Option<PathBuf> {
        fsutil::read_path_file(&self.dir.join("workspace"))
    }

    pub fn tool_name(&self) -> Res<String> {
        let Some(t) = fsutil::read_line_file(&self.dir.join("tool")) else {
            die!("instance '{}' has no tool file", self.name)
        };
        let t = String::from_utf8_lossy(&t).into_owned();
        if !is_name(&t) {
            die!("instance '{}' has an invalid tool '{t}'", self.name);
        }
        Ok(t)
    }

    pub fn load_tool(&self) -> Res<Tool> {
        self.ctx.load_tool(&self.tool_name()?)
    }

    pub fn file(&self, item: Item) -> PathBuf {
        self.dir.join(match item {
            Item::Domain => "domains.txt",
            Item::Package => "packages.txt",
            Item::Setting => "settings.txt",
        })
    }

    /// The instance's own domains, in file order.
    pub fn domains(&self) -> Res<Vec<String>> {
        read_list(&self.file(Item::Domain), Item::Domain)
    }

    /// Extra pacman packages, sorted and unique.
    pub fn packages(&self) -> Res<Vec<String>> {
        read_list(&self.file(Item::Package), Item::Package).map(sorted)
    }

    /// Tool settings that are on, sorted and unique.
    pub fn settings(&self) -> Res<Vec<String>> {
        read_list(&self.file(Item::Setting), Item::Setting).map(sorted)
    }

    /// Summary for the given states of the agent and the proxy container.
    pub fn summary(&self, agent: &str, proxy: &str) -> Summary {
        let partial = agent != proxy && (agent == "running" || proxy == "running");
        // Entries before the first invalid one.
        let entries = |item| {
            let text = fs::read(self.file(item)).unwrap_or_default();
            parse_list(&text, "", item).0
        };
        Summary {
            name: self.name.clone(),
            state: if partial { "partial" } else { agent }.into(),
            tool: self.tool_name().unwrap_or("?".into()),
            domains: entries(Item::Domain).len(),
            packages: sorted(entries(Item::Package)).len(),
            workspace: self.recorded_workspace().map_or("?".into(), |w| w.display().to_string()),
        }
    }

    /// First line of the list file for `item`.
    pub fn list_header(&self, item: Item) -> String {
        let n = &self.name;
        match item {
            Item::Domain => {
                format!("# extra domains for instance {n} (example.com or .example.com)\n")
            }
            Item::Package => {
                format!("# extra pacman packages for instance {n}, built into its own image\n")
            }
            Item::Setting => format!(
                "# tool settings that are on for instance {n} (see paddock settings {n} list)\n"
            ),
        }
    }

    pub fn write_list(&self, item: Item, entries: &[String]) -> Res<()> {
        let mut text = self.list_header(item);
        for e in sorted(entries.to_vec()) {
            text.push_str(&e);
            text.push('\n');
        }
        atomic_write(&self.file(item), text.as_bytes())
    }

    /// Environment of the agent as KEY=VALUE: tools/<tool>/env with the
    /// instance's settings applied; variables left empty are not set.
    pub fn tool_env(&self) -> Res<Vec<String>> {
        let (ctx, name, tool) = (self.ctx, &self.name, self.tool_name()?);
        let mut env = Vec::new();
        if let Some(f) = ctx.data_file(&format!("tools/{tool}/env")) {
            merge_env_file(&f, &mut env)?;
        }
        for s in self.settings()? {
            let Some(f) = ctx.setting_file(&tool, &s) else {
                die!(
                    "instance '{name}' has setting '{s}', which tool '{tool}' does not offer; remove it with 'paddock settings {name} off {s}'"
                )
            };
            merge_env_file(&f, &mut env)?;
        }
        Ok(env
            .into_iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| format!("{k}={v}"))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_values() {
        let t = fsutil::TempDir::new().unwrap();
        let f = t.0.join("c");
        let parse = |s: &str| {
            fs::write(&f, s).unwrap();
            let mut m = Map::from([("a".into(), String::new())]);
            parse_kv(&f, &mut m, false).map(|()| m["a"].clone()).map_err(|e| e.msg.unwrap())
        };
        assert_eq!(parse(" # x\n\n  a= b=c d  # y").unwrap(), " b=c d");
        assert!(parse("a").unwrap_err().ends_with(":1: expected KEY=VALUE"));
        assert!(parse("\nb=1").unwrap_err().ends_with(":2: unknown setting 'b'"));
        assert!(parse("a =1").unwrap_err().ends_with(":1: invalid key 'a '"));
    }

    #[test]
    fn env_files() {
        let t = fsutil::TempDir::new().unwrap();
        let f = t.0.join("e");
        let mut env = vec![("A".to_string(), "1".to_string()), ("B".into(), "2".into())];
        fs::write(&f, "# c\n  # d\nC=x # y \nA=\n").unwrap();
        merge_env_file(&f, &mut env).unwrap();
        let kv: Vec<String> = env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        assert_eq!(kv, ["A=", "B=2", "C=x # y "]);
        for bad in ["PATH", "1A=x", " A=x", "=x"] {
            fs::write(&f, bad).unwrap();
            assert!(merge_env_file(&f, &mut env).is_err(), "{bad}");
        }
    }
}
