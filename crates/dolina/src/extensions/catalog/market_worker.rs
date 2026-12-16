//! Market Workers have a different admission path from local folders. There
//! are no production roots yet. Only the isolated test transport can provision
//! short-lived keys and request an installation.
use super::{Library, Plugin, PluginSource, Result, err, market_signature as signature};
use serde::{Deserialize, Serialize};
use signature::{Entry, Trust, Verified, Watermark};
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Receipt {
    source: String,
    release: String,
    author: String,
    sequence: u64,
    release_hash: String,
}

fn now() -> u64 {
    agent_core::now_ms() / 1000
}

fn trusted<T>(root: &Path, market: &str, check: impl FnOnce(&Trust<'_>) -> Result<T>) -> Result<T> {
    if !cfg!(target_os = "macos") {
        return Err("当前平台未开放市场 Worker".into());
    }
    // Never read keys from the marketplace, the plugin or a user profile.
    #[cfg(test)]
    if let Some(keys) = tests::keys(root, market) {
        let authors = [signature::Author {
            id: &keys.id,
            name: "测试作者",
            key: keys.author,
        }];
        return check(&Trust {
            market,
            name: "隔离测试市场",
            reviewer: keys.reviewer,
            authors: &authors,
        });
    }
    let _ = (root, market, check);
    Err("没有为此市场配置受信任的审核密钥".into())
}

fn watermark(library: &Library, market: &str) -> Result<Watermark> {
    let value = library
        .market_reviews
        .get(market)
        .ok_or("没有已确认的市场审核记录")?;
    serde_json::from_value(value.clone()).map_err(err)
}

fn source(plugin: &Plugin) -> Result<(&str, &str, &Receipt)> {
    let Some(PluginSource::Market { market, entry }) = &plugin.source else {
        return Err("插件来源不是已审核市场".into());
    };
    let receipt = plugin
        .worker
        .as_ref()
        .and_then(|w| w.market.as_ref())
        .ok_or("市场安装缺少凭据")?;
    Ok((&market.url, entry, receipt))
}

fn verify_saved(root: &Path, state: &Library, plugin: &Plugin) -> Result<Verified> {
    let (url, name, receipt) = source(plugin)?;
    let entry = Entry {
        market: url,
        name,
        source: &receipt.source,
        version: &plugin.version,
        commit: plugin.sha.as_deref().ok_or("缺少来源提交")?,
        release: receipt.release.as_bytes(),
        dir: &plugin.dir,
    };
    trusted(root, url, |trust| {
        let proof = signature::verify(trust, entry, now(), &watermark(state, url)?)?;
        let worker = plugin.worker.as_ref().ok_or("缺少 Worker")?;
        if proof.id() != plugin.id
            || proof.author_key_id() != receipt.author
            || proof.release_hash() != receipt.release_hash
            || proof.sequence() < receipt.sequence
            || proof.fingerprint() != worker.digest
            || serde_json::to_value(&worker.manifest).map_err(err)?
                != serde_json::to_value(proof.manifest()).map_err(err)?
        {
            return Err("市场安装凭据与当前快照不符".into());
        }
        Ok(proof)
    })
}

// The check also runs after mutations, before notifying live workers. A
// disabled or malformed installation remains visible and can be uninstalled.
pub(in crate::extensions) fn apply_policy(root: &Path, state: &mut Library) {
    for i in 0..state.plugins.len() {
        let plugin = &state.plugins[i];
        if plugin.on
            && plugin.worker.as_ref().is_some_and(|review| {
                review.market.is_some()
                    || matches!(plugin.source, Some(PluginSource::Market { .. }))
            })
            // Signed desktop packages have a publisher receipt covering the
            // entire snapshot, including the worker. Other markets require
            // their own channel receipt and revocation checks.
            && if plugin.desktop.is_some() && plugin.worker.as_ref().is_some_and(|w| w.market.is_none()) {
                crate::plugins::desktop::verify_snapshot(plugin).is_err()
            } else {
                verify_saved(root, state, plugin).is_err()
            }
        {
            state.plugins[i].on = false;
        }
    }
}

pub(super) struct Checked {
    proof: Verified,
    rollback: bool,
    installed: Option<serde_json::Value>,
    previous: Option<serde_json::Value>,
}

fn identity(plugin: Option<&Plugin>) -> Result<Option<serde_json::Value>> {
    plugin.map(serde_json::to_value).transpose().map_err(err)
}

impl Checked {
    pub(super) fn rollback(&self) -> bool {
        self.rollback
    }
    pub(super) fn validate(&self, root: &Path, state: &Library, target: &Plugin) -> Result<()> {
        let current = state.plugins.iter().find(|p| p.id == target.id);
        if self.installed != identity(current)?
            || self.previous != identity(state.plugin_previous.get(&target.id))?
        {
            return Err("安装实例或授权已变化，请重新审核".into());
        }
        let proof = verify_saved(root, state, target)?;
        if proof.sequence() != self.proof.sequence()
            || proof.release_hash() != self.proof.release_hash()
            || proof.commit() != self.proof.commit()
            || proof.envelope() != self.proof.envelope()
        {
            return Err("市场审核已变化，请重新核对".into());
        }
        Ok(())
    }
}

// The first milestone is intentionally limited to a local Git repository.
// Public distributions have no signing keys, no test endpoint and no bypass.
#[cfg(test)]
mod channel;
#[cfg(test)]
mod tests;
