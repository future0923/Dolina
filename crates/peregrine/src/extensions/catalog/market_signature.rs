//! Offline verifier for PLUGIN_MARKET_DESIGN §3. There is no default trust root.
//! The caller selects a trusted market, reads *one* fixed commit into a private
//! staging directory and persists each successful refresh before offering a
//! package. None of these functions install, start, fetch, or authorize a Worker.

use super::{Result, err};
use crate::plugins::{manifest, worker};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ring::signature::{ED25519, UnparsedPublicKey};
use semver::Version;
use serde::{
    Deserialize, Serialize,
    de::{self, DeserializeOwned},
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read as _},
    path::Path,
};

const RELEASE: &str = "peregrine.release.v1";
const REVIEWS: &str = "peregrine.reviews.v1";
const RELEASE_MAX: usize = 64 * 1024;
const REVIEWS_MAX: usize = 1024 * 1024;
const LIFETIME: u64 = 86_400;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Author<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub key: [u8; 32],
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Trust<'a> {
    pub market: &'a str,
    pub name: &'a str,
    pub reviewer: [u8; 32],
    pub authors: &'a [Author<'a>],
}

#[derive(Clone, Copy)]
pub(crate) struct Entry<'a> {
    pub market: &'a str,
    pub name: &'a str,
    pub source: &'a str,
    pub version: &'a str,
    pub commit: &'a str,
    pub release: &'a [u8],
    pub dir: &'a Path,
}

fn label(text: &str) -> bool {
    !text.trim().is_empty() && !text.chars().any(char::is_control)
}

impl Trust<'_> {
    fn validate(&self) -> Result<()> {
        if !self.market.starts_with("https://")
            || self.market.contains(['\\', ' '])
            || !label(self.market)
            || super::git_url(self.market)? != self.market
            || !label(self.name)
            || self.authors.is_empty()
            || self.reviewer == [0; 32]
        {
            return Err("市场没有有效的 HTTPS 信任配置".into());
        }
        let mut ids = BTreeSet::new();
        for author in self.authors {
            if !manifest::namespace_id(author.id)
                || !ids.insert(author.id)
                || !label(author.name)
                || author.key == self.reviewer
                || author.key == [0; 32]
            {
                return Err("作者信任配置无效或与审核密钥重复".into());
            }
        }
        Ok(())
    }
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// Named serde structs reject duplicate fields at every level. A struct's
// positional array encoding is not part of this signed JSON protocol.
fn object<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err("签名记录必须是 JSON 对象".into());
    }
    serde_json::from_slice(bytes).map_err(err)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Envelope {
    key_id: String,
    payload: String,
    signature: String,
}

impl Envelope {
    fn read(bytes: &[u8], max: usize) -> Result<Self> {
        if bytes.len() > max {
            return Err("签名信封超过大小限制".into());
        }
        object(bytes)
    }

