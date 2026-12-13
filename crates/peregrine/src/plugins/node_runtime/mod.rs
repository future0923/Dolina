//! Runtime selection is a host operation, performed after consent on the
//! install/activation thread. Neither rendering nor reading a manifest fetches code.
mod artifacts;
mod cache;

use crate::extensions::{Plugin, Result};
use peregrine_plugin_api::runtime::NodeRuntime;
use semver::Version;
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

#[derive(Clone, Debug)]
pub(crate) struct Node {
    pub path: PathBuf,
    // Keep the selected runtime until the last user of this process/snapshot exits.
    _lease: Option<Arc<File>>,
}

impl From<PathBuf> for Node {
    fn from(path: PathBuf) -> Self {
        Self { path, _lease: None }
    }
}

pub(crate) fn requirement(plugin: &Plugin) -> Option<&NodeRuntime> {
    if let Some(review) = &plugin.worker {
        review.manifest.runtime.as_ref()
    } else {
        plugin.declarations.runtime.as_ref()
    }
}

pub(crate) fn prepare(root: &Path, plugin: &Plugin) -> Result<Option<Node>> {
    requirement(plugin)
        .map(|req| resolve(root, req))
        .transpose()
}

pub(crate) fn worker(root: &Path, req: Option<&NodeRuntime>) -> Result<Node> {
    match req {
        None => super::worker::node().map(Node::from),
        Some(req) => resolve(root, req),
    }
}

// The application bundle is immutable for the lifetime of a desktop process.
// A signed-in user can still install/upgrade the plugin without restarting it.
fn bundled() -> Option<&'static (PathBuf, Version)> {
    static BUNDLED: OnceLock<Option<(PathBuf, Version)>> = OnceLock::new();
    BUNDLED
        .get_or_init(|| {
            let path = super::worker::bundled_node()?;
            let bin = path.parent()?;
            if !agent_core::executable(&bin.join(if cfg!(windows) { "npm.cmd" } else { "npm" }))
                || !bin
                    .parent()?
                    .join("lib/node_modules/npm/bin/npm-cli.js")
                    .is_file()
            {
                return None;
            }
            let out = std::process::Command::new(&path)
                .arg("--version")
                .env_clear()
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let version = Version::parse(
                std::str::from_utf8(&out.stdout)
                    .ok()?
                    .trim()
                    .strip_prefix('v')?,
            )
            .ok()?;
            Some((path, version))
        })
        .as_ref()
}

fn compatible(req: &NodeRuntime, v: &Version) -> bool {
    v.major >= 20 && v.pre.is_empty() && req.matches(v)
}

pub(crate) fn resolve(root: &Path, req: &NodeRuntime) -> Result<Node> {
    select(root, req, bundled(), artifacts::install)
}

fn select(
    root: &Path,
    req: &NodeRuntime,
    shipped: Option<&(PathBuf, Version)>,
    install: impl Fn(&Version, &Path) -> Result<()>,
) -> Result<Node> {
    req.validate()?;
    if let Some((path, _)) = shipped.filter(|(_, v)| compatible(req, v)) {
        return Ok(path.clone().into());
    }
    let choices: Vec<_> = artifacts::available()
        .into_iter()
        .filter(|v| compatible(req, v))
        .collect();
    let Some(newest) = choices.first() else {
        return Err(format!(
            "当前平台没有匹配 Node {} 的受信任版本，请更新 Peregrine 或核对插件声明",
            req.node
        ));
    };
    let parent = cache::directory(root)?;
    // Prefer an already verified, compatible installation even if a later
    // compatible major could be downloaded. Offline runs must not hit the network.
    for v in &choices {
        if let Some(node) = cache::cached(&parent, v)? {
            return Ok(node);
        }
    }
    cache::ensure(&parent, newest, install)
}

// Collection is best effort. It never removes a bundle, user installation,
// disabled plugin's only runtime, rollback target, or leased cache entry.
pub(crate) fn cleanup(root: &Path) {
    if let Err(error) = cache::collect(root, std::time::Duration::from_secs(7 * 24 * 3600)) {
        log::warn!("Node 缓存清理推迟，{error}");
    }
}

#[cfg(test)]
mod tests;
