//! Native extensions for a particular shared desktop runtime. Unlike Worker
//! capabilities this is full in-process trust. Only the publisher embedded at
//! build time can authorize code. No plugin code runs during package review.
use crate::extensions::{self, Library, Plugin, Result, err};
use dolina_gpui::{desktop::Exports, task};
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, OnceLock, RwLock},
};

pub(super) const MODULE: &str = "native/desktop.dylib";
pub(super) const PROOF: &str = "native/desktop.json";
const LIMIT: u64 = 100 * 1024 * 1024;
const DOMAIN: &[u8] = b"dolina.desktop.v1\0";
const INCOMPATIBLE: &str = "此原生插件与当前客户端的桌面运行库不匹配";
const INVALID: &str = "原生插件签名或文件校验失败，请重新获取安装包";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    sdk: String,
    signature: String,
}

struct Checked {
    digest: String,
    id: String,
    version: String,
    module: Vec<u8>,
    manifest: Vec<u8>,
}

fn decode<const N: usize>(s: &str) -> Result<[u8; N]> {
    if s.len() != N * 2 || !s.is_ascii() {
        return Err(INVALID.into());
    }
    let mut bytes = [0; N];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| INVALID)?;
    }
    Ok(bytes)
}

fn enumerate(root: &Path, at: &Path, paths: &mut BTreeSet<String>, depth: u8) -> Result<()> {
    if depth > 16 || !fs::symlink_metadata(at).map_err(err)?.is_dir() {
        return Err(INVALID.into());
    }
    for entry in fs::read_dir(at).map_err(err)? {
        let entry = entry.map_err(err)?;
        let path = entry.path();
        let ty = entry.file_type().map_err(err)?;
        if ty.is_dir() {
            enumerate(root, &path, paths, depth + 1)?;
        } else {
            let name = path
                .strip_prefix(root)
                .map_err(err)?
                .to_str()
                .ok_or(INVALID)?;
            // The signed archive always uses forward slashes, including on Windows.
            #[cfg(windows)]
            let name = name.replace('\\', "/");
            if !ty.is_file() || paths.len() >= 127 || !paths.insert(name.to_owned()) {
                return Err(INVALID.into());
            }
        }
    }
    Ok(())
}

fn read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags((OFlags::NONBLOCK | OFlags::NOFOLLOW).bits() as i32);
    }
    let f = options.open(path).map_err(err)?;
    let meta = f.metadata().map_err(err)?;
    if !meta.is_file() || meta.len() > limit {
        return Err(INVALID.into());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    f.take(limit + 1).read_to_end(&mut bytes).map_err(err)?;
    if bytes.len() as u64 != meta.len() {
        return Err(INVALID.into());
    }
    Ok(bytes)
}

// Sign all shipped bytes, not just the library. In particular a signed task
// adapter cannot be grafted onto a different Worker with the same plugin id.
fn check(root: &Path, required_sdk: Option<&str>, publisher: &str) -> Result<Checked> {
    let mut files = BTreeSet::new();
    enumerate(root, root, &mut files, 0)?;
    if !files.remove(PROOF) || !files.contains(MODULE) || !files.contains(super::manifest::FILE) {
        return Err(INVALID.into());
    }
    let proof: Proof =
        serde_json::from_slice(&read(&root.join(PROOF), 4096)?).map_err(|_| INVALID)?;
    if required_sdk.is_some_and(|sdk| sdk != proof.sdk) {
        return Err(INCOMPATIBLE.into());
    }
    let mut digest = Sha256::new();
    digest.update(DOMAIN);
    digest.update(decode::<32>(&proof.sdk)?);
    let mut remaining = LIMIT;
    let mut module = Vec::new();
    let mut manifest = Vec::new();
    for name in &files {
        let data = read(&root.join(name), remaining)?;
        remaining -= data.len() as u64;
        digest.update((name.len() as u64).to_le_bytes());
        digest.update(name.as_bytes());
        digest.update((data.len() as u64).to_le_bytes());
        digest.update(&data);
        match name.as_str() {
            MODULE => module = data,
            super::manifest::FILE => manifest = data,
            _ => {}
        }
    }
    let hash = digest.finalize();
    UnparsedPublicKey::new(&ED25519, decode::<32>(publisher)?)
        .verify(&hash, &decode::<64>(&proof.signature)?)
        .map_err(|_| INVALID)?;
    let doc: serde_json::Value = serde_json::from_slice(&manifest).map_err(err)?;
    let mut expected = BTreeSet::from([super::manifest::FILE.to_owned()]);
    for path in doc["files"].as_array().ok_or(INVALID)? {
        if !expected.insert(path.as_str().ok_or(INVALID)?.to_owned()) {
            return Err(INVALID.into());
        }
    }
    if doc["execution"] == "worker" {
        expected.insert(doc["main"].as_str().ok_or(INVALID)?.to_owned());
    }
    if !expected.remove(PROOF) || files != expected || module.is_empty() {
        return Err(INVALID.into());
    }
    Ok(Checked {
        digest: format!("{hash:x}"),
        id: doc["id"].as_str().ok_or(INVALID)?.to_owned(),
        version: doc["version"].as_str().ok_or(INVALID)?.to_owned(),
        module,
        manifest,
    })
}

