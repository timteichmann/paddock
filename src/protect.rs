// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! The tool's protect_paths (tool.conf): files and directories in the
//! workspace that the tool run on the host reads and may run commands from,
//! e.g. hooks in Claude Code's .claude/settings.json. They are mounted
//! read-only in the agent.

use std::ffi::OsString;
use std::fs;
use std::path::Path;

use crate::config::{Ctx, Instance, Tool};
use crate::fsutil::{concat, exists_or_link, is_symlink};
use crate::ui::{Context, Res};

/// -v value that mounts host path `src` at /workspace/`rel`.
pub fn workspace_mount(src: &Path, rel: &str, opts: &str) -> OsString {
    concat(&[src.as_os_str(), format!(":/workspace/{rel}:{opts}").as_ref()])
}

fn make_dir(p: &Path) -> Res<()> {
    fs::create_dir(p).context(|| format!("cannot create {}", p.display()))
}

impl Ctx {
    /// podman arguments that mount the protected paths of `ws` read-only.
    pub fn protect_args(&self, tool: &Tool, ws: &Path) -> Res<Vec<OsString>> {
        let mut args = Vec::new();
        let mut names = Vec::new();
        for e in &tool.protect_paths {
            let p = ws.join(&e.name);
            if is_symlink(&p) {
                warn!("{} is a symlink; it is not protected", p.display());
                continue;
            }
            if !p.exists() {
                if !e.is_dir {
                    continue;
                }
                make_dir(&p)?;
            }
            args.push("-v".into());
            args.push(workspace_mount(&p, &e.name, &self.mount_opt("ro,bind")));
            names.push(e.name.as_str());
        }
        args.push("--label".into());
        args.push(format!("paddock.protected={}", names.join(",")).into());
        Ok(args)
    }
}

impl Instance<'_> {
    /// Refuses to start if something in the workspace that the containers mount is a
    /// symlink by now: podman would mount what it points to. The agent cannot do
    /// that to its own mounts, but one of another instance with the same workspace
    /// can, if it has not mounted them too.
    pub fn refuse_symlinks(&self, ws: &Path) -> Res<()> {
        let protected = self.agent_label("paddock.protected");
        let mut mounted: Vec<&str> = protected.split(',').filter(|p| !p.is_empty()).collect();
        let on = |label: &str| self.agent_label(label) == "protected";
        if on("paddock.git") {
            mounted.extend([".git", ".git/config", ".git/hooks"]);
            for (label, path) in [
                ("paddock.git-info", ".git/info"),
                ("paddock.git-commondir", ".git/commondir"),
                ("paddock.git-worktree-config", ".git/config.worktree"),
            ] {
                mounted.extend(on(label).then_some(path));
            }
        }
        if let Some(path) = mounted.iter().map(|m| ws.join(m)).find(|p| is_symlink(p)) {
            die!(
                "{} was replaced by a symlink, which would mount what it points to; check it, then run 'paddock recreate {}'",
                path.display(),
                self.name
            );
        }
        Ok(())
    }

    /// Before the agent starts: re-creates missing protected directories
    /// (podman cannot start with a missing bind source) and refuses a missing
    /// file. Warns about protected paths that exist but are not mounted
    /// read-only. With `warn_only` (stop), it only warns.
    pub fn protect_check(
        &self,
        tool: &Tool,
        ws: &Path,
        warn_only: bool,
        warn: &mut dyn FnMut(String),
    ) -> Res<()> {
        let label = self.agent_label("paddock.protected");
        for e in &tool.protect_paths {
            let p = ws.join(&e.name);
            let shown = p.display();
            let exists = exists_or_link(&p);
            if label.split(',').any(|l| l == e.name) {
                if !exists && !warn_only {
                    if !e.is_dir {
                        die!("{shown} was removed; run 'paddock recreate {}'", self.name);
                    }
                    make_dir(&p)?;
                }
            } else if exists {
                warn(format!(
                    "{shown} is not mounted read-only in '{0}' (created after the instance?); {1} on the host may run commands from it. Check it, then run 'paddock recreate {0}' to protect it",
                    self.name, tool.command
                ));
            }
        }
        Ok(())
    }
}
