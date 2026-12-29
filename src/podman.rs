// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! Running the podman command line tool.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, ExitStatus, Stdio};

use crate::signals;
use crate::ui::{Fail, Res};

/// Label on every podman object of an instance; the value is its name.
pub const LABEL: &str = "paddock.instance";

pub fn command<S: AsRef<OsStr>>(args: &[S]) -> Command {
    let mut c = Command::new("podman");
    c.args(args).stdin(Stdio::null());
    c
}

/// Exit status as the shell reports it.
pub fn exit_code(s: ExitStatus) -> i32 {
    s.code().unwrap_or_else(|| 128 + s.signal().unwrap_or(0))
}

/// Runs `c` and fails with its exit status if it fails.
pub fn check(c: &mut Command) -> Res<()> {
    let s = c
        .status()
        .map_err(|e| Fail::new(format!("cannot run {}: {e}", c.get_program().to_string_lossy())))?;
    signals::check()?;
    if s.success() { Ok(()) } else { Err(Fail::silent(exit_code(s))) }
}

/// Runs podman without its stdout (names and IDs).
pub fn run<S: AsRef<OsStr>>(args: &[S]) -> Res<()> {
    check(command(args).stdout(Stdio::null()))
}

/// Runs podman with its output, e.g. of a build.
pub fn run_loud<S: AsRef<OsStr>>(args: &[S]) -> Res<()> {
    check(&mut command(args))
}

/// Runs podman without any output; true if it succeeds.
pub fn succeeds<S: AsRef<OsStr>>(args: &[S]) -> bool {
    command(args).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// podman's stdout, or None if it fails. Its errors are not shown.
pub fn capture<S: AsRef<OsStr>>(args: &[S]) -> Option<String> {
    let o = command(args).stderr(Stdio::null()).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// Lines of podman's stdout, none if it fails.
pub fn lines<S: AsRef<OsStr>>(args: &[S]) -> Vec<String> {
    let text = capture(args).unwrap_or_default();
    text.lines().filter(|l| !l.is_empty()).map(Into::into).collect()
}

/// stdout and stderr together, and whether podman succeeded.
pub fn capture_all<S: AsRef<OsStr>>(args: &[S]) -> (bool, String) {
    match command(args).output() {
        Ok(o) => {
            (o.status.success(), String::from_utf8_lossy(&[o.stdout, o.stderr].concat()).into())
        }
        Err(e) => (false, e.to_string()),
    }
}

/// `podman <kind> exists <name>`
pub fn exists(kind: &str, name: &str) -> bool {
    succeeds(&[kind, "exists", name])
}

pub fn container_state(name: &str) -> String {
    capture(&["container", "inspect", "--format", "{{.State.Status}}", name])
        .map_or("missing".into(), |s| s.trim().into())
}

/// A container as `podman ps` lists it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Container {
    pub state: String,
    pub image: String,
    pub labels: HashMap<String, String>,
}

/// Every container of an instance, by name.
pub fn instance_containers() -> HashMap<String, Container> {
    let filter = format!("label={LABEL}");
    let json = capture(&["ps", "-a", "--filter", &filter, "--format", "json"]).unwrap_or_default();
    containers_in_json(&json)
}

fn containers_in_json(json: &str) -> HashMap<String, Container> {
    let list: Vec<serde_json::Value> = serde_json::from_str(json).unwrap_or_default();
    let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_string();
    list.iter()
        .filter_map(|c| {
            let labels = c["Labels"].as_object().into_iter().flatten();
            let container = Container {
                state: text(&c["State"]).to_ascii_lowercase(),
                image: text(&c["Image"]),
                labels: labels.map(|(k, v)| (k.clone(), text(v))).collect(),
            };
            Some((c["Names"].get(0)?.as_str()?.into(), container))
        })
        .collect()
}

/// Bytes each instance takes, by name: the image, what its containers wrote
/// and the home volume. Slow, since podman and du add up all files.
pub fn instance_sizes() -> HashMap<String, u64> {
    let filter = format!("label={LABEL}");
    let list = |args: &[&str]| -> Vec<serde_json::Value> {
        let json = capture(&[args, &["--filter", &filter, "--format", "json"]].concat());
        serde_json::from_str(&json.unwrap_or_default()).unwrap_or_default()
    };
    let mut sizes = HashMap::new();
    // Only the agent: all instances share the image of the proxy.
    for c in list(&["ps", "-a", "--size"]) {
        let name =
            c["Names"][0].as_str().and_then(|n| n.strip_prefix("pd-")?.strip_suffix("-agent"));
        let size = |k: &str| c["Size"][k].as_u64();
        if let (Some(name), Some(image)) = (name, size("rootFsSize")) {
            *sizes.entry(name.to_string()).or_default() += image + size("rwSize").unwrap_or(0);
        }
    }
    for v in list(&["volume", "ls"]) {
        let name = v["Name"].as_str().and_then(|n| n.strip_prefix("pd-")?.strip_suffix("-home"));
        if let (Some(name), Some(dir)) = (name, v["Mountpoint"].as_str()) {
            *sizes.entry(name.to_string()).or_default() += disk_usage(dir).unwrap_or(0);
        }
    }
    sizes
}

/// What a container has used, as `podman stats` tells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stats {
    /// CPU time since it was started, in nanoseconds.
    pub cpu: u64,
    /// Used memory and its limit, e.g. "312.5MB / 4.295GB".
    pub memory: String,
}