#[cfg(not(test))]
fn publisher() -> Result<String> {
    Ok(option_env!("DOLINA_DESKTOP_PUBLISHER")
        .ok_or("此客户端未配置原生扩展签名公钥")?
        .into())
}

fn trusted(root: &Path) -> Result<Checked> {
    #[cfg(not(test))]
    let abi = option_env!("DOLINA_DESKTOP_ABI").ok_or(INCOMPATIBLE)?;
    #[cfg(test)]
    let abi = &"12".repeat(32);
    check(root, Some(abi), &publisher()?)
}

// A client update can make the old SDK obsolete. Verify only ownership of
// the installed data here. Never return a loadable image on this path.
pub(crate) fn verify_predecessor(plugin: &Plugin) -> Result<()> {
    let checked = check(&plugin.dir, None, &publisher()?)?;
    if plugin.desktop.as_ref() != Some(&checked.digest)
        || checked.id != plugin.id
        || checked.version != plugin.version
    {
        return Err(INVALID.into());
    }
    Ok(())
}

pub(crate) fn verify(root: &Path) -> Result<Option<String>> {
    if !root.join(MODULE).try_exists().map_err(err)?
        && !root.join(PROOF).try_exists().map_err(err)?
    {
        return Ok(None);
    }
    trusted(root).map(|p| Some(p.digest))
}

struct Loaded {
    id: String,
    version: String,
    snapshot_digest: Option<String>,
    exports: &'static Exports,
}

fn validate(plugin: &Plugin, exports: &Exports) -> Result<()> {
    let mut servers = BTreeSet::new();
    let mut pages = BTreeSet::new();
    if exports.surfaces.is_empty() && exports.tasks.is_empty() {
        return Err("原生插件没有提供任何扩展入口".into());
    }
    for s in exports.surfaces {
        if s.plugin != plugin.id
            || s.title.trim().is_empty()
            || !extensions::valid_id(s.page)
            || !servers.insert(s.server)
            || !pages.insert(s.page)
            || extensions::validate_server_name(s.server).is_err()
            || s.user_actions.iter().any(|id| !extensions::valid_id(id))
            || s.progress.is_some_and(|(a, b)| {
                a == b || !extensions::valid_id(a) || !extensions::valid_id(b)
            })
            || !crate::workspace::plugin_surface::accepts_surface(plugin, s)
        {
            return Err("原生页面与已审核的插件服务不符".into());
        }
    }
    if let Some(native) = &plugin.native_tasks {
        let declared = native
            .manifest
            .contributes
            .views
            .iter()
            .filter(|v| v.surface == dolina_plugin_api::ui::Surface::TaskSource)
            .count();
        if declared == 0 || declared != exports.tasks.len() || !exports.surfaces.is_empty() {
            return Err(INVALID.into());
        }
    }
    for t in exports.tasks {
        let a = &t.adapter;
        let review = plugin.review().ok_or(INVALID)?;
        if a.plugin != plugin.id
            || !extensions::valid_id(a.revision)
            || !pages.insert(a.source)
            || !review.manifest.contributes.views.iter().any(|v| {
                v.id == a.source && v.surface == dolina_plugin_api::ui::Surface::TaskSource
            })
        {
            return Err("原生任务适配器与已审核的任务来源不符".into());
        }
    }
    Ok(())
}

