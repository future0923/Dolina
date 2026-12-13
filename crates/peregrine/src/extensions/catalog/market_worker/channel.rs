//! Both local inputs use the same signer, review, scope and permission checks.
//! No market-facing UI or remote Worker trust is enabled.
use super::super::{
    Market, PluginDraft, WorkerConsent, WorkerReview, commit_worker, git_sha,
    market_offline::Offline,
    market_snapshot::{Package, Snapshot},
    read_plugin,
};
use super::*;
use semver::Version;
use std::path::PathBuf;

pub(super) struct Feed {
    pub profile: PathBuf,
    pub repo: PathBuf,
    pub url: String,
}

pub(super) struct Preview {
    pub draft: PluginDraft,
    pub(super) change: Checked,
}

enum Input {
    Repository(Snapshot),
    Archive(Offline),
}

impl Input {
    fn entry(self, name: &str) -> Result<Package> {
        match self {
            Self::Repository(snapshot) => snapshot.entry(name),
            Self::Archive(offline) => offline.entry(name),
        }
    }
}

impl Feed {
    fn current(&self) -> Result<(String, Input)> {
        let (commit, snapshot, bytes) = if self.repo.symlink_metadata().map_err(err)?.is_file() {
            let (hash, offline) = Offline::open(&self.repo)?;
            let bytes = offline.reviews()?;
            (hash, Input::Archive(offline), bytes)
        } else {
            let commit = git_sha(&self.repo).ok_or("无法获取审核仓库的当前提交")?;
            let snapshot = Snapshot::open(&self.repo, &commit)?;
            let bytes = snapshot.reviews()?;
            (commit, Input::Repository(snapshot), bytes)
        };
        // Commit an authenticated review even if resolving the selected entry
        // fails, consent is declined or the publisher has removed the package.
        trusted(&self.profile, &self.url, |trust| {
            Library::update(&self.profile, |state| {
                let mut mark = if state.market_reviews.contains_key(&self.url) {
                    watermark(state, &self.url)?
                } else {
                    Watermark::default()
                };
                signature::refresh(trust, &bytes, now(), &mut mark)?;
                state
                    .market_reviews
                    .insert(self.url.clone(), serde_json::to_value(mark).map_err(err)?);
                Ok(())
            })
        })?;
        Ok((commit, snapshot))
    }

    pub(super) fn refresh(&self) -> Result<()> {
        self.current().map(|_| ())
    }

    pub(super) fn preview(&self, name: &str) -> Result<Preview> {
        let (commit, snapshot) = self.current()?;
        let package = snapshot.entry(name)?;
        let state = Library::load(&self.profile)?;
        let (proof, market) = trusted(&self.profile, &self.url, |trust| {
            let checked = signature::verify(
                trust,
                Entry {
                    market: &self.url,
                    name: &package.name,
                    source: &package.source,
                    version: &package.version,
                    commit: &commit,
                    release: &package.release,
                    dir: package.dir.path(),
                },
                now(),
                &watermark(&state, &self.url)?,
            )?;
            Ok((
                checked,
                Market {
                    name: trust.name.into(),
                    url: self.url.clone(),
                },
            ))
        })?;
        let mut draft = read_plugin(package.dir.path())?;
        draft.plugin.source = Some(PluginSource::Market {
            market,
            entry: name.into(),
        });
        draft.plugin.sha = Some(commit);
        draft.plugin.worker.as_mut().ok_or("缺少 Worker")?.market = Some(Receipt {
            source: proof.source().into(),
            release: String::from_utf8(package.release).map_err(err)?,
            author: proof.author_key_id().into(),
            sequence: proof.sequence(),
            release_hash: proof.release_hash().into(),
        });
        prepare(&state, draft, proof, false)
    }

    pub(super) fn rollback(&self, id: &str) -> Result<Preview> {
        self.refresh()?;
        let state = Library::load(&self.profile)?;
        let old = state.plugin_previous.get(id).ok_or("没有可回退的版本")?;
        let (url, _, receipt) = source(old)?;
        if url != self.url {
            return Err("回退市场与安装来源不符".into());
        }
        let proof = verify_saved(&self.profile, &state, old)?;
        let mut draft = read_plugin(&old.dir)?;
        draft.plugin.source = old.source.clone();
        draft.plugin.sha = old.sha.clone();
        draft.plugin.worker.as_mut().ok_or("旧快照已改变")?.market = Some(receipt.clone());
        prepare(&state, draft, proof, true)
    }

    pub(super) fn confirm(&self, preview: Preview, consent: WorkerConsent) -> Result<()> {
        let proof = &preview.change.proof;
        // Never use the browsing cache for either approval. Re-fetch the
        // exact release, or, for rollback, validate the saved original release
        // against the latest reviews without relying on its old listing.
        let fresh = if preview.change.rollback() {
            self.rollback(proof.id())?
        } else {
            self.preview(proof.entry())?
        };
        let checked = &fresh.change.proof;
        if checked.commit() != proof.commit()
            || checked.market() != proof.market()
            || checked.envelope() != proof.envelope()
            || checked.sequence() != proof.sequence()
            || fresh.change.installed != preview.change.installed
            || fresh.change.previous != preview.change.previous
        {
            return Err("预览后版本、授权或审核有变化，请重新核对".into());
        }
        // Accept no permissions or installer state supplied by the preview
        // caller. Also reject a changed original staging tree, even though
        // the freshly verified copy is the one that will be committed.
        if crate::plugins::worker::fingerprint(&preview.draft.plugin.dir)? != proof.fingerprint() {
            return Err("预览文件已改变".into());
        }
        commit_worker(&self.profile, fresh.draft, consent, Some(fresh.change))
    }
}

fn prepare(
    state: &Library,
    mut draft: PluginDraft,
    proof: Verified,
    rollback: bool,
) -> Result<Preview> {
    let current = state.plugins.iter().find(|p| p.id == proof.id());
    if let Some(old) = current {
        let (market, name, receipt) = source(old)?;
        if market != proof.market()
            || name != proof.entry()
            || receipt.source != proof.source()
            || receipt.author != proof.author_key_id()
        {
            return Err("拒绝跨来源或作者更换 Worker".into());
        }
        let from = Version::parse(&old.version).map_err(err)?;
        let to = Version::parse(proof.version()).map_err(err)?;
        if !matches!(
            (rollback, to.cmp_precedence(&from)),
            (false, std::cmp::Ordering::Greater) | (true, std::cmp::Ordering::Less)
        ) {
            return Err("版本不符合升级或回退顺序".into());
        }
    } else if rollback {
        return Err("插件已经卸载".into());
    }
    let worker = draft.plugin.worker.as_ref().ok_or("缺少插件权限")?;
    if proof.id() != draft.plugin.id
        || proof.version() != draft.plugin.version
        || proof.fingerprint() != worker.digest
    {
        return Err("签名与暂存目录不匹配".into());
    }
    let required = match current
        .and_then(|p| p.worker.as_ref())
        .filter(|_| !rollback)
    {
        None => worker.manifest.capabilities.clone(),
        Some(old) => worker
            .manifest
            .capabilities
            .difference(&old.manifest.capabilities)
            .copied()
            .collect(),
    };
    draft.worker_review = Some(WorkerReview {
        previous: current.cloned(),
        required,
    });
    let previous = identity(state.plugin_previous.get(proof.id()))?;
    Ok(Preview {
        draft,
        change: Checked {
            rollback,
            proof,
            previous,
            installed: identity(current)?,
        },
    })
}