/// Every running container, by name.
pub fn stats() -> HashMap<String, Stats> {
    // Not CPUPerc: with --no-stream that is the average since the start.
    let format = "{{.Name}}\t{{.CPUNano}}\t{{.MemUsage}}";
    lines(&["stats", "--no-stream", "--format", format])
        .iter()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let (name, cpu, memory) = (f.next()?, f.next()?, f.next()?);
            Some((name.into(), Stats { cpu: cpu.parse().ok()?, memory: memory.trim().into() }))
        })
        .collect()
}

/// Bytes the files below `dir` take on disk.
fn disk_usage(dir: &str) -> Option<u64> {
    // du exits with an error if it cannot read some directory, but still
    // prints the sum of the others.
    let out = Command::new("du")
        .args(["-s", "--block-size=1", "--", dir])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).split_whitespace().next()?.parse().ok()
}

pub fn is_running(name: &str) -> bool {
    container_state(name) == "running"
}

pub fn image_id(image: &str) -> Option<String> {
    capture(&["image", "inspect", "--format", "{{.Id}}", image]).map(|s| s.trim().into())
}

/// Label of a container or image, empty if unset. Read from the JSON, since
/// template indexing into labels differs between podman versions.
pub fn object_label(object: &str, label: &str) -> String {
    let json = capture(&["inspect", object]).unwrap_or_default();
    label_in_json(&json, label).unwrap_or_default()
}

fn label_in_json(json: &str, label: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let o = v.get(0)?;
    [o.get("Config").and_then(|c| c.get("Labels")), o.get("Labels")]
        .into_iter()
        .flatten()
        .find_map(|l| l.get(label)?.as_str())
        .map(Into::into)
}

#[cfg(test)]
mod tests {
    use super::label_in_json;

    #[test]
    fn containers() {
        let json = r#"[{"Names":["pd-a-agent"],"State":"running","Image":"localhost/x:1",
            "Labels":{"paddock.packages":"jq"},"Pid":1},
            {"Names":["pd-b-agent"],"State":"Exited","Image":"","Labels":null}, {"Names":null}]"#;
        let c = super::containers_in_json(json);
        assert_eq!(c.len(), 2);
        assert_eq!(
            (&*c["pd-a-agent"].state, &*c["pd-a-agent"].image),
            ("running", "localhost/x:1")
        );
        assert_eq!(c["pd-a-agent"].labels["paddock.packages"], "jq");
        assert_eq!(c["pd-b-agent"].state, "exited");
        assert!(super::containers_in_json("").is_empty());
    }

    #[test]
    fn labels() {
        let c = r#"[{"Id":"x","Config":{"Env":["paddock.a=no"],"Labels":{"paddock.a":"1,2"}}}]"#;
        assert_eq!(label_in_json(c, "paddock.a").as_deref(), Some("1,2"));
        assert_eq!(label_in_json(c, "paddock.b"), None);
        let i = r#"[{"Labels":{"paddock.a":"3"},"Config":{"Labels":null}}]"#;
        assert_eq!(label_in_json(i, "paddock.a").as_deref(), Some("3"));
        assert_eq!(label_in_json("", "paddock.a"), None);
    }
}
