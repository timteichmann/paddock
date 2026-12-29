// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! Background work of the TUI: polling podman, following a proxy log and
//! running paddock commands. Results arrive as events on a channel.

use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use super::app::{Image, Row, Setting, Usage};
use super::form::Tool;
use crate::config::{Ctx, Instance};
use crate::podman;
use crate::proxy::{Access, Source};
use crate::ui::{Context, Res};

pub enum Event {
    /// What each running instance uses.
    Usage(HashMap<String, Usage>),
    Instances(Vec<Row>, Vec<Tool>, Vec<Image>),
    /// Latest version of a tool, None if it could not be found out.
    Latest(String, Option<String>),
    /// Bytes each instance takes on disk.
    Sizes(HashMap<String, u64>),
    /// A request in the log of an instance, from follower number .1.
    Log(String, u64, Access),
    LogEnded(String, u64),
    /// A line printed by the running command.
    Output(String),
    /// The running command ended; true if it succeeded.
    Done(bool),
}

/// Tools whose image is built.
fn tools(ctx: &Ctx) -> Vec<Tool> {
    let built = ctx.list_tools().into_iter().filter(|t| ctx.tool_version(t).is_some());
    built.map(|name| Tool { settings: ctx.list_settings(&name), name }).collect()
}

/// Every tool there is, with its image.
fn images(ctx: &Ctx) -> Vec<Image> {
    let image = |tool: String| Image {
        built: ctx.tool_version(&tool),
        published: ctx.load_tool(&tool).is_ok_and(|t| !t.npm_package.is_empty()),
        tool,
    };
    ctx.list_tools().into_iter().map(image).collect()
}

/// Looks up the latest versions of `tools`.
pub fn look_up(ctx: &Arc<Ctx>, tools: Vec<String>, tx: &Sender<Event>) {
    for tool in tools {
        let (ctx, tx) = (ctx.clone(), tx.clone());
        thread::spawn(move || {
            let latest = ctx.look_up_latest(&tool);
            let _ = tx.send(Event::Latest(tool, latest));
        });
    }
}

/// Settings the tool of `inst` offers, and those that are on.
fn settings(ctx: &Ctx, inst: &Instance) -> Vec<Setting> {
    let tool = inst.tool_name().unwrap_or_default();
    let on = inst.settings().unwrap_or_default();
    let all: BTreeSet<String> = ctx.list_settings(&tool).into_iter().chain(on.clone()).collect();
    all.into_iter()
        .map(|name| Setting {
            description: ctx.setting_description(&tool, &name),
            on: on.contains(&name),
            name,
        })
        .collect()
}

fn rows(ctx: &Ctx) -> Vec<Row> {
    let states = podman::instance_containers();
    let state = |c: &str| states.get(c).map_or("missing", |c| c.state.as_str());
    let mut rows = Vec::new();
    for name in ctx.configured_instances() {
        let Ok(inst) = ctx.instance(&name) else {
            continue;
        };
        let (agent, proxy) = (state(&inst.agent()), state(&inst.proxy()));
        let mut summary = inst.summary(agent, proxy);
        if let Ok(below) = Path::new(&summary.workspace).strip_prefix(&ctx.home) {
            summary.workspace = Path::new("~").join(below).display().to_string();
        }
        rows.push(Row {
            summary,
            proxy: proxy.into(),
            allowlist: Source::ALL
                .into_iter()
                .flat_map(|s| {
                    let l: BTreeSet<_> =
                        inst.domains_from(s).unwrap_or_default().into_iter().collect();
                    l.into_iter().map(move |d| (s, d))
                })
                .collect(),
            packages: inst.packages().unwrap_or_default(),
            settings: settings(ctx, &inst),
            yolo_args: inst.load_tool().map(|t| t.yolo_args).unwrap_or_default(),
            sessions: inst.sessions(),
            outdated: states.get(&inst.agent()).map(|c| inst.outdated(c)).unwrap_or_default(),
        });
    }
    rows
}

/// CPU time a container had used at some time.
type Sample = (Instant, u64);

