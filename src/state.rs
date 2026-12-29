// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! A checksum of what the warnings about a workspace are about. Their text stays the
//! same when the agent changes the config or a hook in a repository that the user has
//! accepted; the checksum does not.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::config::Instance;
use crate::fsutil::{Untrusted, read_untrusted};
use crate::git::{MAX_SMALL, config_targets, has_exec, search, trim_newlines};
use crate::ui::Res;

#[derive(Default)]
struct State(Sha256);

impl State {
    /// With its length, so that no other parts give the same bytes.
    fn part(&mut self, b: &[u8]) {
        self.0.update((b.len() as u64).to_le_bytes());
        self.0.update(b);
    }

    fn file(&mut self, p: &Path) {
        self.part(p.as_os_str().as_bytes());
        match read_untrusted(p, MAX_SMALL) {
            Untrusted::Missing => self.part(b"missing"),
            Untrusted::Bad => self.part(b"bad"),
            Untrusted::Data(b) => {
                self.part(b"data");
                self.part(&b);
            }
        }
    }

    /// A file, or the files directly in a directory.
    fn add(&mut self, p: &Path) {
        let Ok(dir) = fs::read_dir(p) else { return self.file(p) };
        self.part(p.as_os_str().as_bytes());
        let mut files: Vec<PathBuf> = dir.flatten().map(|e| e.path()).collect();
        files.sort();
        files.iter().for_each(|f| self.file(f));
    }

    /// What git runs commands from in git dir `d`, used in directory `worktree`.
    fn repo(&mut self, home: &Path, d: &Path, worktree: &Path) {
        for name in ["config", "config.worktree", "commondir", "hooks"] {
            self.add(&d.join(name));
        }
        self.targets(home, d, worktree);
        if let Untrusted::Data(b) = read_untrusted(&d.join("commondir"), MAX_SMALL) {
            let common = d.join(OsStr::from_bytes(trim_newlines(&b)));
            self.add(&common.join("config"));
            self.add(&common.join("hooks"));
            self.targets(home, &common, worktree);
        }
        self.rebase(d);
    }

    fn targets(&mut self, home: &Path, d: &Path, worktree: &Path) {
        for (_, _, p) in config_targets(home, d, worktree) {
            self.add(&p);
        }
    }

    /// Not without exec lines: a rebase of the agent changes the file all the time.
    fn rebase(&mut self, d: &Path) {
        let todo = d.join("rebase-merge/git-rebase-todo");
        if matches!(read_untrusted(&todo, MAX_SMALL), Untrusted::Data(b) if has_exec(&b)) {
            self.file(&todo);
        }
    }
}

/// The git dir that a .git entry stands for: itself, or what the file names.
fn git_dir(entry: &Path) -> PathBuf {
    if !entry.is_dir()
        && let Untrusted::Data(b) = read_untrusted(entry, MAX_SMALL)
        && let Some(to) = b.strip_prefix(b"gitdir: ")
    {
        return entry.with_file_name("").join(OsStr::from_bytes(trim_newlines(to)));
    }
    entry.into()
}

impl Instance<'_> {
    pub fn workspace_state(&self, ws: &Path) -> Res<String> {
        let mut s = State::default();
        let (home, g) = (&self.ctx.home, ws.join(".git"));
        let found = search(ws);
        // The warning names only some of them.
        for d in found.unlisted.iter().chain(&found.nested).chain(&found.own) {
            s.part(d.as_os_str().as_bytes());
        }
        for d in &found.nested {
            let entry = ws.join(d);
            if d.ends_with(".git") {
                s.file(&entry);
                s.repo(home, &git_dir(&entry), entry.parent().unwrap_or(ws));
            } else {
                s.repo(home, &entry, &entry);
            }
        }
        for d in &found.own {
            s.repo(home, &ws.join(d), &ws.join(d));
        }
        s.targets(home, &g, ws);
        s.rebase(&g);
        for p in ["config", "commondir", "refs/replace", "info/grafts", "remotes", "branches"] {
            s.add(&g.join(p));
        }
        s.file(&g.join("objects/info/alternates"));
        for p in &self.load_tool()?.protect_paths {
            s.add(&ws.join(&p.name));
        }
        Ok(s.0.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }
}
