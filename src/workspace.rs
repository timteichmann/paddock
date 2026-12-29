// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! Which host directories may be a workspace.

use std::env;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::config::{Ctx, Instance, exe_dir};
use crate::fsutil::{is_below, overlap, read_path_file, resolve, subdirs};
use crate::sys;
use crate::ui::{Context, Res};

/// Where tmux puts its sockets: in $TMUX_TMPDIR, or in /tmp if that is unset or
/// does not exist. Who can reach one can type into the panes.
fn tmux_dirs() -> Vec<PathBuf> {
    let set = env::var_os("TMUX_TMPDIR").filter(|v| !v.is_empty()).map(PathBuf::from);
    let name = format!("tmux-{}", sys::euid());
    set.into_iter().chain(["/tmp".into()]).map(|d| d.join(&name)).collect()
}

impl Ctx {
    /// Resolves and vets a workspace path. It must not overlap `extra` paths.
    pub fn check_workspace_path(&self, p: &Path, extra: &[PathBuf]) -> Res<PathBuf> {
        let real = |p: &Path| resolve(p).context(|| format!("cannot resolve {}", p.display()));
        let home = real(&self.home)?;
        let p = real(p)?;
        let shown = p.display();
        if p == Path::new("/") {
            die!("refusing to use / as a workspace");
        }
        if p == home {
            die!("refusing to use $HOME ({}) as a workspace", home.display());
        }
        if is_below(&home, &p) {
            die!("refusing to use {shown}: it is a parent of $HOME");
        }
        // Hidden directories in $HOME hold settings, keys and programs the
        // host uses (~/.config, ~/.local, ~/.ssh, ...).
        if let Ok(rel) = p.strip_prefix(&home)
            && rel.as_os_str().as_bytes().starts_with(b".")
        {
            die!("refusing to use {shown}: it is in a hidden directory of $HOME");
        }
        // paddock itself, its config and data, and the user's runtime dir and tmux's
        // (sockets).
        let mut forbidden = vec![self.config_dir.clone()];
        forbidden.extend(self.data_dir.clone());
        forbidden.extend(exe_dir());
        for v in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_RUNTIME_DIR"] {
            forbidden.extend(env::var_os(v).map(PathBuf::from));
        }
        forbidden.extend(tmux_dirs());
        forbidden.extend_from_slice(extra);
        for s in forbidden.iter().filter(|s| !s.as_os_str().is_empty()) {
            let s = real(s)?;
            if overlap(&p, &s) {
                die!(
                    "refusing to use {shown}: it overlaps {} (paddock, its config or data, your runtime dir, tmux's sockets or Podman's storage)",
                    s.display()
                );
            }
        }
        Ok(p)
    }

    /// Workspaces of the instances other than `name`.
    fn other_workspaces(&self, name: &str) -> Vec<(String, PathBuf)> {
        subdirs(&self.instances_dir, false)
            .into_iter()
            .filter(|d| d != name)
            .filter_map(|d| {
                let ws = read_path_file(&self.instances_dir.join(&d).join("workspace"))?;
                Some((d.to_string_lossy().into_owned(), ws))
            })
            .filter(|(_, ws)| !ws.as_os_str().is_empty())
            .collect()
    }
}

impl Instance<'_> {
    /// Refuses a workspace that contains, or is inside, another instance's
    /// workspace: an agent could replace the inner directory with a symlink
    /// and so change what the other instance mounts. The same one is fine.
    pub fn check_workspace_overlap(&self, ws: &Path) -> Res<()> {
        for (other, ows) in self.ctx.other_workspaces(&self.name) {
            if ows != ws && overlap(ws, &ows) {
                die!(
                    "workspace {} overlaps the workspace of instance '{other}' ({}); nested workspaces are not supported",
                    ws.display(),
                    ows.display()
                );
            }
        }
        Ok(())
    }

    /// relabel=Z gives the workspace an SELinux label private to one
    /// container, so with a shared workspace only the instance started last
    /// could use it.
    pub fn relabel_warning(&self, ws: &Path) {
        if self.ctx.cfg("relabel") != "Z" {
            return;
        }
        for (other, ows) in self.ctx.other_workspaces(&self.name) {
            if ows == ws {
                warn!(
                    "instance '{other}' uses the same workspace, but relabel=Z allows only one container to use it; set relabel=z in {}/config and recreate both",
                    self.ctx.config_dir.display()
                );
            }
        }
    }

    /// The instance's workspace, checked again before its containers are
    /// created or started: it must still resolve to the path chosen at create.
    pub fn verify_workspace(&self) -> Res<PathBuf> {
        let Some(ws) = self.recorded_workspace() else {
            die!("instance '{}' has no workspace file", self.name)
        };
        if !ws.is_dir() {
            die!("workspace {} does not exist", ws.display());
        }
        let real = fs::canonicalize(&ws).context(|| format!("cannot resolve {}", ws.display()))?;
        if real != ws {
            die!(
                "workspace {} now resolves to {}; to use that, remove the instance and create it again",
                ws.display(),
                real.display()
            );
        }
        // Again: an older paddock may have allowed more, and what is forbidden
        // depends on the environment.
        self.ctx.check_workspace_path(&ws, &[])?;
        self.check_workspace_overlap(&ws)?;
        Ok(ws)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tmux_sockets_in_tmp() {
        let dirs = tmux_dirs();
        assert!(dirs.iter().any(|d| overlap(Path::new("/tmp"), d)));
        assert!(!dirs.iter().any(|d| overlap(Path::new("/tmp/project"), d)));
    }
}
