// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! `paddock doctor`: checks the host for what paddock needs and prints a fix
//! for each problem.

use std::fs;
use std::path::Path;
use std::process::Command;

use crate::config::Ctx;
use crate::fsutil::find_program;
use crate::ui::{Fail, Res};
use crate::{podman, sys};

const PODMAN_MIN: &str = "4.4.0";
const PODMAN_DOCS: &str = "https://podman.io/docs/installation";

#[derive(Default)]
struct Report {
    problems: u32,
    warnings: u32,
}

impl Report {
    fn ok(&self, what: &str) {
        out!("  ok    {what}");
    }
    fn bad(&mut self, what: &str, fix: &[&str]) {
        self.problems += 1;
        out!("  FAIL  {what}");
        fix.iter().for_each(|l| out!("        {l}"));
    }
    fn warn(&mut self, what: &str, fix: &[&str]) {
        self.warnings += 1;
        out!("  warn  {what}");
        fix.iter().for_each(|l| out!("        {l}"));
    }
}

fn os_name() -> Option<String> {
    let text = fs::read_to_string("/etc/os-release").ok()?;
    let v = text.lines().find_map(|l| l.strip_prefix("PRETTY_NAME="))?;
    Some(v.trim_matches(['"', '\'']).to_string()).filter(|v| !v.is_empty())
}

fn user_name() -> String {
    let o = Command::new("id").arg("-un").output();
    let name = o.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    if name.is_empty() { sys::euid().to_string() } else { name }
}

/// True if dotted version `a` >= `b`; suffixes are ignored.
fn version_ge(a: &str, b: &str) -> bool {
    let parts = |v: &str| {
        let mut p = v.split('.').map(|p| {
            let digits = p.find(|c: char| !c.is_ascii_digit()).unwrap_or(p.len());
            p[..digits].parse::<u32>().unwrap_or(0)
        });
        [(); 3].map(|()| p.next().unwrap_or(0))
    };
    parts(a) >= parts(b)
}

/// Fails, without a message, if anything required is missing; warnings do not.
pub fn doctor() -> Res<()> {
    let mut r = Report::default();
    let mut ctx = Ctx::locate()?;
    let (user, uid) = (user_name(), sys::euid());

    out!("paddock {} on {}", env!("CARGO_PKG_VERSION"), os_name().unwrap_or("Linux".into()));
    if uid == 0 {
        r.bad("running as root", &["paddock uses rootless Podman; run it as your normal user"]);
    } else {
        r.ok(&format!("running as {user} (uid {uid})"));
    }
    match &ctx.data_dir {
        Some(d) => r.ok(&format!("data dir {}", d.display())),
        None => {
            r.bad("data dir not found", &["install with ./install.sh, or set PADDOCK_DATA_DIR"])
        }
    }
    if find_program("curl").is_some() {
        r.ok("curl");
    } else {
        r.warn("curl not found", &["needed by 'paddock build' without --version; install curl"]);
    }
    let missing: Vec<&str> =
        ["newuidmap", "newgidmap"].into_iter().filter(|c| find_program(c).is_none()).collect();
    if missing.is_empty() {
        r.ok("newuidmap/newgidmap");
    } else {
        r.bad(
            &format!("missing: {} (needed for rootless Podman)", missing.join(" ")),
            &[&format!("install the package that provides them, see {PODMAN_DOCS}")],
        );
    }
    if uid != 0 {
        subordinate_ids(&mut r, &user, uid);
    }
    let tun = Path::new("/dev/net/tun");
    if tun.exists() && !sys::read_write_ok(tun) {
        r.bad(
            &format!("/dev/net/tun is not accessible to {user}"),
            &["rootless networking (slirp4netns/pasta) needs it; on a normal host it is mode 0666"],
        );
    }
    if fs::read_to_string("/sys/fs/selinux/enforce").is_ok_and(|s| s.trim() == "1") {
        let relabel = if ctx.data_dir.is_some() && ctx.load_config().is_ok() {
            ctx.cfg("relabel")
        } else {
            ""
        };
        if relabel.is_empty() {
            let config = match ctx.config_dir.strip_prefix(&ctx.home) {
                Ok(rel) => format!("~/{}/config", rel.display()),
                Err(_) => format!("{}/config", ctx.config_dir.display()),
            };
            r.warn(
                "SELinux is enforcing but relabel is empty",
                &[&format!("the agent cannot use the workspace; set relabel=Z in {config}")],
            );
        } else {
            r.ok(&format!("SELinux enforcing, relabel={relabel}"));
        }
    }
    if find_program("podman").is_some() {
        podman_checks(&mut r, &user, uid);
    } else {
        r.bad(
            "podman not found",
            &[&format!("install Podman >= {PODMAN_MIN} with netavark: {PODMAN_DOCS}")],
        );
    }

    out!("{} problem(s), {} warning(s)", r.problems, r.warnings);
    if r.problems == 0 { Ok(()) } else { Err(Fail::silent(1)) }
}

