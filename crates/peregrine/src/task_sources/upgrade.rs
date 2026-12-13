//! Carry only saved login metadata across a reviewed, signed desktop update.
//! Executable leases, MCP grants and writes still require the new snapshot.
use super::*;
use crate::extensions::{Library, Plugin, PluginScope};
use crate::plugins::{desktop, worker};
use peregrine_plugin_api::ui::View;
use semver::Version;

/// Called after publication and on cold start (including an update performed
/// by an older host). The adjacent library snapshots are the install receipt.
/// A later revoke/regrant or scope change must never revive an older login.
pub(crate) fn restore(root: &Path) {
    let Ok(current) = Library::load(root) else {
        return;
    };
    let candidates = current.plugins.iter().filter(|p| {
        p.on && p.desktop.is_some()
            && p.worker.as_ref().is_some_and(|w| {
                w.approved_views.values().any(|v| {
                    v.surface == Surface::TaskSource
                        && w.view_epochs.get(&v.id) == Some(&current.revision)
                })
            })
    });
    let mut before = None;
    for plugin in candidates {
        let Some(exports) = desktop::get(&plugin.id, &plugin.dir) else {
            continue;
        };
        if before.is_none() {
            let Ok(Some(saved)) = extensions::read_json::<Library>(&root.join("library.json.bak"))
            else {
                return;
            };
            if saved.v != current.v || saved.revision.checked_add(1) != Some(current.revision) {
                return;
            }
            before = Some(saved);
        }
        let Some(old) = before
            .as_ref()
            .and_then(|lib| lib.plugins.iter().find(|p| p.id == plugin.id))
        else {
            continue;
        };
        if current
            .plugin_previous
            .get(&plugin.id)
            .is_none_or(|p| p.dir != old.dir || p.desktop != old.desktop)
        {
            continue;
        }
        if let Some((previous, next)) = compatible(old, plugin) {
            for item in exports.tasks {
                let adapter = &item.adapter;
                let Some(view) = next.approved_views.get(adapter.source) else {
                    continue;
                };
                if view.surface != Surface::TaskSource
                    || adapter.plugin != plugin.id
                    || !extensions::valid_id(adapter.revision)
                    || !adapter.fingerprints.contains(&next.digest.as_str())
                {
                    continue;
                }
                if migrate(
                    root,
                    plugin,
                    previous,
                    next,
                    view,
                    current.revision,
                    adapter.revision,
                )
                .is_err()
                {
                    log::warn!("Could not carry over a saved connection for {}", plugin.id);
                }
            }
        }
    }
}

fn compatible<'a>(
    old: &'a Plugin,
    new: &'a Plugin,
) -> Option<(&'a worker::Review, &'a worker::Review)> {
    let (a, b) = (old.worker.as_ref()?, new.worker.as_ref()?);
    if old.id != new.id
        || !old.on
        || !new.on
        || old.scope != new.scope
        || new.scope == PluginScope::Manual
        || old.dir == new.dir
        || old.desktop.is_none()
        || new.desktop.is_none()
        || !Version::parse(&new.version)
            .ok()?
            .cmp_precedence(&Version::parse(&old.version).ok()?)
            .is_gt()
        || a.storage != b.storage
        || !extensions::valid_id(a.storage.as_deref()?)
        || a.observe != b.observe
        || a.approved_views != b.approved_views
        || a.manifest.capabilities != b.manifest.capabilities
        || !b
            .manifest
            .capabilities
            .contains(&peregrine_plugin_api::Capability::Network)
        || a.manifest.api != b.manifest.api
        || serde_json::to_value(&a.manifest.contributes).ok()?
            != serde_json::to_value(&b.manifest.contributes).ok()?
    {
        return None;
    }
    // Both signatures must validate against the same host-pinned public key.
    // The previous SDK may be obsolete. Do not load its native code.
    desktop::verify_predecessor(old).ok()?;
    desktop::verify_snapshot(new).ok()?;
    for (plugin, review) in [(old, a), (new, b)] {
        let inspected = worker::inspect(&plugin.dir).ok()??;
        if inspected.digest != review.digest
            || serde_json::to_value(&inspected.manifest).ok()?
                != serde_json::to_value(&review.manifest).ok()?
        {
            return None;
        }
    }
    Some((a, b))
}

fn migrate(
    root: &Path,
    plugin: &Plugin,
    old: &worker::Review,
    new: &worker::Review,
    view: &View,
    epoch: u64,
    revision: &str,
) -> Result<()> {
    let Some(&prior) = old.view_epochs.get(&view.id) else {
        return Ok(());
    };
    if prior >= epoch
        || new.view_epochs.get(&view.id) != Some(&epoch)
        || !new.manifest.contributes.views.contains(view)
        || !extensions::valid_id(&view.id)
    {
        return Ok(());
    }
    let Some(storage) = new.storage.as_deref() else {
        return Ok(());
    };
    let from = native::marker(revision, &old.digest, prior);
    let to = native::marker(revision, &new.digest, epoch);
    let base = root
        .canonicalize()
        .map_err(extensions::err)?
        .join("task-sources")
        .join(storage)
        .join(&view.id);
    if !base.is_dir() || base.canonicalize().ok().as_ref() != Some(&base) {
        return Ok(());
    }

    for entry in fs::read_dir(&base).map_err(extensions::err)?.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if shared(view) {
            if name != "shared" {
                continue;
            }
        } else if name.len() != 64 || !name.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let folder = entry.path();
        let path = folder.join("connection.json");
        if !entry.file_type().is_ok_and(|t| t.is_dir())
            || !path.is_file()
            || path.is_symlink()
            || folder.join("connection.lock").is_symlink()
        {
            continue;
        }
        let _lock = cleanup::lock(&folder)?;
        let Some(mut cfg) = read::<Config>(&path, 65536) else {
            continue;
        };
        if cfg.adapter.as_deref() != Some(&from) || !extensions::valid_id(&cfg.revision) {
            continue;
        }
        // A concurrent disconnect wins. Never read, move or rewrite a secret.
        let live = Library::load(root)?;
        if live.revision != epoch
            || !live.plugins.iter().any(|p| {
                p.id == plugin.id && p.dir == plugin.dir && p.on && p.desktop == plugin.desktop
            })
        {
            return Ok(());
        }
        cfg.adapter = Some(to.clone());
        cfg.allow_write = false;
        cfg.write_id.clear();
        store(&path, &cfg)?;

        CONNECTION_VERSION.fetch_add(1, std::sync::atomic::Ordering::Release);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
