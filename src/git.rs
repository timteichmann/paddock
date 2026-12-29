// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! Protecting the workspace's .git, and warnings about what the read-only
//! mounts cannot cover.
//!
//! git on the host runs commands from .git/config (core.fsmonitor, core.pager,
//! filters, ...) and .git/hooks. Host git is therefore never run on the
//! workspace: its files are parsed here.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};

use crate::config::{Ctx, Instance};
use crate::fsutil::{
    Untrusted, atomic_write, exists_or_link, is_below, is_symlink, normalize, read_untrusted,
    resolve, subdirs,
};
use crate::podman;
use crate::protect::workspace_mount;
use crate::quote::quote;
use crate::ui::{Context, Res};

/// Content of the .git/commondir that paddock creates: the git dir itself.
const OWN_COMMONDIR: &[u8] = b".\n";
/// Largest config, todo or commondir file that is read.
pub const MAX_SMALL: u64 = 16 << 20;
/// Largest packed-refs or alternates file that is read.
const MAX_LARGE: u64 = 512 << 20;

fn quote_path(p: &Path) -> String {
    quote(p.as_os_str().as_bytes())
}

fn is_blank(c: u8) -> bool {
    c == b' ' || c == b'\t'
}

fn is_space(c: &u8) -> bool {
    matches!(c, b' ' | b'\t'..=b'\r')
}

fn trim(mut s: &[u8], blank: impl Fn(&u8) -> bool) -> &[u8] {
    while let [first, rest @ ..] = s
        && blank(first)
    {
        s = rest;
    }
    while let [rest @ .., last] = s
        && blank(last)
    {
        s = rest;
    }
    s
}

/// Like git, for a path in a file.
pub fn trim_newlines(b: &[u8]) -> &[u8] {
    trim(b, |c| matches!(c, b'\n' | b'\r'))
}

fn read_config(f: &Path) -> Vec<u8> {
    match read_untrusted(f, MAX_SMALL) {
        Untrusted::Data(b) => b,
        _ => Vec::new(),
    }
}

/// True if a repository config enables extensions.worktreeConfig.
fn enables_worktree_config(config: &[u8]) -> bool {
    config.split(|&b| b == b'\n').any(|l| {
        let Some(eq) = l.iter().position(|&b| b == b'=') else {
            return false;
        };
        let val = trim(&l[eq + 1..], is_space);
        trim(&l[..eq], is_space).eq_ignore_ascii_case(b"worktreeconfig")
            && [&b"true"[..], b"yes", b"on", b"1"].iter().any(|v| val.eq_ignore_ascii_case(v))
    })
}