/// /etc/subuid and /etc/subgid list the user by name or uid.
fn subordinate_ids(r: &mut Report, user: &str, uid: u32) {
    for c in ["subuid", "subgid"] {
        let text = fs::read_to_string(format!("/etc/{c}")).unwrap_or_default();
        let listed = |l: &str| {
            l.split_once(':').is_some_and(|(who, _)| who == user || who == uid.to_string())
        };
        if text.lines().any(listed) {
            r.ok(&format!("/etc/{c} has an entry for {user}"));
        } else {
            r.bad(
                &format!("/etc/{c} has no entry for {user}"),
                &[
                    &format!("sudo usermod --add-subuids 100000-165535 --add-subgids 100000-165535 {user}"),
                    "then: podman system migrate",
                ],
            );
        }
    }
}

fn podman_checks(r: &mut Report, user: &str, uid: u32) {
    let v = podman::capture(&["--version"]).unwrap_or_default();
    let v = v.split_whitespace().next_back().unwrap_or("?");
    if version_ge(v, PODMAN_MIN) {
        r.ok(&format!("podman {v}"));
    } else {
        r.bad(
            &format!("podman {v} is older than {PODMAN_MIN}"),
            &["paddock needs netavark network isolation; use a newer distro release or Podman build"],
        );
    }
    if uid == 0 {
        return;
    }
    let format = "{{.Host.Security.Rootless}}|{{.Host.NetworkBackend}}|{{.Host.CgroupsVersion}}|{{range .Host.CgroupControllers}}{{.}} {{end}}";
    let Some(info) = podman::capture(&["info", "--format", format]) else {
        r.bad(
            "'podman info' failed",
            &["run it to see why (often: missing subuid/subgid, or run 'podman system migrate')"],
        );
        return;
    };
    let mut f = info.trim_end().split('|');
    let mut next = || f.next().unwrap_or_default();
    let (rootless, backend, cgroups, controllers) = (next(), next(), next(), next());
    if rootless == "true" {
        r.ok("podman is rootless");
    } else {
        r.bad(
            "podman is not rootless",
            &["unset CONTAINER_HOST / remote connections and run as a normal user"],
        );
    }
    if backend == "netavark" {
        r.ok("network backend netavark");
    } else {
        let backend = if backend.is_empty() { "?" } else { backend };
        r.bad(
            &format!("network backend is '{backend}', paddock needs netavark"),
            &[
                "install netavark and aardvark-dns, set network_backend=\"netavark\" under [network] in ~/.config/containers/containers.conf,",
                "then 'podman system reset' (deletes all your containers and images)",
            ],
        );
    }
    let missing: Vec<&str> = ["memory", "cpu", "pids"]
        .into_iter()
        .filter(|c| !controllers.split_whitespace().any(|x| x == *c))
        .collect();
    if cgroups != "v2" {
        r.warn(
            &format!("cgroups {cgroups}: memory/CPU/pids limits are ignored"),
            &["boot with cgroup v2 (systemd.unified_cgroup_hierarchy=1) to enforce them"],
        );
    } else if missing.is_empty() {
        r.ok("cgroup v2 with memory, cpu and pids delegated");
    } else {
        r.warn(
            &format!(
                "cgroup controllers not delegated to {user}: {} (those limits are ignored)",
                missing.join(" ")
            ),
            &["see https://rootlesscontaine.rs/getting-started/common/cgroup2/"],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::version_ge;

    #[test]
    fn versions() {
        assert!(version_ge("4.4.0", "4.4.0") && version_ge("5.0", "4.4.0"));
        assert!(version_ge("4.10.1", "4.4.0") && version_ge("5.0.0-dev", "4.4.0"));
        assert!(!version_ge("4.3.9", "4.4.0") && !version_ge("?", "4.4.0"));
    }
}
