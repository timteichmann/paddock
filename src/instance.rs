// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! Life cycle of an instance: create, start, stop, recreate, remove.

use std::ffi::OsString;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::{Ctx, Instance};
use crate::fsutil::{atomic_write, concat, remove_all};
use crate::podman::{self, LABEL};
use crate::ui::{Context, Res, warn_str};
use crate::validate::Item;
use crate::{image, proxy, signals, sys};

/// What `paddock create` was asked for.
pub struct CreateOptions {
    pub tool: String,
    pub name: String,
    pub path: PathBuf,
    pub domains: Vec<String>,
    pub packages: Vec<String>,
    pub settings: Vec<String>,
}

fn os_args(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

/// Seconds since the epoch as an RFC 3339 UTC time.
fn utc(secs: u64) -> String {
    let (days, s) = (secs / 86400, secs % 86400);
    // Civil date from days, with years that begin in March.
    let z = days + 719_468;
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    let day = doy - (153 * mp + 2) / 5 + 1;
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", s / 3600, s / 60 % 60, s % 60)
}

impl Ctx {
    pub fn create(&self, o: &CreateOptions) -> Res<()> {
        self.load_tool(&o.tool)?;
        let inst = self.instance(&o.name)?;
        let name = &o.name;
        if inst.dir.exists() {
            die!("instance '{name}' already exists");
        }
        let filter = format!("label={LABEL}={name}");
        if !podman::lines(&["ps", "-a", "-q", "--filter", &filter]).is_empty()
            || podman::exists("network", &inst.int_net())
            || podman::exists("network", &inst.ext_net())
        {
            die!(
                "podman objects for '{name}' already exist; remove them or use 'paddock rm {name} --force'"
            );
        }
        for s in &o.settings {
            self.require_setting(&o.tool, s)?;
        }
        self.require_images(&o.tool)?;

        // Podman's storage (images, containers, volumes) must not be a workspace.
        let format = "{{.Store.GraphRoot}}{{\"\\n\"}}{{.Store.VolumePath}}";
        let store: Vec<PathBuf> =
            podman::lines(&["info", "--format", format]).into_iter().map(Into::into).collect();
        let ws = self.check_workspace_path(&o.path, &store)?;
        if ws.exists() && !ws.is_dir() {
            die!("{} exists and is not a directory", ws.display());
        }
        inst.check_workspace_overlap(&ws)?;
        fs::create_dir_all(&ws).context(|| format!("cannot create {}", ws.display()))?;
        // Again, after symlink resolution.
        let real = fs::canonicalize(&ws).context(|| format!("cannot resolve {}", ws.display()))?;
        let ws = self.check_workspace_path(&real, &store)?;
        inst.check_workspace_overlap(&ws)?;

        signals::defer();
        if let Err(e) = inst.create_objects(o, &ws) {
            // Roll back everything.
            signals::ignore();
            e.report();
            warn!("create failed, rolling back");
            if let Err(e) = inst.remove_podman_objects() {
                e.report();
            }
            remove_all(&inst.dir)?;
            return Err(crate::ui::Fail::silent(e.code));
        }
        info!(
            "created {} instance '{name}' (workspace {}). Start it with: paddock start {name}",
            o.tool,
            ws.display()
        );
        Ok(())
    }
}

impl Instance<'_> {
    fn create_objects(&self, o: &CreateOptions, ws: &Path) -> Res<()> {
        fs::create_dir_all(&self.dir)
            .context(|| format!("cannot create {}", self.dir.display()))?;
        let line = concat(&[ws.as_os_str(), "\n".as_ref()]);
        atomic_write(&self.dir.join("workspace"), line.as_encoded_bytes())?;
        atomic_write(&self.dir.join("tool"), format!("{}\n", o.tool).as_bytes())?;
        self.write_list(Item::Domain, &o.domains)?;
        self.write_list(Item::Package, &o.packages)?;
        self.write_list(Item::Setting, &o.settings)?;
        if !self.build_image(&self.packages()?)? {
            die!("could not build the image for '{}' (unknown package?)", self.name);
        }
        self.create_networks_and_volume()?;
        self.create_containers()
    }

    fn label(&self) -> String {
        format!("{LABEL}={}", self.name)
    }

    fn create_volume(&self) -> Res<()> {
        let vol = self.home_vol();
        if podman::exists("volume", &vol) {
            return Ok(());
        }
        podman::run(&["volume", "create", "--label", &self.label(), &vol])
    }

    fn create_networks_and_volume(&self) -> Res<()> {
        let label = self.label();
        podman::run(&[
            "network",
            "create",
            "--internal",
            "--disable-dns",
            "-o",
            "isolate=true",
            "--label",
            &label,
            &self.int_net(),
        ])?;
        podman::run(&[
            "network",
            "create",
            "-o",
            "isolate=true",
            "--label",
            &label,
            &self.ext_net(),
        ])?;
        self.create_volume()
    }

    /// podman resource flags for "agent" or "proxy".
    fn limit_args(&self, who: &str) -> Vec<OsString> {
        [("memory", "memory"), ("cpus", "cpus"), ("pids_limit", "pids-limit")]
            .iter()
            .map(|(key, flag)| (self.ctx.cfg(&format!("{who}_{key}")), flag))
            .filter(|(v, _)| !v.is_empty())
            .map(|(v, flag)| format!("--{flag}={v}").into())
            .collect()
    }

    fn create_containers(&self) -> Res<()> {
        let (ctx, name) = (self.ctx, &self.name);
        let tool = self.load_tool()?;
        let packages = self.packages()?.join(",");
        let settings = self.settings()?.join(",");
        let env = self.tool_env()?;
        let img = self.image()?;
        if !podman::exists("image", &img) {
            die!("image {img} not found; run 'paddock recreate {name}'");
        }
        let ws = self.verify_workspace()?;
        self.relabel_warning(&ws);
        let ip = self.generate_proxy_config()?.ip;
        let (uid, gid) = sys::uid_gid();
        let (agent, proxy) = (self.agent(), self.proxy());

        // Hardening shared by both containers.
        let mut common = os_args(&[
            "--label",
            &self.label(),
            "--init",
            "--stop-timeout",
            "5",
            "--userns=keep-id",
            "--user",
            &format!("{uid}:{gid}"),
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
        ]);

        let mut args = os_args(&["create", "--name", &proxy]);
        args.extend_from_slice(&common);
        args.extend(self.limit_args("proxy"));
        args.extend(os_args(&[
            "--hostname",
            &proxy,
            "--network",
            &format!("{}:ip={ip}", self.int_net()),
            "--network",
            &self.ext_net(),
            "--read-only",
            "--tmpfs",
            "/tmp:rw,mode=1777,size=64m",
            "-v",
        ]));
        let conf_mount = format!(":/etc/paddock:{}", ctx.mount_opt("ro"));
        args.push(concat(&[self.dir.join("proxy").as_os_str(), conf_mount.as_ref()]));
        args.push(image::PROXY.into());
        podman::run(&args)?;

        let git = ctx.git_args(&ws)?;
        let protect = ctx.protect_args(&tool, &ws)?;
        let mut args = os_args(&["create", "--name", &agent]);
        args.append(&mut common);
        args.extend(self.limit_args("agent"));
        args.extend(os_args(&[
            "--label",
            &format!("paddock.tool={}", tool.name),
            "--label",
            &format!("paddock.tool-version={}", ctx.tool_version(&tool.name).unwrap_or_default()),
            "--label",
            &format!("paddock.packages={packages}"),
            "--label",
            &format!("paddock.settings={settings}"),
            "--hostname",
            name,
            "--network",
            &self.int_net(),
            "--dns=none",
            "--add-host",
            &format!("{proxy}:{ip}"),
            "-v",
            &format!("{}:/home/agent:U", self.home_vol()),
            "-v",
        ]));
        let ws_mount = format!(":/workspace:{}", ctx.mount_opt("bind"));
        args.push(concat(&[ws.as_os_str(), ws_mount.as_ref()]));
        args.extend(git);
        args.extend(protect);
        args.extend(os_args(&["-w", "/workspace"]));
        let url = format!("http://{proxy}:{}", proxy::PORT);
        let fixed = [
            "HOME=/home/agent".to_string(),
            format!("HTTPS_PROXY={url}"),
            format!("https_proxy={url}"),
            format!("HTTP_PROXY={url}"),
            format!("http_proxy={url}"),
            "NO_PROXY=localhost,127.0.0.1".into(),
            "no_proxy=localhost,127.0.0.1".into(),
            "NODE_USE_ENV_PROXY=1".into(),
        ];
        let own = [format!("PADDOCK_INSTANCE={name}"), format!("PADDOCK_TOOL={}", tool.name)];
        for e in fixed.iter().chain(&env).chain(&own) {
            args.extend(os_args(&["-e", e]));
        }
        args.extend(os_args(&[&img, "sleep", "infinity"]));
        podman::run(&args)
    }

    /// Removes the containers, agent first.
    fn remove_containers(&self) -> Res<()> {
        for c in [self.agent(), self.proxy()] {
            if podman::exists("container", &c) {
                podman::run(&["rm", "-f", "-t", "5", &c])?;
            }
        }
        Ok(())
    }

    /// Removes every podman object labelled for the instance (and containers
    /// by name, in case a label is missing). Never touches the workspace.
    pub fn remove_podman_objects(&self) -> Res<()> {
        let filter = format!("label={}", self.label());
        let labelled =
            |list: &[&str]| podman::lines(&[list, &["-q", "--filter", &filter]].concat());
        let remove = |cmd: &[&str], ids: &[String]| {
            if ids.is_empty() {
                return Ok(());
            }
            let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
            podman::run(&[cmd, &ids].concat())
        };
        remove(&["rm", "-f", "-t", "5"], &labelled(&["ps", "-a"]))?;
        self.remove_containers()?;
        remove(&["volume", "rm", "-f"], &labelled(&["volume", "ls"]))?;
        remove(&["network", "rm", "-f"], &labelled(&["network", "ls"]))?;
        // The instance image (and untagged earlier builds of it).
        let mut ids = labelled(&["images"]);
        ids.sort();
        ids.dedup();
        if !ids.is_empty() {
            let mut args = vec!["rmi", "-f"];
            args.extend(ids.iter().map(String::as_str));
            if !podman::succeeds(&args) {
                warn!("could not remove the image(s) of '{}'", self.name);
            }
        }
        Ok(())
    }

    pub fn recreate(&self) -> Res<()> {
        let (ctx, name) = (self.ctx, &self.name);
        let tool = self.load_tool()?;
        ctx.require_images(&tool.name)?;
        // Check and build before removing anything, so a refusal or a failed
        // build leaves the instance as it was.
        self.verify_workspace()?;
        self.tool_env()?;
        if !self.build_image(&self.packages()?)? {
            die!(
                "could not build the image for '{name}'; instance unchanged (fix with 'paddock packages {name} edit')"
            );
        }
        let old =
            podman::capture(&["container", "inspect", "--format", "{{.Image}}", &self.agent()]);
        self.remove_containers()?;
        let nets = [self.int_net(), self.ext_net()];
        let have: Vec<&String> = nets.iter().filter(|n| podman::exists("network", n)).collect();
        if have.len() < 2 {
            for n in have {
                podman::run(&["network", "rm", "-f", n])?;
            }
            self.create_networks_and_volume()?;
        } else {
            self.create_volume()?;
        }
        self.create_containers()?;
        self.remove_unused_images(old.as_deref().map(str::trim).filter(|o| !o.is_empty()))?;
        info!("recreated containers for '{name}' with {} (home volume kept)", self.image()?);
        Ok(())
    }

    /// Starts the proxy, then the agent, after checking the workspace.
    pub fn start(&self) -> Res<()> {
        let (agent, proxy, name) = (self.agent(), self.proxy(), &self.name);
        if !podman::exists("container", &proxy) || !podman::exists("container", &agent) {
            die!("containers for '{name}' are missing; run 'paddock recreate {name}'");
        }
        let ws = self.verify_workspace()?;
        self.refuse_symlinks(&ws)?;
        self.restore_commondir(&ws)?;
        self.git_warnings(&ws, &mut |w| warn_str(&w));
        self.protect_check(&self.load_tool()?, &ws, false, &mut |w| warn_str(&w))?;
        self.changed_warning("packages", self.packages()?);
        self.changed_warning("settings", self.settings()?);
        let proxy_runs = podman::is_running(&proxy);
        // A start by attach/shell: the instance stops again with its last session.
        if !proxy_runs || !podman::is_running(&agent) {
            remove_all(&self.keep_marker())?;
        }
        if !proxy_runs {
            let net = self.generate_proxy_config()?;
            let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
            podman::run(&["start", &proxy])?;
            self.wait_proxy_ready(net.ip, &utc(now))?;
        }
        if !podman::is_running(&agent) {
            podman::run(&["start", &agent])?;
        }
        Ok(())
    }

    /// Warns if the instance's packages or settings changed since its
    /// containers were created.
    fn changed_warning(&self, what: &str, now: Vec<String>) {
        let label = podman::object_label(&self.agent(), &format!("paddock.{what}"));
        if differs(&label, &now) {
            warn!("the {what} of '{0}' changed; run 'paddock recreate {0}' to use them", self.name);
        }
    }

    /// What changed since agent container `c` was created and takes effect
    /// with the next recreate.
    pub fn outdated(&self, c: &podman::Container) -> Vec<&'static str> {
        let label = |l: &str| c.labels.get(l).map_or("", String::as_str);
        let mut found = Vec::new();
        for (what, now) in [("packages", self.packages()), ("settings", self.settings())] {
            if now.is_ok_and(|now| differs(label(&format!("paddock.{what}")), &now)) {
                found.push(what);
            }
        }
        let tool = self.tool_name().unwrap_or_default();
        // Containers of an older paddock have no such label, but those without
        // packages run the tool's image itself.
        let then = c.labels.get("paddock.tool-version").map(String::as_str).or_else(|| {
            c.image.strip_prefix(image::PREFIX)?.strip_prefix(&tool)?.strip_prefix(':')
        });
        if then.is_some_and(|v| self.ctx.tool_version(&tool).is_some_and(|now| now != v)) {
            found.push("version");
        }
        found
    }

    /// Marks the instance to keep running after its last session.
    pub fn keep_running(&self) -> Res<()> {
        let m = self.keep_marker();
        File::create(&m).context(|| format!("cannot create {}", m.display())).map(drop)
    }

    /// Stops the containers (agent first) and prints the reminders.
    pub fn stop(&self) -> Res<()> {
        for c in [self.agent(), self.proxy()] {
            if podman::exists("container", &c) {
                podman::run(&["stop", "-t", "5", &c])?;
            }
        }
        remove_all(&self.keep_marker())?;
        if let Some(ws) = self.recorded_workspace() {
            self.workspace_warnings(&ws, &mut |w| warn_str(&w))?;
        }
        Ok(())
    }

    /// The warnings of start/stop about the workspace.
    pub fn workspace_warnings(&self, ws: &Path, warn: &mut dyn FnMut(String)) -> Res<()> {
        self.git_warnings(ws, warn);
        self.protect_check(&self.load_tool()?, ws, true, warn)
    }
}

/// True if a comma-separated label does not hold the sorted list `now`.
fn differs(label: &str, now: &[String]) -> bool {
    // Sorted here: the Bash version of paddock sorted by locale.
    let mut then: Vec<&str> = label.split(',').filter(|s| !s.is_empty()).collect();
    then.sort_unstable();
    then != now
}

#[cfg(test)]
mod tests {
    #[test]
    fn utc() {
        assert_eq!(super::utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(super::utc(951_782_399), "2000-02-28T23:59:59Z");
        assert_eq!(super::utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(super::utc(1_798_675_199), "2026-12-30T23:59:59Z");
    }
}