fn git_worktree_config(git: &Path) -> bool {
    enables_worktree_config(&read_config(&git.join("config")))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathKey {
    HooksPath,
    IncludePath,
}

/// Length of a section header at the start of `line`: `[name]`,
/// `[name "sub section"]` with backslash escapes in the quotes.
fn header_len(line: &[u8]) -> Option<usize> {
    if line.first() != Some(&b'[') {
        return None;
    }
    let mut i = 1 + line[1..].iter().position(|b| matches!(b, b']' | b'"'))?;
    if line[i] == b'"' {
        i += 1;
        while *line.get(i)? != b'"' {
            i += if line[i] == b'\\' { 2 } else { 1 };
        }
        i += 1;
        while is_blank(*line.get(i)?) {
            i += 1;
        }
    }
    (*line.get(i)? == b']').then_some(i + 1)
}

/// Each core.hooksPath, include.path and includeIf.*.path in a git config
/// file. Line continuations are not supported.
fn config_paths(config: &[u8]) -> Vec<(PathKey, Vec<u8>)> {
    let mut found = Vec::new();
    let mut section = Vec::new();
    for line in config.split(|&b| b == b'\n') {
        let mut line = line.trim_ascii_start();
        if let Some(n) = header_len(line) {
            let name = &line[1..n - 1];
            let end = name.iter().position(|b| b" \t\".".contains(b)).unwrap_or(name.len());
            section = name[..end].to_ascii_lowercase();
            line = line[n..].trim_ascii_start();
        }
        let Some(eq) = line.iter().position(|&b| b == b'=') else {
            continue;
        };
        if matches!(line[0], b'#' | b';') {
            continue;
        }
        let key: Vec<u8> =
            line[..eq].iter().filter(|b| !is_blank(**b)).map(u8::to_ascii_lowercase).collect();
        let key = match (section.as_slice(), key.as_slice()) {
            (b"core", b"hookspath") => PathKey::HooksPath,
            (b"include" | b"includeif", b"path") => PathKey::IncludePath,
            _ => continue,
        };
        let val = config_value(&line[eq + 1..]);
        if !val.is_empty() {
            found.push((key, val));
        }
    }
    found
}

/// Each path that the config of git dir `g` names, used in directory `worktree`, with the
/// file it is in.
pub fn config_targets(home: &Path, g: &Path, worktree: &Path) -> Vec<(PathBuf, PathKey, PathBuf)> {
    let mut files = vec![g.join("config")];
    if git_worktree_config(g) {
        files.push(g.join("config.worktree"));
    }
    let mut found = Vec::new();
    for f in files {
        for (key, val) in config_paths(&read_config(&f)) {
            let val = PathBuf::from(OsString::from_vec(val));
            let path = if let Ok(rest) = val.strip_prefix("~") {
                home.join(rest)
            } else if key == PathKey::HooksPath {
                // Relative to the worktree; include.path to the file.
                worktree.join(val)
            } else {
                g.join(val)
            };
            found.push((f.clone(), key, path));
        }
    }
    found
}

/// A config value without quotes, escapes and trailing comment.
fn config_value(raw: &[u8]) -> Vec<u8> {
    let raw = trim(raw, |b| matches!(b, b' ' | b'\t' | b'\r'));
    let mut val = Vec::new();
    let mut quoted = false;
    let mut bytes = raw.iter();
    while let Some(&c) = bytes.next() {
        match c {
            b'\\' => val.extend(bytes.next()),
            b'"' => quoted = !quoted,
            b'#' | b';' if !quoted => {
                while val.last().is_some_and(|b| is_blank(*b)) {
                    val.pop();
                }
                break;
            }
            _ => val.push(c),
        }
    }
    val
}

/// True if a rebase todo list has an exec line.
pub fn has_exec(todo: &[u8]) -> bool {
    todo.split(|&b| b == b'\n').any(|l| {
        let word = l.trim_ascii_start().split(is_space).next().unwrap_or_default();
        word == b"x" || word == b"exec"
    })
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Runs find in `dir`; true if it prints anything.
fn finds(dir: &Path, tests: &[&str]) -> bool {
    let o = Command::new("find")
        .arg(dir)
        .args(tests)
        .args(["-print", "-quit"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    o.is_ok_and(|o| !o.stdout.is_empty())
}

/// Checksum of objects/info/alternates in a git dir, "none" without one. git
/// reads objects from the directories it names, also other repositories on
/// the host. It cannot be mounted read-only: the agent can rename
/// objects/info, which must stay writable for gc, and create a new one. So
/// start/stop compare it with the state when the containers were created.
fn alternates_sum(git: &Path) -> String {
    match read_untrusted(&git.join("objects/info/alternates"), MAX_LARGE) {
        Untrusted::Missing => "none".into(),
        Untrusted::Bad => "unreadable".into(),
        Untrusted::Data(b) => Sha256::digest(&b).iter().map(|b| format!("{b:02x}")).collect(),
    }
}

/// True if commondir in a git dir names the git dir itself, as paddock writes it:
/// git then reads config and hooks from where it does without the file.
fn has_own_commondir(git: &Path) -> bool {
    let f = git.join("commondir");
    !is_symlink(&f)
        && matches!(read_untrusted(&f, MAX_SMALL), Untrusted::Data(b) if trim(&b, |c| *c == b'\n') == b".")
}

/// What the agent can hide from or show to git on the host, relative to a workspace.
#[derive(Default)]
pub struct Found {
    /// Repositories: .git entries (directories or files) and directories git takes
    /// for a repository without one. "" is the workspace itself, without its .git.
    pub nested: Vec<PathBuf>,
    /// Directories that can be entered but not listed: what is in them stays
    /// hidden from this search, but git finds it by its name.
    pub unlisted: Vec<PathBuf>,
    /// Linked worktrees and submodules, in .git.
    pub own: Vec<PathBuf>,
}

/// True if git may take `d`, which has a HEAD, for a repository: with objects and
/// refs, or with commondir. Of any type, as git only asks whether it may enter them,
/// which is also true for a file that can be executed.
fn is_repo(d: &Path) -> bool {
    let has = |name| exists_or_link(&d.join(name));
    has("objects") && has("refs") || has("commondir")
}

/// Searches workspace `ws`, also its .git, but not what lies inside of others.
pub fn search(ws: &Path) -> Found {
    let mut found = Found::default();
    search_dir(ws, Path::new(""), &mut found);
    let git = Path::new(".git");
    let g = ws.join(git);
    if g.is_dir() && !is_symlink(&g) {
        search_dir(ws, git, &mut found);
    }
    // find has them in the order of the file system, which can change.
    for l in [&mut found.nested, &mut found.unlisted, &mut found.own] {
        l.sort();
    }
    found
}

/// Repositories in .git that belong there: linked worktrees and submodules. Other
/// checks look at them.
fn is_own(d: &Path) -> bool {
    let is_worktree = |p: &Path| p.parent() == Some(Path::new(""));
    d.strip_prefix(".git/worktrees").is_ok_and(is_worktree) || d.starts_with(".git/modules")
}

/// Searches `top` in workspace `ws`, but not in any .git below.
fn search_dir(ws: &Path, top: &Path, found: &mut Found) {
    let dir = if top.as_os_str().is_empty() { ws.to_owned() } else { ws.join(top) };
    // find does not start with it.
    if fs::read_dir(&dir).is_err() {
        found.unlisted.push(if top.as_os_str().is_empty() { "." } else { ".git" }.into());
    }
    // find copes with trees too deep for path-based calls. What it prints begins with
    // a letter for the kind.
    let child = Command::new("find")
        .arg(&dir)
        .args(["-mindepth", "1"])
        .args(["-type", "d", "-executable", "!", "-readable", "-printf", "u%P\\0", ","])
        .args(["-name", ".git", "-printf", "g%P\\0", "-prune", "-o"])
        .args(["-name", "HEAD", "-printf", "h%P\\0"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        found.unlisted.push(".".into());
        return;
    };
    for p in child.stdout.take().into_iter().flat_map(|o| BufReader::new(o).split(0)).flatten() {
        let Some((kind, p)) = p.split_first() else { continue };
        let p = top.join(OsStr::from_bytes(p));
        match kind {
            b'u' => found.unlisted.push(p),
            b'g' if p != Path::new(".git") => found.nested.push(p),
            b'h' => {
                let d = p.parent().unwrap_or(Path::new(""));
                if is_own(d) {
                    found.own.push(d.into());
                } else if d != Path::new(".git") && is_repo(&ws.join(d)) {
                    found.nested.push(d.into());
                }
            }
            _ => {}
        }
    }
    let _ = child.wait();
}

/// Up to 5 paths and "..." if there are more. The agent chooses the names, hence the
/// quoting.
fn some(paths: &[PathBuf]) -> String {
    let shown = |p: &PathBuf| if p.as_os_str().is_empty() { ".".into() } else { quote_path(p) };
    let mut l: Vec<String> = paths.iter().take(5).map(shown).collect();
    if paths.len() > 5 {
        l.push("...".into());
    }
    l.join(" ")
}

impl Ctx {
    /// podman arguments that mount .git/config, .git/hooks and .git/info
    /// read-only in the agent, so it can commit but not change what host git
    /// runs, and labels that record it. .git itself is mounted too: a mount
    /// point cannot be renamed or replaced, so the agent cannot swap in a
    /// different .git. A .git file (worktree, submodule) is mounted read-only.
    pub fn git_args(&self, ws: &Path) -> Res<Vec<OsString>> {
        let g = ws.join(".git");
        let shown = g.display();
        let mut args: Vec<OsString> = Vec::new();
        let mut labels = vec!["paddock.git=protected".to_string()];
        let ro = self.mount_opt("ro,bind");
        let mut mount = |src: &Path, rel: &str, opts: &str| {
            args.push("-v".into());
            args.push(workspace_mount(src, rel, opts));
        };
        if is_symlink(&g) {
            warn!("{shown} is a symlink; it is not protected");
            return Ok(args);
        }
        if g.is_file() {
            mount(&g, ".git", &ro);
        } else if g.is_dir() {
            let (config, hooks, info) = (g.join("config"), g.join("hooks"), g.join("info"));
            let alternates = format!("paddock.git-alternates={}", alternates_sum(&g));
            if is_symlink(&config) || is_symlink(&hooks) || !config.is_file() {
                warn!(
                    "{shown}/config or {shown}/hooks is a symlink or missing; .git is not protected"
                );
                return Ok(vec!["--label".into(), alternates.into()]);
            }
            let mkdir = |p: &Path| {
                fs::create_dir_all(p).context(|| format!("cannot create {}", p.display()))
            };
            mkdir(&hooks)?;
            mount(&g, ".git", &self.mount_opt("bind"));
            mount(&config, ".git/config", &ro);
            mount(&hooks, ".git/hooks", &ro);
            // With extensions.worktreeConfig, git also reads .git/config.worktree.
            let wt = g.join("config.worktree");
            let mut mount_wt = false;
            if git_worktree_config(&g) {
                if is_symlink(&wt) {
                    warn!("{} is a symlink; it is not protected", wt.display());
                } else {
                    if !wt.exists() {
                        File::create(&wt).context(|| format!("cannot create {}", wt.display()))?;
                    }
                    mount_wt = true;
                }
            }
            // info/exclude can hide files from git status, info/grafts rewrite
            // the history git shows, info/attributes pick filter and diff drivers.
            let mount_info = !is_symlink(&info);
            if mount_info {
                mkdir(&info)?;
                mount(&info, ".git/info", &ro);
                // repack (gc) would write info/refs, which only dumb HTTP serving needs.
                for e in [
                    "GIT_CONFIG_COUNT=1",
                    "GIT_CONFIG_KEY_0=repack.updateServerInfo",
                    "GIT_CONFIG_VALUE_0=false",
                ] {
                    args.push("-e".into());
                    args.push(e.into());
                }
            } else {
                warn!("{} is a symlink; it is not protected", info.display());
            }
            // With commondir, git reads config and hooks from another directory.
            // It cannot be kept from being created, but be there already.
            let common = g.join("commondir");
            if !exists_or_link(&common) {
                atomic_write(&common, OWN_COMMONDIR)?;
            }
            if has_own_commondir(&g) {
                args.push("-v".into());
                args.push(workspace_mount(&common, ".git/commondir", &ro));
                labels.push("paddock.git-commondir=protected".into());
            } else {
                warn!("{} names another directory; it is not protected", common.display());
            }
            if mount_wt {
                args.push("-v".into());
                args.push(workspace_mount(&wt, ".git/config.worktree", &ro));
                labels.push("paddock.git-worktree-config=protected".into());
            }
            if mount_info {
                labels.push("paddock.git-info=protected".into());
            }
            labels.push(alternates);
        } else {
            return Ok(args);
        }
        for l in labels {
            args.push("--label".into());
            args.push(l.into());
        }
        Ok(args)
    }

    /// Warns about hooks directories and config files that the git config of
    /// a workspace names in the workspace, outside what is mounted read-only.
    fn git_path_warnings(&self, ws: &Path, warn: &mut dyn FnMut(String)) {
        let g = ws.join(".git");
        let (hooks, info) = (g.join("hooks"), g.join("info"));
        for (f, key, path) in config_targets(&self.home, &g, ws) {
            // As written and with symlinks resolved: the agent can replace
            // a symlink in the workspace, and a path elsewhere can lead
            // back into it.
            let (Ok(named), Ok(real)) = (normalize(&path), resolve(&path)) else {
                continue;
            };
            let writable = |p: &&PathBuf| {
                let protected = **p == hooks || is_below(p, &hooks) || is_below(p, &info);
                !protected && (**p == *ws || is_below(p, ws))
            };
            if let Some(p) = [&named, &real].into_iter().find(writable) {
                let (key, what) = match key {
                    PathKey::HooksPath => ("core.hooksPath", "the hooks in it"),
                    PathKey::IncludePath => ("include.path", "commands configured there"),
                };
                warn(format!(
                    "{key} in {} names {}, which the agent can write; git on the host runs {what}. Check it before using git there",
                    f.display(),
                    quote_path(p)
                ));
            }
        }
    }
}

impl Instance<'_> {
    /// Label of the agent container, empty if missing.
    pub fn agent_label(&self, label: &str) -> String {
        let format = format!("{{{{index .Config.Labels \"{label}\"}}}}");
        podman::capture(&["container", "inspect", "--format", &format, &self.agent()])
            .map_or(String::new(), |s| s.trim_end_matches('\n').into())
    }

    /// Before the agent starts: podman cannot start without the file it mounts.
    pub fn restore_commondir(&self, ws: &Path) -> Res<()> {
        let common = ws.join(".git/commondir");
        if self.agent_label("paddock.git-commondir") == "protected" && !exists_or_link(&common) {
            atomic_write(&common, OWN_COMMONDIR)?;
        }
        Ok(())
    }

    /// Warnings about git state in workspace `ws` that the mounts cannot
    /// cover: git on the host would run commands configured there.
    pub fn git_warnings(&self, ws: &Path, warn: &mut dyn FnMut(String)) {
        let name = &self.name;
        let shown_ws = ws.display();
        // Nested repositories: also submodule checkouts, whose .git is a file
        // the agent can point anywhere, and repositories without a .git, which
        // git uses when it runs in them, e.g. from a shell prompt. `git status`
        // or `git add` in the workspace runs git in each submodule the index
        // lists, with that repository's config.
        let found = search(ws);
        if !found.unlisted.is_empty() {
            let dirs = some(&found.unlisted);
            warn(format!(
                "directories in {shown_ws} that cannot be listed ({dirs}): a git repository in them stays hidden from this check, but git on the host can run what is configured there. Make them readable (chmod u+r) and check again before using git there"
            ));
        }
        if !found.nested.is_empty() {
            let nested = some(&found.nested);
            warn(format!(
                "nested git repositories in {shown_ws} ({nested}): their config and hooks are writable by the agent, and git on the host runs them, also from 'git status' in {shown_ws}. See 'Git' in the paddock README before using git there"
            ));
        }
        let g = ws.join(".git");
        let shown = g.display();
        if !exists_or_link(&g) {
            return;
        }
        let protected = |label: &str| self.agent_label(label) == "protected";
        let git_protected = protected("paddock.git");
        if !git_protected {
            warn(format!(
                "{shown} is not mounted read-only in '{name}' (created after the instance?); run 'paddock recreate {name}' to protect it"
            ));
        }
        if !g.is_dir() {
            return;
        }
        if git_protected && !protected("paddock.git-info") {
            warn(format!(
                "{shown}/info is not mounted read-only in '{name}' (created by an older paddock?); run 'paddock recreate {name}' to protect it"
            ));
        }
        self.ctx.git_path_warnings(ws, warn);

        // The agent can also create worktrees whose name starts with a dot.
        let worktrees: Vec<PathBuf> = subdirs(&g.join("worktrees"), true)
            .iter()
            .map(|d| g.join("worktrees").join(d))
            .collect();

        // A planted rebase runs its exec lines on 'git rebase --continue' (also
        // the Continue button of an editor). Linked worktrees rebase in their dir.
        for d in [&g].into_iter().chain(&worktrees) {
            let todo = d.join("rebase-merge/git-rebase-todo");
            let what = match read_untrusted(&todo, MAX_SMALL) {
                Untrusted::Data(b) if has_exec(&b) => "has exec lines",
                // e.g. a FIFO: what git reads there cannot be checked.
                Untrusted::Bad => "cannot be read and may have exec lines",
                _ => continue,
            };
            warn(format!(
                "{} {what}; 'git rebase --continue' on the host runs them as commands. Check them, or run 'git rebase --abort'",
                quote_path(&todo)
            ));
        }
        // Replace refs make git log, show and diff on the host show other
        // content than the commits that are pushed; grafts rewrite the history.
        let packed = match read_untrusted(&g.join("packed-refs"), MAX_LARGE) {
            Untrusted::Data(b) => contains(&b, b" refs/replace/"),
            Untrusted::Bad => true,
            Untrusted::Missing => false,
        };
        if packed || finds(&g.join("refs/replace"), &["!", "-type", "d"]) {
            warn(format!(
                "{shown} has replace refs (refs/replace); git log, show and diff on the host can show other content than what is committed and pushed. Use 'git --no-replace-objects' or set core.useReplaceRefs=false, and check them"
            ));
        }
        if exists_or_link(&g.join("info/grafts")) {
            warn(format!(
                "{shown}/info/grafts exists; git log on the host shows the history it rewrites, not the one that is pushed. Check it"
            ));
        }
        let mut recorded = self.agent_label("paddock.git-alternates");
        if recorded.is_empty() {
            recorded = "none".into();
        }
        if alternates_sum(&g) != recorded {
            warn(format!(
                "{shown}/objects/info/alternates changed after the containers of '{name}' were created; git on the host reads objects from the directories it names, also other repositories of yours, and a push can upload them. Check it; if you changed it yourself, run 'paddock recreate {name}'"
            ));
        }
        for d in ["objects", "objects/info", "refs"] {
            if is_symlink(&g.join(d)) {
                warn(format!(
                    "{shown}/{d} is a symlink; git on the host reads and writes {d} where it points. Check it before using git there"
                ));
            }
        }
        // git reads config and hooks from the directory named in commondir.
        if !has_own_commondir(&g) && exists_or_link(&g.join("commondir")) {
            warn(format!(
                "{shown}/commondir exists; git on the host reads config and hooks from the directory it names. Check it before using git there"
            ));
        } else if git_protected && !protected("paddock.git-commondir") {
            warn(format!(
                "{shown}/commondir is not mounted read-only in '{name}' (created by an older paddock?); run 'paddock recreate {name}', or the agent can make git on the host read config and hooks from another directory"
            ));
        }
        // The old way to define a remote. git still uses it for names .git/config does not
        // have, and 'git push' to a directory runs the hooks there.
        for d in ["remotes", "branches"] {
            if finds(&g.join(d), &["!", "-type", "d"]) {
                warn(format!(
                    "{shown}/{d} defines remotes; fetch and push on the host use the URLs there for remotes that {shown}/config does not have. Check them, or remove {shown}/{d}"
                ));
            }
        }
        // Submodule repositories keep their own config and hooks here.
        // One without a config still has hooks. No symlinks are expected there, and find
        // does not follow them.
        let names = ["-name", "config", "-o", "-name", "HEAD"];
        let repo = [&["(", "-type", "l", "-o", "!", "-type", "d", "("], &names[..], &[")", ")"]];
        if finds(&g.join("modules"), &repo.concat()) {
            warn(format!(
                "{shown}/modules has submodule repositories; their config and hooks are writable by the agent. Check them before using git on the host"
            ));
        }
        // A linked worktree's commondir normally names this .git ("../.."); its
        // config.worktree is read when extensions.worktreeConfig is on.
        let worktree_config = git_worktree_config(&g);
        for d in &worktrees {
            let q = quote_path(d);
            // Without it, git takes the directory itself.
            let dir = match read_untrusted(&d.join("commondir"), MAX_SMALL) {
                Untrusted::Missing => Some("is missing"),
                Untrusted::Data(b) if trim(&b, |c| *c == b'\n') == b"../.." => {
                    // Through a symlink, that is another directory too.
                    let real = |p: &Path| fs::canonicalize(p).ok();
                    (real(&d.join("../..")) != real(&g)).then_some("names another directory")
                }
                _ => Some("names another directory"),
            };
            if let Some(what) = dir {
                warn(format!(
                    "{q}/commondir {what}; git in that worktree reads config and hooks from {}",
                    if what == "is missing" { "the directory it was in" } else { "there" }
                ));
            }
            if worktree_config && d.join("config.worktree").exists() {
                warn(format!(
                    "{q}/config.worktree is writable by the agent; check it before using git in that worktree"
                ));
            }
        }
        if worktree_config && !protected("paddock.git-worktree-config") {
            warn(format!(
                "{shown}/config.worktree is not mounted read-only in '{name}' (extensions.worktreeConfig set after the instance?); run 'paddock recreate {name}'"
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(s: &str) -> Vec<(PathKey, String)> {
        config_paths(s.as_bytes())
            .into_iter()
            .map(|(k, v)| (k, String::from_utf8(v).unwrap()))
            .collect()
    }

    #[test]
    fn paths_in_config() {
        use PathKey::*;
        let one = |s: &str, k, v: &str| assert_eq!(paths(s), [(k, v.to_string())], "{s}");
        one("[core]\n\thooksPath = .husky/_\r", HooksPath, ".husky/_");
        one("[CORE] HooksPath = \"my hooks\" ; x", HooksPath, "my hooks");
        one("[core]\nhookspath=a\\ b # c", HooksPath, "a b");
        one("[core]\nhookspath=\"a#b\"c", HooksPath, "a#bc");
        one("[include]\npath=x", IncludePath, "x");
        one("[includeIf \"gitdir:~/a]b\\\"/\"]\npath = ../x", IncludePath, "../x");
        for s in [
            "[submodule \"x\"]\npath = lib/x",
            "[core]\n#hooksPath = x",
            "[core]\nhooksPath =",
            "[core]\nhooksPath",
            "[include \"x]\npath = y",
            "[",
        ] {
            assert_eq!(paths(s), [], "{s}");
        }
    }

    #[test]
    fn worktree_config() {
        assert!(enables_worktree_config(b"[extensions]\n\tworktreeConfig = TRUE \n"));
        assert!(!enables_worktree_config(b"[extensions]\n\tworktreeConfig = false\n"));
        assert!(!enables_worktree_config(b"#worktreeConfig = true\n"));
    }

    #[test]
    fn exec_lines() {
        assert!(has_exec(b"pick 1\n  exec touch x\n") && has_exec(b"x a") && has_exec(b"x"));
        assert!(!has_exec(b"pick x\nexecute\n# exec a\n"));
    }
}