// Module vtables can outlive a page (GPUI events, asynchronous jobs and
// snapshots). Keep each distinct image resident until process exit, even
// when disabled. The dispatch map below only contains live installations.
static IMAGES: Mutex<BTreeMap<String, Loaded>> = Mutex::new(BTreeMap::new());

fn checked_snapshot(plugin: &Plugin, receipt: &str) -> Result<Checked> {
    let checked = trusted(&plugin.dir)?;
    if checked.digest != receipt || checked.id != plugin.id || checked.version != plugin.version {
        return Err(INVALID.into());
    }
    if let Some(native) = &plugin.native_tasks {
        let manifest = super::review::native_manifest(&checked.manifest, true)?;
        if plugin.worker.is_some()
            || native.market.is_some()
            || native.observe
            || serde_json::to_value(&manifest).map_err(err)?
                != serde_json::to_value(&native.manifest).map_err(err)?
        {
            return Err(INVALID.into());
        }
    }
    if let Some(review) = plugin.review()
        && super::review::fingerprint(&plugin.dir)? != review.digest
    {
        return Err(INVALID.into());
    }
    Ok(checked)
}

/// Check a background launch without mapping any desktop code.
pub(crate) fn verify_snapshot(plugin: &Plugin) -> Result<()> {
    if let Some(receipt) = &plugin.desktop {
        if quarantined(plugin) {
            return Err(INCOMPATIBLE.into());
        }
        checked_snapshot(plugin, receipt)?;
    }
    Ok(())
}

fn activate(plugin: &Plugin, receipt: &str) -> Result<&'static Exports> {
    let checked = checked_snapshot(plugin, receipt)?;
    let snapshot_digest = plugin.review().map(|w| w.digest.clone());
    let mut images = IMAGES.lock().map_err(err)?;
    if let Some(existing) = images.get(receipt) {
        if existing.id != plugin.id
            || existing.version != plugin.version
            || existing.snapshot_digest != snapshot_digest
        {
            return Err(INVALID.into());
        }
        return Ok(existing.exports);
    }
    // Load precisely the verified bytes. Never reopen an author-controlled
    // path, search the working directory, or reuse an old image's pathname.
    let dir = tempfile::Builder::new()
        .prefix("dolina-desktop-")
        .tempdir()
        .map_err(err)?;
    let path = dir.path().join("desktop.dylib");
    {
        let mut file = fs::File::create_new(&path).map_err(err)?;
        file.write_all(&checked.module).map_err(err)?;
    }
    // SAFETY: the trusted publisher has signed the exact image for this
    // runtime. Every successfully opened image is permanently retained.
    let library = unsafe { open(&path) }.map_err(|e| format!("无法载入原生扩展：{e}"))?;
    let library = Box::leak(Box::new(library));
    let entry = unsafe { library.get::<dolina_gpui::desktop::Entry>(dolina_gpui::desktop::SYMBOL) }
        .map_err(|_| "原生扩展入口缺失")?;
    let raw = unsafe { entry(dolina_gpui::desktop::runtime()).as_ref() }.ok_or(INCOMPATIBLE)?;
    validate(plugin, raw)?;
    // The snapshot fingerprint includes the module itself. Bind it here, after
    // checking the outer signature, instead of embedding a circular digest.
    let exports = if let Some(hash) = &snapshot_digest {
        let hash: &'static str = Box::leak(hash.clone().into_boxed_str());
        let fingerprints: &'static [&'static str] = Box::leak(Box::new([hash]));
        let tasks: Vec<_> = raw
            .tasks
            .iter()
            .map(|item| task::Contribution {
                adapter: dolina_plugin_sdk::tasks::Registration {
                    fingerprints,
                    ..item.adapter
                },
                layout: item.layout,
            })
            .collect();
        Box::leak(Box::new(Exports {
            surfaces: raw.surfaces,
            tasks: tasks.leak(),
        }))
    } else {
        raw
    };
    images.insert(
        receipt.into(),
        Loaded {
            id: plugin.id.clone(),
            version: plugin.version.clone(),
            snapshot_digest,
            exports,
        },
    );
    log::info!(
        "activated native desktop extension {} {} ({receipt})",
        plugin.id,
        plugin.version
    );
    Ok(exports)
}

