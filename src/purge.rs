// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! Removing everything paddock created for this user.

use std::collections::BTreeSet;

use crate::config::Ctx;
use crate::fsutil::{exists_or_link, find_program, remove_all};
use crate::image;
use crate::podman::{self, LABEL};
use crate::ui::{Res, confirm, err_line};
use crate::validate::is_name;

/// Names of all instances: configured ones plus any whose podman objects are
/// left over without a config.
pub fn all_instance_names(ctx: &Ctx) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = ctx.configured_instances().into_iter().collect();
    // Object names, not label values: some podman versions cannot index
    // .Labels here.
    let filter = format!("label={LABEL}");
    let lists: [(&[&str], &str, &[&str]); 3] = [
        (&["ps", "-a"], "{{.Names}}", &["-agent", "-proxy"]),
        (&["volume", "ls"], "{{.Name}}", &["-home"]),
        (&["network", "ls"], "{{.Name}}", &["-int", "-ext"]),
    ];
    for (list, format, suffixes) in lists {
        for o in podman::lines(&[list, &["--filter", &filter, "--format", format]].concat()) {
            let name = o
                .strip_prefix("pd-")
                .and_then(|n| suffixes.iter().find_map(|s| n.strip_suffix(s)))
                .filter(|n| is_name(n));
            names.extend(name.map(String::from));
        }
    }
    names
}

/// Removes all instances (containers, networks, home volumes), the paddock
/// images and the config dir. Workspaces are never touched. Meant to run
/// before uninstalling paddock; works without a data dir.
pub fn purge(ctx: &Ctx, force: bool, keep_images: bool) -> Res<()> {
    let mut images = Vec::new();
    let names = if find_program("podman").is_some() {
        if !keep_images {
            images = image::all_images();
        }
        all_instance_names(ctx)
    } else {
        warn!("podman not found; only removing the config dir");
        ctx.configured_instances().into_iter().collect()
    };
    let config = &ctx.config_dir;
    let have_config = exists_or_link(config);
    if names.is_empty() && images.is_empty() && !have_config {
        info!("nothing to purge");
        return Ok(());
    }
    err_line("paddock purge removes:");
    for n in &names {
        let ws = match ctx.instance(n)?.recorded_workspace() {
            Some(ws) => format!("workspace {} is kept", ws.display()),
            None => "no config left".into(),
        };
        err_line(&format!("  instance {n:<20} containers, networks, home volume (login); {ws}"));
    }
    for i in &images {
        err_line(&format!("  image    {i}"));
    }
    if have_config {
        err_line(&format!(
            "  config   {} (settings, overrides, instance definitions)",
            config.display()
        ));
    }
    if !force && !confirm("Remove all of this? This cannot be undone.")? {
        die!("aborted");
    }

    for n in &names {
        ctx.instance(n)?.remove_podman_objects()?;
        info!("removed instance '{n}'");
    }
    for i in &images {
        // An instance image was removed with its instance.
        if !podman::exists("image", i) {
            continue;
        }
        if podman::succeeds(&["rmi", i]) {
            info!("removed image {i}");
        } else {
            warn!("could not remove image {i} (still used by a container?)");
        }
    }
    if have_config {
        remove_all(config)?;
        info!("removed {}", config.display());
    }
    info!("purge done; workspaces were not touched");
    Ok(())
}