/// What the agent of each running instance uses. `last` holds the CPU times
/// of the call before; the difference is what is used now.
fn usage(last: &mut HashMap<String, Sample>) -> HashMap<String, Usage> {
    let mut samples = HashMap::new();
    let mut usage = HashMap::new();
    for (container, s) in podman::stats() {
        let Some(name) = container.strip_prefix("pd-").and_then(|n| n.strip_suffix("-agent"))
        else {
            continue;
        };
        let now = Instant::now();
        // Less than before: it was started again.
        let cpu = last.get(name).filter(|(_, cpu)| s.cpu >= *cpu).map(|(then, cpu)| {
            let passed = (now - *then).as_nanos().max(1);
            (u128::from(s.cpu - cpu) * 100 / passed) as u64
        });
        samples.insert(name.to_string(), (now, s.cpu));
        usage.insert(name.to_string(), Usage { cpu, memory: s.memory });
    }
    *last = samples;
    usage
}

/// Sends the instances every 2 seconds, their usage every 5, and their sizes,
/// which take longer to find out, every minute. All also when their channel in
/// the result gets a message, until one of the channels closes.
pub fn poll(ctx: Arc<Ctx>, tx: &Sender<Event>) -> [Sender<()>; 3] {
    let every = |secs, tx: Sender<Event>, mut event: Box<dyn FnMut() -> Event + Send>| {
        let (wake, woken) = channel();
        thread::spawn(move || {
            while tx.send(event()).is_ok() {
                if woken.recv_timeout(Duration::from_secs(secs))
                    == Err(RecvTimeoutError::Disconnected)
                {
                    break;
                }
                // Once is enough for all messages so far.
                while woken.try_recv().is_ok() {}
            }
        });
        wake
    };
    let mut last = HashMap::new();
    [
        every(5, tx.clone(), Box::new(move || Event::Usage(usage(&mut last)))),
        every(
            2,
            tx.clone(),
            Box::new(move || Event::Instances(rows(&ctx), tools(&ctx), images(&ctx))),
        ),
        every(60, tx.clone(), Box::new(|| Event::Sizes(podman::instance_sizes()))),
    ]
}

/// Follows the proxy log of an instance until dropped.
pub struct Follower {
    child: Child,
}

impl Follower {
    pub fn new(name: &str, id: u64, tx: Sender<Event>) -> Res<Self> {
        // stdout and stderr share a pipe, so that lines stay in order.
        let (reader, writer) = std::io::pipe()?;
        let mut cmd =
            podman::command(&["logs", "--follow", "--tail", "1000", &format!("pd-{name}-proxy")]);
        cmd.stdout(writer.try_clone()?).stderr(writer);
        let child = cmd.spawn().context(|| "cannot run podman".into())?;
        let name = name.to_string();
        thread::spawn(move || {
            for line in BufReader::new(reader).split(b'\n').map_while(Result::ok) {
                if let Some(a) = Access::parse(&line)
                    && tx.send(Event::Log(name.clone(), id, a)).is_err()
                {
                    return;
                }
            }
            let _ = tx.send(Event::LogEnded(name, id));
        });
        Ok(Follower { child })
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// This program with `args`.
pub fn paddock(args: &[&str]) -> Res<Command> {
    let mut c = Command::new(std::env::current_exe()?);
    c.args(args);
    Ok(c)
}

/// Runs a paddock command in the background and sends what it prints.
pub fn run_command(args: &[&str], tx: Sender<Event>) -> Res<()> {
    let (reader, writer) = std::io::pipe()?;
    let mut cmd = paddock(args)?;
    cmd.stdin(Stdio::null()).stdout(writer.try_clone()?).stderr(writer);
    let mut child = cmd.spawn().context(|| "cannot run paddock".into())?;
    drop(cmd);
    thread::spawn(move || {
        for line in BufReader::new(reader).split(b'\n').map_while(Result::ok) {
            let _ = tx.send(Event::Output(String::from_utf8_lossy(&line).into_owned()));
        }
        let _ = tx.send(Event::Done(child.wait().is_ok_and(|s| s.success())));
    });
    Ok(())
}