#[cfg(unix)]
unsafe fn open(path: &Path) -> std::result::Result<libloading::Library, libloading::Error> {
    use libloading::os::unix::{Library, RTLD_LOCAL, RTLD_NOW};
    unsafe { Library::open(Some(path), RTLD_NOW | RTLD_LOCAL).map(Into::into) }
}

#[cfg(not(unix))]
unsafe fn open(path: &Path) -> std::result::Result<libloading::Library, libloading::Error> {
    unsafe { libloading::Library::new(path) }
}

struct Active {
    snapshot: PathBuf,
    receipt: String,
    // A broken or obsolete snapshot is quarantined at startup. An unrelated
    // configuration change must never retry it and block saving the library.
    exports: Option<&'static Exports>,
}
#[derive(Default)]
pub(crate) struct Registry(BTreeMap<String, Active>);
static LIVE: LazyLock<RwLock<Registry>> = LazyLock::new(Default::default);
static ROOT: OnceLock<PathBuf> = OnceLock::new();

pub(crate) fn get(plugin: &str, snapshot: &Path) -> Option<&'static Exports> {
    let live = LIVE.read().ok()?;
    let active = live.0.get(plugin)?;
    active.exports.filter(|_| active.snapshot == snapshot)
}

pub(crate) fn quarantined(plugin: &Plugin) -> bool {
    plugin.desktop.is_some()
        && LIVE.read().is_ok_and(|live| {
            live.0
                .get(&plugin.id)
                .is_some_and(|active| active.snapshot == plugin.dir && active.exports.is_none())
        })
}

/// The agent's MCP helper has no desktop event loop. Authorize and register
/// only the signed adapter selected by this bridge's bound task source.
pub(crate) fn activate_task(plugin: &Plugin) -> Result<()> {
    let Some(receipt) = &plugin.desktop else {
        return Ok(());
    };
    if !plugin.on || plugin.review().is_none() {
        return Err(INVALID.into());
    }
    if get(&plugin.id, &plugin.dir).is_some_and(|e| !e.tasks.is_empty()) {
        return Ok(());
    }
    if ROOT.get().is_some() {
        return Err(INVALID.into());
    }
    let exports = activate(plugin, receipt)?;
    if exports.tasks.is_empty() {
        return Err(INVALID.into());
    }
    let mut live = LIVE.write().map_err(err)?;
    if !live.0.is_empty() {
        return Err(INVALID.into());
    }
    live.0.insert(
        plugin.id.clone(),
        Active {
            snapshot: plugin.dir.clone(),
            receipt: receipt.clone(),
            exports: Some(exports),
        },
    );
    Ok(())
}

pub(crate) fn has_surfaces() -> bool {
    LIVE.read().is_ok_and(|live| {
        live.0
            .values()
            .any(|a| a.exports.is_some_and(|e| !e.surfaces.is_empty()))
    })
}

pub(crate) fn start(root: &Path) {
    if ROOT.set(root.to_owned()).is_err() {
        return;
    }
    match Library::load(root).and_then(|library| prepare(root, &library, true)) {
        Ok(next) => {
            publish(next);
            crate::task_sources::upgrade::restore(root);
        }
        Err(error) => log::error!("cannot load native extensions: {error}"),
    }
}