    fn open(&self, key: &[u8; 32], domain: &str) -> Result<Vec<u8>> {
        if self.key_id != hash(key) {
            return Err("签名密钥不受信任".into());
        }
        let payload = STANDARD.decode(&self.payload).map_err(err)?;
        let signature = STANDARD.decode(&self.signature).map_err(err)?;
        let message = [domain.as_bytes(), &[0], &payload].concat();
        UnparsedPublicKey::new(&ED25519, key)
            .verify(&message, &signature)
            .map_err(|_| format!("{domain} 签名无效"))?;
        Ok(payload)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    market: String,
    entry: String,
    source: String,
    id: String,
    version: String,
    api: String,
    digest: String,
    capabilities: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Approved,
    Pending,
    Withdrawn,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Review {
    id: String,
    version: String,
    author_key_id: String,
    release_hash: String,
    status: Status,
}

impl Review {
    fn index(&self) -> Result<String> {
        if !manifest::namespace_id(&self.id)
            || Version::parse(&self.version).is_err()
            || !hex(&self.author_key_id, 64)
            || !hex(&self.release_hash, 64)
        {
            return Err("审核条目的插件标识、版本或摘要无效".into());
        }
        Ok(format!("{}@{}", self.id, self.version))
    }

    fn matches(&self, author: &str, release: &str) -> bool {
        self.author_key_id == author && self.release_hash == release
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Snapshot {
    market: String,
    sequence: u64,
    issued_at: u64,
    expires_at: u64,
    releases: Vec<Review>,
}

impl Snapshot {
    fn open(bytes: &[u8], reviewer: &[u8; 32]) -> Result<(Self, String)> {
        let payload = Envelope::read(bytes, REVIEWS_MAX)?.open(reviewer, REVIEWS)?;
        let snapshot: Self = object(&payload)?;
        if snapshot.expires_at <= snapshot.issued_at
            || snapshot.expires_at - snapshot.issued_at > LIFETIME
        {
            return Err("审核有效期必须大于零且不超过 24 小时".into());
        }
        if !snapshot.releases.is_empty() {
            // serde structs also accept tuples. Require objects for nested rows.
            let raw: serde_json::Value = object(&payload)?;
            if raw["releases"]
                .as_array()
                .is_none_or(|rows| rows.iter().any(|row| !row.is_object()))
            {
                return Err("审核条目必须是 JSON 对象".into());
            }
        }
        let mut seen = BTreeSet::new();
        let key_id = hash(reviewer);
        for review in &snapshot.releases {
            if review.author_key_id == key_id || !seen.insert(review.index()?) {
                return Err("审核密钥不能签发插件，审核条目也不能重复".into());
            }
        }
        Ok((snapshot, hash(&payload)))
    }

    fn check(&self, trust: &Trust<'_>, now: u64) -> Result<()> {
        if self.market != trust.market {
            return Err("审核快照的市场地址与信任配置不一致".into());
        }
        if !(self.issued_at..self.expires_at).contains(&now) {
            return Err("审核快照未生效或已过期".into());
        }
        Ok(())
    }
}

// Each ID + version is pinned at first sight, even if it was pending or has
// disappeared from later snapshots. Only the latest *signed* set grants access.
#[derive(Clone, Debug, Default)]
pub(crate) struct Watermark(Option<Current>);

#[derive(Clone, Debug)]
struct Current {
    reviewer: [u8; 32],
    envelope: String,
    snapshot: Snapshot,
    snapshot_hash: String,
    history: BTreeMap<String, Review>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Stored {
    reviewer: [u8; 32],
    envelope: String,
    snapshot_hash: String,
    history: Vec<Review>,
    checksum: String,
}

impl Stored {
    // Detect damaged local history. The checksum is not a trust anchor.
    fn checksum(&self) -> Result<String> {
        Ok(hash(
            &serde_json::to_vec(&(self.reviewer, &self.envelope, &self.history)).map_err(err)?,
        ))
    }
}

impl Serialize for Watermark {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let current = self
            .0
            .as_ref()
            .ok_or_else(|| serde::ser::Error::custom("没有可保存的市场审核快照"))?;
        let mut record = Stored {
            reviewer: current.reviewer,
            envelope: current.envelope.clone(),
            snapshot_hash: current.snapshot_hash.clone(),
            history: current.history.values().cloned().collect(),
            checksum: String::new(),
        };
        record.checksum = record.checksum().map_err(serde::ser::Error::custom)?;
        record.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Watermark {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let record = Stored::deserialize(deserializer)?;
        let restore = || -> Result<Self> {
            if record.checksum != record.checksum()? {
                return Err("本地审核水位损坏".into());
            }
            let (snapshot, snapshot_hash) =
                Snapshot::open(record.envelope.as_bytes(), &record.reviewer)?;
            if snapshot_hash != record.snapshot_hash {
                return Err("审核水位的快照摘要不一致".into());
            }
            let mut history = BTreeMap::new();
            for item in record.history {
                if history.insert(item.index()?, item).is_some() {
                    return Err("本地审核记录重复".into());
                }
            }
            for item in &snapshot.releases {
                let prior = history.get(&item.index()?).ok_or("缺少历史审核记录")?;
                if prior != item
                    && !(prior.status == Status::Withdrawn
                        && prior.matches(&item.author_key_id, &item.release_hash))
                {
                    return Err("本地审核记录与签名不一致".into());
                }
            }
            Ok(Self(Some(Current {
                reviewer: record.reviewer,
                envelope: record.envelope,
                snapshot,
                snapshot_hash,
                history,
            })))
        };
        restore().map_err(de::Error::custom)
    }
}

impl Watermark {
    pub(crate) fn sequence(&self) -> u64 {
        self.0.as_ref().map_or(0, |w| w.snapshot.sequence)
    }
    #[cfg(test)]
    pub(crate) fn expires_at(&self) -> u64 {
        self.0.as_ref().map_or(0, |w| w.snapshot.expires_at)
    }

    /// Latest approval status only. Call verify() to check trust, freshness,
    /// the exact author envelope and the package again before installation.
    pub(crate) fn approved(
        &self,
        id: &str,
        version: &str,
        author_key_id: &str,
        release_hash: &str,
    ) -> bool {
        let Some(w) = &self.0 else { return false };
        let Some(pin) = w.history.get(&format!("{id}@{version}")) else {
            return false;
        };
        pin.status == Status::Approved
            && pin.id == id
            && pin.version == version
            && pin.matches(author_key_id, release_hash)
            && w.snapshot.releases.contains(pin)
    }

    fn bound(&self, trust: &Trust<'_>) -> Result<()> {
        trust.validate()?;
        if self
            .0
            .as_ref()
            .is_some_and(|w| w.reviewer != trust.reviewer || w.snapshot.market != trust.market)
        {
            return Err("审核水位对应的市场或审核人已改变".into());
        }
        Ok(())
    }
}

/// Persist a successful refresh independently of any subsequent package
/// selection. Validation failures leave the old watermark entirely untouched.
#[cfg(test)]
pub(crate) fn refresh(
    trust: &Trust<'_>,
    reviews: &[u8],
    now: u64,
    watermark: &mut Watermark,
) -> Result<()> {
    watermark.bound(trust)?;
    let (snapshot, snapshot_hash) = Snapshot::open(reviews, &trust.reviewer)?;
    snapshot.check(trust, now)?;
    let mut history = BTreeMap::new();
    if let Some(old) = &watermark.0 {
        if snapshot.sequence < old.snapshot.sequence {
            return Err("拒绝回退市场审核序号".into());
        }
        if snapshot.sequence == old.snapshot.sequence {
            return if snapshot_hash == old.snapshot_hash {
                Ok(())
            } else {
                Err("相同审核序号对应不同签名内容".into())
            };
        }
        history = old.history.clone();
    }
    for item in &snapshot.releases {
        let key = item.index()?;
        if let Some(prior) = history.get(&key) {
            if !prior.matches(&item.author_key_id, &item.release_hash) {
                return Err("同一插件版本不能更换作者或签名内容".into());
            }
            if prior.status == Status::Withdrawn {
                continue;
            }
        }
        history.insert(key, item.clone());
    }
    let envelope = std::str::from_utf8(reviews).map_err(err)?.to_owned();
    watermark.0 = Some(Current {
        reviewer: trust.reviewer,
        envelope,
        snapshot,
        snapshot_hash,
        history,
    });
    Ok(())
}

#[derive(Clone, Debug)]
pub(crate) struct Verified {
    release: Release,
    manifest: Box<peregrine_plugin_api::WorkerManifest>,
    commit: String,
    envelope: Vec<u8>,
    #[cfg(test)]
    author: String,
    author_key_id: String,
    release_hash: String,
    sequence: u64,
    fingerprint: String,
}

impl Verified {
    pub(crate) fn manifest(&self) -> &peregrine_plugin_api::WorkerManifest {
        &self.manifest
    }
    pub(crate) fn id(&self) -> &str {
        &self.release.id
    }
    pub(crate) fn commit(&self) -> &str {
        &self.commit
    }
    pub(crate) fn envelope(&self) -> &[u8] {
        &self.envelope
    }
    pub(crate) fn author_key_id(&self) -> &str {
        &self.author_key_id
    }
    pub(crate) fn release_hash(&self) -> &str {
        &self.release_hash
    }
    pub(crate) fn sequence(&self) -> u64 {
        self.sequence
    }
    pub(crate) fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
}

#[cfg(test)]
impl Verified {
    pub(crate) fn version(&self) -> &str {
        &self.release.version
    }
    pub(crate) fn market(&self) -> &str {
        &self.release.market
    }
    pub(crate) fn entry(&self) -> &str {
        &self.release.entry
    }
    pub(crate) fn source(&self) -> &str {
        &self.release.source
    }
    pub(crate) fn author(&self) -> &str {
        &self.author
    }
    pub(crate) fn digest(&self) -> &str {
        &self.release.digest
    }
}

pub(crate) fn verify(
    trust: &Trust<'_>,
    entry: Entry<'_>,
    now: u64,
    watermark: &Watermark,
) -> Result<Verified> {
    watermark.bound(trust)?;
    if entry.market != trust.market
        || !label(entry.name)
        || entry.name.contains(['/', '\\'])
        || entry
            .source
            .strip_prefix("./")
            .unwrap_or(entry.source)
            .split('/')
            .any(|p| !label(p) || p.starts_with('.') || p.contains(['\\', ':']))
        || !(hex(entry.commit, 40) || hex(entry.commit, 64))
    {
        return Err("市场地址、条目、提交或包路径无效".into());
    }
    let envelope = Envelope::read(entry.release, RELEASE_MAX)?;
    let signer = trust
        .authors
        .iter()
        .find(|author| hash(&author.key) == envelope.key_id)
        .ok_or("未信任此插件作者")?;
    let payload = envelope.open(&signer.key, RELEASE)?;
    let release: Release = object(&payload)?;
    let author = trust
        .authors
        .iter()
        .find(|author| author.id == release.id && author.key == signer.key)
        .ok_or("该作者不能签发此插件")?;
    if release.api != "^1.7"
        || release.market != entry.market
        || release.entry != entry.name
        || release.source != entry.source
        || release.version != entry.version
    {
        return Err("市场条目与作者签名的发布信息不符或 API 不受支持".into());
    }
    let release_hash = hash(&payload);
    let current = watermark.0.as_ref().ok_or("缺少市场审核快照")?;
    current.snapshot.check(trust, now)?;
    if !watermark.approved(
        &release.id,
        &release.version,
        &envelope.key_id,
        &release_hash,
    ) {
        return Err("该作者签发的这个版本未获批准或已撤回".into());
    }
    let (review, digest) = inspect(entry.dir)?;
    let manifest = review.manifest;
    let mut capabilities = manifest
        .capabilities
        .iter()
        .map(|cap| cap.name())
        .collect::<Vec<_>>();
    capabilities.sort_unstable();
    if manifest.id != author.id
        || manifest.version != release.version
        || manifest.api != release.api
        || release.capabilities != capabilities
        || release.digest != digest
    {
        return Err("Worker 清单、权限或包摘要与作者签名不符".into());
    }
    Ok(Verified {
        release,
        manifest: Box::new(manifest),
        commit: entry.commit.into(),
        envelope: entry.release.to_vec(),
        #[cfg(test)]
        author: author.name.into(),
        author_key_id: envelope.key_id,
        release_hash,
        sequence: watermark.sequence(),
        fingerprint: review.digest,
    })
}

#[cfg(test)]
pub(crate) fn package_digest(dir: &Path) -> Result<String> {
    inspect(dir).map(|(_, digest)| digest)
}

fn inspect(dir: &Path) -> Result<(worker::Review, String)> {
    if !dir.symlink_metadata().map_err(err)?.is_dir() {
        return Err("Worker 不是普通目录".into());
    }
    let review = worker::inspect(dir)?.ok_or("缺少原生 Worker 清单")?;
    let m = &review.manifest;
    if m.api != "^1.7" {
        return Err("市场只接受 Worker API ^1.7".into());
    }
    // The first market channel accepts just the team-workflow package
    // layout. Local SDK packs may declare other files, including package.json
    // or launchers. Listing those in a signed manifest cannot opt them in.
    if m.main != "main.mjs" || !(m.files.is_empty() || m.files == ["sdk.mjs"]) {
        return Err("此市场渠道仅允许根清单、main.mjs 和可选的 sdk.mjs".into());
    }
    let files: BTreeSet<&str> = [manifest::FILE, m.main.as_str()]
        .into_iter()
        .chain(m.files.iter().map(String::as_str))
        .collect();
    let mut expected = files.clone();
    for item in fs::read_dir(dir).map_err(err)? {
        let item = item.map_err(err)?;
        if !item.file_type().map_err(err)?.is_file()
            || !item
                .file_name()
                .to_str()
                .is_some_and(|name| expected.remove(name))
        {
            return Err("市场 Worker 包含未声明文件、目录或链接".into());
        }
    }
    if !expected.is_empty() {
        return Err("市场 Worker 缺少声明文件".into());
    }

    // Match worker::Files::digest byte for byte, including raw manifest bytes.
    let mut sha = Sha256::new();
    let mut total = 0;
    for name in files {
        let path = dir.join(name);
        let meta = path.symlink_metadata().map_err(err)?;
        let size = meta.len();
        let limit = if name == manifest::FILE {
            256 * 1024
        } else {
            peregrine_plugin_api::MAX_FRAME
        };
        if !meta.is_file() || size > limit as u64 || total + size > 32 * 1024 * 1024 {
            return Err("Worker 包不是普通文件或超过大小限制".into());
        }
        total += size;
        sha.update((name.len() as u64).to_le_bytes());
        sha.update(name.as_bytes());
        sha.update(size.to_le_bytes());
        let mut file = fs::File::open(path).map_err(err)?.take(size + 1);
        if io::copy(&mut file, &mut sha).map_err(err)? != size {
            return Err("Worker 文件在校验时发生变化".into());
        }
    }
    if worker::fingerprint(dir)? != review.digest {
        return Err("Worker 目录在校验时发生变化".into());
    }
    Ok((review, format!("{:x}", sha.finalize())))
}

#[cfg(test)]
#[path = "market_signature/tests.rs"]
pub(crate) mod tests;
