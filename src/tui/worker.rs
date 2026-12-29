// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! Background work of the TUI: polling podman, following a proxy log and
//! running paddock commands. Results arrive as events on a channel.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use super::app::Row;
use crate::config::Ctx;
use crate::podman;
use crate::proxy::{Access, Source};
use crate::ui::{Context, Res};

pub enum Event {
    Instances(Vec<Row>),
    /// A request in the log of follower number .0.
    Log(u64, Access),
    LogEnded(u64),
    /// A line printed by the running command.
    Output(String),
    /// The running command ended; true if it succeeded.
    Done(bool),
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
        rows.push(Row {
            summary: inst.summary(agent, proxy),
            proxy: proxy.into(),
            allowlist: Source::ALL
                .into_iter()
                .flat_map(|s| {
                    let l: BTreeSet<_> =
                        inst.domains_from(s).unwrap_or_default().into_iter().collect();
                    l.into_iter().map(move |d| (s, d))
                })
                .collect(),
            yolo_args: inst.load_tool().map(|t| t.yolo_args).unwrap_or_default(),
            outdated: states.get(&inst.agent()).map(|c| inst.outdated(c)).unwrap_or_default(),
        });
    }
    rows
}

/// Sends the instances every 2 seconds, and at once when `wake` gets a
/// message, until one of the channels closes.
pub fn poll_instances(ctx: Arc<Ctx>, wake: Receiver<()>, tx: Sender<Event>) {
    thread::spawn(move || {
        while tx.send(Event::Instances(rows(&ctx))).is_ok() {
            if wake.recv_timeout(Duration::from_secs(2)) == Err(RecvTimeoutError::Disconnected) {
                break;
            }
        }
    });
}

/// Follows the log of a proxy container until dropped.
pub struct Follower {
    child: Child,
}

impl Follower {
    pub fn new(container: &str, id: u64, tx: Sender<Event>) -> Res<Self> {
        // stdout and stderr share a pipe, so that lines stay in order.
        let (reader, writer) = std::io::pipe()?;
        let mut cmd = podman::command(&["logs", "--follow", "--tail", "1000", container]);
        cmd.stdout(writer.try_clone()?).stderr(writer);
        let child = cmd.spawn().context(|| "cannot run podman".into())?;
        thread::spawn(move || {
            for line in BufReader::new(reader).split(b'\n').map_while(Result::ok) {
                if let Some(a) = Access::parse(&line)
                    && tx.send(Event::Log(id, a)).is_err()
                {
                    return;
                }
            }
            let _ = tx.send(Event::LogEnded(id));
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