pub(crate) fn prepare(root: &Path, library: &Library, startup: bool) -> Result<Option<Registry>> {
    if ROOT.get().is_none_or(|r| r != root) {
        return Ok(None);
    }
    let mut next = Registry::default();
    for plugin in library.plugins.iter().filter(|p| p.on) {
        let Some(receipt) = &plugin.desktop else {
            continue;
        };
        let cached = {
            let live = LIVE.read().map_err(err)?;
            live.0
                .get(&plugin.id)
                .filter(|a| a.snapshot == plugin.dir && a.receipt == *receipt)
                .map(|a| a.exports)
        };
        let exports = match cached
            .map(Ok)
            .unwrap_or_else(|| activate(plugin, receipt).map(Some))
        {
            Ok(exports) => exports,
            Err(error) if startup => {
                log::error!("cannot activate {}: {error}", plugin.id);
                None
            }
            Err(error) => return Err(error),
        };
        next.0.insert(
            plugin.id.clone(),
            Active {
                snapshot: plugin.dir.clone(),
                receipt: receipt.clone(),
                exports,
            },
        );
    }
    Ok(Some(next))
}

pub(crate) fn publish(next: Option<Registry>) {
    if let Some(next) = next {
        *LIVE.write().unwrap_or_else(|p| p.into_inner()) = next;
    }
}

#[cfg(test)]
fn fixture_key() -> ring::signature::Ed25519KeyPair {
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    let pk = KEY.get_or_init(|| {
        ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
            .unwrap()
            .as_ref()
            .to_vec()
    });
    ring::signature::Ed25519KeyPair::from_pkcs8(pk).unwrap()
}

#[cfg(test)]
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
fn publisher() -> Result<String> {
    use ring::signature::KeyPair;
    Ok(hex(fixture_key().public_key().as_ref()))
}

#[cfg(test)]
pub(crate) fn sign_fixture(root: &Path) {
    sign_fixture_for(root, 0x12);
}

#[cfg(test)]
pub(crate) fn sign_fixture_for(root: &Path, sdk: u8) -> String {
    use serde_json::{Value, json};
    let path = root.join(super::manifest::FILE);
    let mut doc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    if doc["files"].is_null() {
        doc["files"] = json!([]);
    }
    let paths = doc["files"].as_array_mut().unwrap();
    for file in [MODULE, PROOF] {
        if !paths.contains(&json!(file)) {
            paths.push(json!(file));
        }
    }
    fs::write(path, serde_json::to_vec(&doc).unwrap()).unwrap();
    fs::create_dir_all(root.join("native")).unwrap();
    fs::write(root.join(MODULE), b"non-executable mock image").unwrap();
    let mut files = BTreeSet::new();
    enumerate(root, root, &mut files, 0).unwrap();
    files.remove(PROOF);
    let mut h = Sha256::new();
    h.update(DOMAIN);
    h.update([sdk; 32]);
    for file in files {
        let bytes = fs::read(root.join(&file)).unwrap();
        h.update((file.len() as u64).to_le_bytes());
        h.update(file.as_bytes());
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    }
    let digest = h.finalize();
    let signature = fixture_key().sign(&digest);
    fs::write(
        root.join(PROOF),
        json!({"sdk":hex(&[sdk; 32]),"signature":hex(signature.as_ref())}).to_string(),
    )
    .unwrap();
    hex(&digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signature_covers_code_service_manifest_and_runtime_before_loading() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(
            root.join(super::super::manifest::FILE),
            r#"{"id":"a.tool","version":"1.2.3","files":["service"]}"#,
        )
        .unwrap();
        fs::write(root.join("service"), b"initial").unwrap();
        assert_eq!(verify(root).unwrap(), None);
        sign_fixture(root);
        assert!(verify(root).unwrap().is_some());
        assert!(check(root, Some(&"21".repeat(32)), &"00".repeat(32)).is_err());
        assert!(check(root, Some(&"12".repeat(32)), &"00".repeat(32)).is_err());
        for name in [MODULE, PROOF, "service", super::super::manifest::FILE] {
            let path = root.join(name);
            let initial = fs::read(&path).unwrap();
            fs::write(&path, b"altered").unwrap();
            assert!(verify(root).is_err(), "{name}");
            fs::remove_file(&path).unwrap();
            assert!(verify(root).is_err(), "{name}");
            fs::write(&path, initial).unwrap();
        }
        fs::write(root.join("extra"), "unexpected").unwrap();
        assert!(verify(root).is_err());
        assert!(get("a.tool", root).is_none());
    }
}
