//! Trusted Worker host. Local installs are bound to a reviewed snapshot.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, TryLockError, atomic::{AtomicBool, AtomicUsize, Ordering}, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use agent_core::{Output, Process};
use dolina_plugin_api as api;
use api::{Capability, Hook, RpcError, WorkerManifest};
use serde_json::{Value, json};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::extensions::{self, Result};
use super::node_runtime::{self,Node};

#[path = "worker_watch.rs"]
pub(crate) mod development;
pub(crate) use development::watch;
#[path = "worker_pages.rs"]
pub(crate) mod pages;
#[path = "worker_points.rs"]
pub(crate) mod points;

const STORE_BYTES: usize = 256 * 1024;
const HOST_CALLS: usize = 64;
const COMMAND_LIMIT: Duration = Duration::from_secs(60);
const HOOK_LIMIT: Duration = Duration::from_secs(2);
const VIEW_LIMIT: Duration = Duration::from_secs(3);
const IDLE_LIMIT: Duration = Duration::from_secs(600);
const MIN_NODE: u64 = 20;
static STORAGE_WRITES: Mutex<()> = Mutex::new(());

struct Package {
    manifest: WorkerManifest,
    manifest_bytes: Vec<u8>,
    directory: PathBuf,
    entry: PathBuf,
}

fn read_file(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let metadata = std::fs::symlink_metadata(path).map_err(extensions::err)?;
    if !metadata.is_file() || metadata.len() > limit as u64 {
        return Err("必须使用大小受限的普通文件".into());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path).map_err(extensions::err)?.take(limit as u64 + 1)
        .read_to_end(&mut bytes).map_err(extensions::err)?;
    if bytes.len() > limit { return Err("文件超出大小限制".into()); }
    Ok(bytes)
}

impl Package {
    fn load(path: &Path) -> Result<Self> {
        let directory = path.canonicalize().map_err(extensions::err)?;
        let manifest_bytes = read_file(&directory.join(super::manifest::FILE), 256 * 1024)?;
        let manifest: WorkerManifest = serde_json::from_slice(&manifest_bytes)
            .map_err(|error| format!("Worker 清单无效：{error}"))?;
        let ui_preview = matches!(manifest.api.strip_prefix('^'), Some(api::ui::API | api::tasks::API | api::composer::API | api::points::API | api::task_spec::API | api::task_spec::EXTENDED_API));
        let extended = manifest.api.strip_prefix('^') == Some(api::task_spec::EXTENDED_API);
        if !extended && !manifest.contributes.jobs.is_empty() { return Err("插件任务需要 Worker API ^1.9".into()); }
        api::jobs::validate(&manifest.contributes.jobs, true)?;
        let task_api = extended || manifest.api.strip_prefix('^') == Some(api::task_spec::API);
        if !extended && manifest.contributes.views.iter().any(|v| v.task.as_ref().is_some_and(|task| task.extended())) {
            return Err("自定义事项或连接会话要求 ^1.9".into());
        }
        if manifest.contributes.views.iter().any(|v| v.task.is_some() != (task_api && v.surface == api::ui::Surface::TaskSource)) {
            return Err("task 声明只能用于 ^1.8 或 ^1.9 的任务来源且不能为空".into());
        }
        if manifest.manifest_version != 1 || (!ui_preview && manifest.api != format!("^{}", api::API)) || manifest.execution != "worker" {
            return Err(format!("开发 Worker 需要 manifestVersion: 1、api: ^{} 或 ^{}、execution: worker", api::API, api::ui::API));
        }
        if !ui_preview && !manifest.contributes.views.is_empty() { return Err("插件页面要求使用 ^1.4 开发预览".into()); }
        api::ui::validate_views(&manifest.contributes.views)?;
        api::composer::validate(&manifest.contributes.views)?;
        if manifest.contributes.views.iter().any(|view| view.surface.composer())
            && !matches!(manifest.api.strip_prefix('^'), Some(api::composer::API | api::points::API | api::task_spec::API | api::task_spec::EXTENDED_API)) {
            return Err("输入框入口要求 Worker API ^1.6".into());
        }
        if manifest.contributes.views.iter().any(|view| view.surface == api::ui::Surface::TaskSource)
            && !matches!(manifest.api.strip_prefix('^'), Some(api::tasks::API | api::composer::API | api::points::API | api::task_spec::API | api::task_spec::EXTENDED_API)) {
            return Err("任务来源要求 Worker API ^1.5".into());
        }
        if manifest.capabilities.iter().any(|cap| cap.since_points()) && !strict_api(&manifest.api) {
            return Err("network、process、changes:read、automation:read 权限要求 Worker API ^1.7".into());
        }
        if api::points::used(&manifest.contributes) && !strict_api(&manifest.api) {
            return Err("提交说明、审查、交接和自动化扩展点要求 Worker API ^1.7".into());
        }
        api::points::validate(&manifest.contributes, &manifest.capabilities)?;
        api::ui::validate_status_items(&manifest.contributes.status_bar_items, &manifest.contributes.views)?;
        api::blocks::validate(&manifest.contributes.message_blocks, &manifest.contributes.views)?;
        if !manifest.contributes.message_blocks.is_empty() && !matches!(manifest.api.strip_prefix('^'), Some(api::tasks::API | api::composer::API | api::points::API | api::task_spec::API | api::task_spec::EXTENDED_API)) {
            return Err("消息卡片要求 Worker API ^1.5".into());
        }
        if !super::manifest::namespace_id(&manifest.id) || !label(&manifest.name, 96)
            || !manifest.description.is_empty() && !label(&manifest.description, 300) {
            return Err("插件 ID 或名称无效".into());
        }
        semver::Version::parse(&manifest.version).map_err(extensions::err)?;
        let relative = Path::new(&manifest.main);
        if relative.extension().and_then(|value| value.to_str()) != Some("mjs")
            || !portable_file(&manifest.main) {
            return Err("Worker 入口必须是包内相对 .mjs 路径".into());
        }
        let entry = directory.join(relative);
        if entry.canonicalize().ok().as_ref() != Some(&entry) || !entry.is_file() {
            return Err("Worker 入口不存在、是符号链接或不在包内".into());
        }
        let mut command_ids = BTreeSet::new();
        if manifest.contributes.commands.len() > 32 || manifest.contributes.commands.iter().any(|command| {
            !extensions::valid_id(&command.id) || !label(&command.title, 128) || !command_ids.insert(&command.id)
        }) {
            return Err("Worker 命令无效、重复或超过 32 项".into());
        }
        if manifest.contributes.hooks.len() > 1 { return Err("Worker 钩子重复".into()); }
        let mut files = BTreeSet::new();
        if manifest.files.len() > 125 || manifest.files.iter().any(|file| !portable_file(file) || !files.insert(file)) {
            return Err("Worker 的 files 必须是包内普通相对路径，不能重复或超过 125 项".into());
        }
        let package = Self { manifest, manifest_bytes, directory, entry };
        for file in &package.manifest.files { package.file(file)?; }
        Ok(package)
    }

    fn file(&self, relative: &str) -> Result<PathBuf> {
        package_file(&self.directory, relative)
    }
}

pub(super) fn package_file(directory: &Path, relative: &str) -> Result<PathBuf> {
        if !portable_file(relative) { return Err("只能使用明确指定的包内普通文件（不含隐藏文件）".into()); }
        let path = directory.join(relative);
        if path.canonicalize().ok().as_ref() != Some(&path) || !path.is_file() {
            return Err(format!("文件不存在、使用了符号链接或不在包内：{relative}"));
        }
        Ok(path)
}

fn portable_file(value: &str) -> bool {
    !value.contains(['\\', ':']) && !value.chars().any(char::is_control)
        && value.split('/').all(|part| !part.is_empty() && !part.starts_with('.'))
        && Path::new(value).components().all(|part| matches!(part, Component::Normal(_)))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Review {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market: Option<extensions::catalog::market_worker::Receipt>,
    pub manifest: WorkerManifest,
    pub digest: String,
    pub observe: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub approved_views: BTreeMap<String, api::ui::View>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub view_epochs: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<String>,
}

pub(crate) fn inspect(dir: &Path) -> Result<Option<Review>> {
    let path = dir.join(super::manifest::FILE);
    if !path.exists() { return Ok(None); }
    let raw: Value = serde_json::from_slice(&read_file(&path, 256 * 1024)?).map_err(extensions::err)?;
    if raw["execution"] != "worker" { return Ok(None); }
    let package = Package::load(dir)?;
    Ok(Some(Review { market: None, manifest: package.manifest, digest: fingerprint(dir)?, observe: false,
        approved_views: BTreeMap::new(), view_epochs: BTreeMap::new(), storage: None }))
}

pub(crate) fn local_update_version(plugin: &extensions::Plugin) -> Option<String> {
    let extensions::PluginSource::Direct { location } = plugin.source.as_ref()? else { return None; };
    let path = Path::new(location);
    if !path.is_absolute() { return None; }
    let manifest: WorkerManifest = serde_json::from_slice(&read_file(&path.join(super::manifest::FILE), 256 * 1024).ok()?).ok()?;
    (manifest.id == plugin.id && manifest.execution == "worker" && manifest.version != plugin.version
        && matches!(manifest.api.strip_prefix('^'), Some(api::API | api::ui::API | api::tasks::API | api::composer::API | api::points::API | api::task_spec::API | api::task_spec::EXTENDED_API))
        && semver::Version::parse(&manifest.version).is_ok()).then_some(manifest.version)
}

pub(crate) fn fingerprint(dir: &Path) -> Result<String> {
    fn visit(root: &Path, dir: &Path, depth: usize, hash: &mut Sha256, count: &mut usize, size: &mut usize) -> Result<()> {
        if depth > 16 { return Err("Worker 目录层级超过限制".into()); }
        let mut files = std::fs::read_dir(dir).map_err(extensions::err)?.collect::<std::io::Result<Vec<_>>>().map_err(extensions::err)?;
        files.sort_by_key(|entry| entry.file_name());
        for entry in files {
            *count += 1;
            if *count > 5000 { return Err("Worker 文件数量超过限制".into()); }
            let path = entry.path();
            let relative = path.strip_prefix(root).map_err(extensions::err)?.to_str().ok_or("Worker 文件名必须为 UTF-8")?;
            // The signed archive always uses forward slashes, including on Windows.
            #[cfg(windows)]
            let relative = relative.replace('\\', "/");
            let kind = entry.file_type().map_err(extensions::err)?;
            hash.update((relative.len() as u64).to_le_bytes()); hash.update(relative.as_bytes());
            if kind.is_dir() {
                hash.update([0]);
                visit(root, &path, depth + 1, hash, count, size)?;
            } else if kind.is_file() {
                hash.update([1]);
                let module = relative == super::desktop::MODULE;
                let bytes = read_file(&path, if module { 64 * 1024 * 1024 } else { api::MAX_FRAME })?;
                if !module { *size += bytes.len(); }
                if *size > 32 * 1024 * 1024 { return Err("Worker 快照超过 32 MiB".into()); }
                hash.update((bytes.len() as u64).to_le_bytes()); hash.update(&bytes);
            } else { return Err("Worker 快照含符号链接或特殊文件".into()); }
        }
        Ok(())
    }
    let mut hash = Sha256::new();
    if !std::fs::symlink_metadata(dir).map_err(extensions::err)?.is_dir() { return Err("Worker 快照不是普通目录".into()); }
    visit(dir, dir, 0, &mut hash, &mut 0, &mut 0)?;
    Ok(format!("{:x}", hash.finalize()))
}

fn label(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.chars().count() <= max && !value.chars().any(char::is_control)
}

struct Files(BTreeMap<String, Vec<u8>>);

impl Files {
    fn collect(package: &Package, additional: &[String]) -> Result<Self> {
        if additional.len() > 125 { return Err("开发包最多包含 127 个文件".into()); }
        let names: BTreeSet<_> = [super::manifest::FILE, package.manifest.main.as_str()].into_iter()
            .chain(package.manifest.files.iter().chain(additional).map(String::as_str)).collect();
        Self::from_names(&package.directory, &package.manifest_bytes, names)
    }

    fn from_names(directory: &Path, manifest: &[u8], names: BTreeSet<&str>) -> Result<Self> {
        if names.len() > 127 { return Err("开发包最多包含 127 个文件".into()); }
        let mut size = 0;
        let mut files = BTreeMap::new();
        let mut written_paths = BTreeMap::new();
        for relative in names {
            for path in Path::new(relative).ancestors().take_while(|path| !path.as_os_str().is_empty()) {
                let written = path.to_str().ok_or("文件名必须为 UTF-8")?;
                if written_paths.insert(written.to_lowercase(), written).is_some_and(|previous| previous != written) {
                    return Err("文件或目录不能仅用大小写区分".into());
                }
            }
            let bytes = if relative == super::manifest::FILE { manifest.to_vec() }
                else { read_file(&package_file(directory, relative)?, if relative == super::desktop::MODULE { 64 * 1024 * 1024 } else { api::MAX_FRAME })? };
            if relative != super::desktop::MODULE { size += bytes.len(); }
            if size > 32 * 1024 * 1024 { return Err("开发包最多 32 MiB".into()); }
            files.insert(relative.to_owned(), bytes);
        }
        Ok(Self(files))
    }

    fn digest(&self) -> String {
        let mut hash = Sha256::new();
        for (name, bytes) in &self.0 {
            hash.update((name.len() as u64).to_le_bytes()); hash.update(name.as_bytes());
            hash.update((bytes.len() as u64).to_le_bytes()); hash.update(bytes);
        }
        format!("{:x}", hash.finalize())
    }

    fn write_to(&self, directory: &Path) -> Result<()> {
        for (name, bytes) in &self.0 {
            let path = directory.join(name);
            std::fs::create_dir_all(path.parent().ok_or("文件没有父目录")?).map_err(extensions::err)?;
            std::fs::write(path, bytes).map_err(extensions::err)?;
        }
        Ok(())
    }
}

fn distribution(path: &Path, additional: &[String]) -> Result<(Value, Files)> {
    let directory = path.canonicalize().map_err(extensions::err)?;
    let bytes = read_file(&package_file(&directory, super::manifest::FILE)?, 256 * 1024)?;
    let manifest: Value = serde_json::from_slice(&bytes).map_err(extensions::err)?;
    if manifest["execution"] == "worker" {
        let package = Package::load(path)?;
        let files = Files::collect(&package, additional)?;
        if files.0.contains_key(super::desktop::MODULE) || files.0.contains_key("native/desktop.json") {
            let staged = tempfile::tempdir().map_err(extensions::err)?;
            files.write_to(staged.path())?;
            super::desktop::verify(staged.path())?;
        }
        return Ok((json!(package.manifest), files));
    }
    let listed: Vec<String> = manifest.get("files").cloned().map(serde_json::from_value)
        .transpose().map_err(extensions::err)?.unwrap_or_default();
    let names = std::iter::once(super::manifest::FILE)
        .chain(listed.iter().chain(additional).map(String::as_str)).collect();
    let files = Files::from_names(&directory, &bytes, names)?;
    let staged = tempfile::tempdir().map_err(extensions::err)?;
    files.write_to(staged.path())?;
    extensions::catalog::read_plugin(staged.path())?;
    Ok((manifest, files))
}

#[cfg(test)]
fn pack(package: &Package, output: &Path, additional: &[String]) -> Result<Value> {
    archive_files(Files::collect(package, additional)?, output)
}

fn archive_files(files: Files, output: &Path) -> Result<Value> {
    let parent = output.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut archive = tempfile::NamedTempFile::new_in(parent).map_err(extensions::err)?;
    {
        let manifest: Value = serde_json::from_slice(&files.0[super::manifest::FILE]).map_err(extensions::err)?;
        // Only package-local service commands and validated helper declarations
        // get execute bits, independent of the working tree's permissions.
        let commands = manifest["contributes"]["mcpServers"].as_object().into_iter()
            .flat_map(|map| map.values())
            .filter_map(|entry| entry["command"].as_str()?.strip_prefix("${PLUGIN_ROOT}/"));
        let helpers = manifest["executables"].as_array().into_iter().flatten().filter_map(Value::as_str);
        let binaries: BTreeSet<_> = commands.chain(helpers).collect();
        let mut tar = tar::Builder::new(archive.as_file_mut());
        for (relative, bytes) in &files.0 {
            let mut header = tar::Header::new_gnu();
            header.set_mode(if binaries.contains(relative.as_str()){0o755}else{0o644});
            header.set_size(bytes.len() as u64);
            header.set_cksum();
            tar.append_data(&mut header, relative, bytes.as_slice()).map_err(extensions::err)?;
        }
        tar.finish().map_err(extensions::err)?;
    }
    archive.persist_noclobber(output).map_err(extensions::err)?;
    Ok(json!({"archive":output,"files":files.0.keys().collect::<Vec<_>>(),"digest":files.digest()}))
}

/// Worker API ^1.7 is held to the sandbox permissions it declares.
pub(crate) fn strict_api(api: &str) -> bool {
    matches!(api.strip_prefix('^'), Some(api::points::API | api::task_spec::API | api::task_spec::EXTENDED_API))
}

fn safe_env() -> Vec<(String, String)> {
    // Windows needs this to find OS libraries; no PATH, HOME or provider keys.
    if cfg!(windows) {
        std::env::var("SystemRoot").ok().map(|root| vec![("SystemRoot".into(), root)]).unwrap_or_default()
    } else {
        vec![]
    }
}

// Only the running app supplies a runtime. Never search relative to the plugin
// or project, and reject links in the runtime path, including its parents.
fn bundled_node_for(executable: &Path) -> Option<PathBuf> {
    let executable = executable.canonicalize().ok()?;
    let macos = executable.parent()?;
    let contents = macos.parent()?;
    if !macos.ends_with("Contents/MacOS") || contents.parent()?.extension()? != "app" {
        return None;
    }
    let node = contents.join("Resources/runtime/bin/node");
    (node.canonicalize().ok()? == node && agent_core::executable(&node)).then_some(node)
}

pub(crate) fn bundled_node() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") { return None; }
    bundled_node_for(&std::env::current_exe().ok()?)
}

fn worker_node(path: PathBuf) -> Option<PathBuf> {
    if !path.is_absolute() { return None; }
    let path = path.canonicalize().ok()?;
    if !agent_core::executable(&path) { return None; }
    let result = std::process::Command::new(&path).arg("--version").env_clear().envs(safe_env()).output().ok()?;
    let version = std::str::from_utf8(&result.stdout).ok()?.trim().strip_prefix('v')?;
    (result.status.success() && semver::Version::parse(version).ok()?.major >= MIN_NODE).then_some(path)
}

pub(crate) fn node() -> Result<PathBuf> {
    let found = match std::env::var_os("DOLINA_PLUGIN_NODE") {
        Some(exact) => worker_node(exact.into()),
        None => bundled_node().and_then(worker_node).or_else(|| {
            let command = if cfg!(windows) { "node.exe" } else { "node" };
            std::env::split_paths(agent_core::agent_path()).find_map(|dir| worker_node(dir.join(command)))
        }),
    };
    found.ok_or_else(|| format!("找不到 Node.js {MIN_NODE}+。可用 DOLINA_PLUGIN_NODE 指定本机 Node 的绝对路径。"))
}

#[cfg(all(test, unix))]
#[test]
fn bundled_node_requires_a_regular_executable_inside_the_running_app() {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let contents = root.join("Demo.app/Contents");
    let executable = contents.join("MacOS/Demo");
    let bin = contents.join("Resources/runtime/bin");
    let node = bin.join("node");
    fs::create_dir_all(executable.parent().unwrap()).unwrap();
    fs::write(&executable, "").unwrap();
    fs::create_dir_all(&bin).unwrap();
    fs::write(&node, "#!/bin/sh\necho v20.0.0\n").unwrap();
    assert!(bundled_node_for(&executable).is_none());
    fs::set_permissions(&node, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(bundled_node_for(&executable).as_ref(), Some(&node));
    assert_eq!(worker_node(node.clone()).as_ref(), Some(&node));
    assert!(worker_node("node".into()).is_none());
    let outside = root.join("tools");
    fs::rename(&bin, &outside).unwrap();
    symlink(&outside, &bin).unwrap();
    assert!(bundled_node_for(&executable).is_none());
    fs::remove_file(&bin).unwrap();
    fs::create_dir(&bin).unwrap();
    symlink(outside.join("node"), &node).unwrap();
    assert!(bundled_node_for(&executable).is_none());
}

struct Child {
    process: Process,
    tx: mpsc::SyncSender<Value>,
    rx: async_channel::Receiver<Output>,
    _jail: super::sandbox::Jail,
}

impl Child {
    fn start(node: &Path, package: &Package, data: &Path, grants: &BTreeSet<Capability>) -> Result<Self> {
        let policy = super::sandbox::policy(&package.manifest.api, grants.contains(&Capability::Network), grants.contains(&Capability::Process));
        let jail = super::sandbox::wrap(node, &package.entry, &package.directory, data, policy, safe_env())?;
        let (process, rx) = Process::spawn_clean_protocol(&jail.spawn, api::MAX_FRAME).map_err(super::sandbox::err)?;
        let (tx, outgoing) = mpsc::sync_channel(1);
        let writer = process.clone();
        let started = thread::Builder::new().name("plugin worker stdin".into()).spawn(move || {
            while let Ok(frame) = outgoing.recv() {
                if writer.write(&frame).is_err() { writer.kill(); break; }
            }
        });
        if let Err(error) = started {
            process.kill();
            return Err(extensions::err(error));
        }
        Ok(Self { process, tx, rx, _jail: jail })
    }

    fn send(&self, frame: Value, deadline: Instant) -> Result<()> {
        if serde_json::to_vec(&frame).map_err(extensions::err)?.len() > api::MAX_FRAME {
            return Err("Worker 请求超过 8 MiB".into());
        }
        let mut unsent = frame;
        loop {
            if Instant::now() >= deadline { return Err("Worker 写入超时".into()); }
            match self.tx.try_send(unsent) {
                Ok(()) => return Ok(()),
                Err(mpsc::TrySendError::Full(value)) => { unsent = value; thread::sleep(Duration::from_millis(3)); }
                Err(mpsc::TrySendError::Disconnected(_)) => return Err("Worker 已结束".into()),
            }
        }
    }

    fn exchange(&self, id: u64, method: &str, params: Value, deadline: Instant, host: Option<&Host>, revoked: &AtomicBool) -> std::result::Result<Value, Failure> {
        self.send(api::request(id, method, params), deadline).map_err(Failure::Runtime)?;
        let mut callbacks = 0;
        loop {
            if revoked.load(Ordering::Acquire) { return Err(Failure::Runtime("Worker 已停用".into())); }
            if Instant::now() >= deadline { return Err(Failure::Runtime("Worker 调用超时".into())); }
            let frame = match self.rx.try_recv() {
                Ok(Output::Frame { frame, .. }) => frame,
                Ok(Output::Stderr(_)) => continue,
                Ok(Output::Exit(_)) | Err(async_channel::TryRecvError::Closed) => return Err(Failure::Runtime("Worker 进程已退出或协议格式无效".into())),
                Err(async_channel::TryRecvError::Empty) => { thread::sleep(Duration::from_millis(3)); continue; }
            };
            if frame["jsonrpc"] != "2.0" { return Err(Failure::protocol()); }
            if let Some(method) = frame["method"].as_str() {
                callbacks += 1;
                let seq = frame["id"].as_str().and_then(|id| id.strip_prefix("w:")).and_then(|seq| seq.parse::<u64>().ok());
                if callbacks > HOST_CALLS || seq.is_none() { return Err(Failure::protocol()); }
                let Some(host) = host else { return Err(Failure::protocol()); };
                let response = match host.call(method, &frame["params"]) {
                    Ok(result) => api::success(&frame["id"], result),
                    Err(error) => api::error(&frame["id"], error.code, &error.message),
                };
                self.send(response, deadline).map_err(Failure::Runtime)?;
            } else {
                if frame["id"].as_u64() != Some(id) { return Err(Failure::protocol()); }
                return match (frame.get("result"), frame.get("error")) {
                    (Some(value), None) => Ok(value.clone()),
                    (None, Some(error)) => Err(Failure::Remote(serde_json::from_value(error.clone()).map_err(|_| Failure::protocol())?)),
                    _ => Err(Failure::protocol()),
                };
            }
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        // Kill first: a Worker that stopped reading could hold the stdin lock.
        self.process.kill();
        self.rx.close();
    }
}

#[derive(Debug)]
enum Failure {
    Runtime(String),
    Remote(RpcError),
}

impl Failure {
    fn protocol() -> Self { Self::Runtime("Worker 返回无效的 JSON-RPC 消息".into()) }
    fn text(self) -> String {
        match self {
            Self::Runtime(message) => message,
            Self::Remote(RpcError { code: -32061, .. }) => "此操作不支持当前平台".into(),
            Self::Remote(RpcError { code: -32062, .. }) => "找不到可截图的 Dolina 窗口".into(),
            Self::Remote(RpcError { code: -32063, .. }) => "截图失败，请检查系统的屏幕录制权限".into(),
            Self::Remote(RpcError { code: -32064, .. }) => "插件附件超出大小限制".into(),
            Self::Remote(error) => format!("Worker 方法失败（{}）", error.code),
        }
    }
}

struct Host {
    directory: PathBuf,
    grants: BTreeSet<Capability>,
    notices: Mutex<Vec<String>>,
    observe: bool,
}

const METHODS: &[(&str, Capability)] = &[
    ("storage.get", Capability::Storage), ("storage.set", Capability::Storage),
    ("settings.get", Capability::Settings), ("notifications.show", Capability::Notifications),
];

fn rpc(code: i32, message: &str) -> RpcError { RpcError { code, message: message.into() } }

impl Host {
    fn has(&self, name: &str) -> bool {
        matches!(name, "host.has" | "commands" | "hooks") || name == "prompt.before" && self.observe
            || METHODS.iter().any(|(method, cap)| *method == name && self.grants.contains(cap))
            || Capability::ALL.into_iter().any(|cap| cap.name() == name && self.grants.contains(&cap))
    }

    fn read_map(&self, file: &str) -> std::result::Result<BTreeMap<String, Value>, RpcError> {
        let path = self.directory.join(file);
        if matches!(std::fs::symlink_metadata(&path), Err(error) if error.kind() == std::io::ErrorKind::NotFound) {
            return Ok(BTreeMap::new());
        }
        let read_error = || rpc(-32002, "plugin_data_unavailable");
        let bytes = read_file(&path, STORE_BYTES).map_err(|_| read_error())?;
        serde_json::from_slice(&bytes).map_err(|_| read_error())
    }

    fn call(&self, method: &str, params: &Value) -> std::result::Result<Value, RpcError> {
        let invalid = || rpc(api::INVALID_PARAMS, "invalid_params");
        if method == "host.has" {
            return params["name"].as_str().filter(|name| name.len() <= 128)
                .map(|name| json!(self.has(name))).ok_or_else(invalid);
        }
        let cap = METHODS.iter().find(|(name, _)| *name == method).map(|(_, cap)| *cap)
            .ok_or_else(|| rpc(api::METHOD_NOT_FOUND, "method_not_found"))?;
        if !self.grants.contains(&cap) {
            return Err(rpc(api::CAPABILITY_DENIED, "capability_denied"));
        }
        if method == "notifications.show" {
            let text = params["text"].as_str().filter(|text| label(text, 300)).ok_or_else(invalid)?;
            let mut notices = self.notices.lock().map_err(|_| rpc(-32002, "notification_unavailable"))?;
            if notices.len() >= 32 { return Err(rpc(-32003, "quota_exceeded")); }
            notices.push(text.to_owned());
            return Ok(Value::Null);
        }
        let key = params["key"].as_str().filter(|key| extensions::valid_id(key)).ok_or_else(invalid)?;
        let _write = if method == "storage.set" {
            Some(STORAGE_WRITES.lock().map_err(|_| rpc(-32002, "plugin_data_unavailable"))?)
        } else { None };
        let file = if method == "settings.get" { "settings.json" } else { "storage.json" };
        let mut current = self.read_map(file)?;
        if method != "storage.set" { return Ok(current.remove(key).unwrap_or_default()); }
        let value = params.get("value").ok_or_else(invalid)?;
        current.insert(key.to_owned(), value.clone());
        let bytes = serde_json::to_vec(&current).map_err(|_| invalid())?;
        if bytes.len() > STORE_BYTES || current.len() > 128 { return Err(rpc(-32003, "quota_exceeded")); }
        extensions::write_private(&self.directory.join(file), &bytes).map_err(|_| rpc(-32002, "plugin_data_unavailable"))?;
        Ok(Value::Null)
    }
}

struct State {
    child: Option<Child>,
    next: Option<Instant>,
    last: Instant,
    failed: usize,
    id: u64,
    jailed: bool,
}

impl State {
    fn failed(&mut self, backoff: &[Duration; 3]) {
        self.child = None;
        self.failed += 1;
        self.next = Some(Instant::now() + backoff[(self.failed - 1).min(backoff.len() - 1)]);
    }
}

struct Worker {
    node: Node,
    package: Package,
    host: Host,
    state: Arc<Mutex<State>>,
    slots: AtomicUsize,
    backoff: [Duration; 3],
    revoked: AtomicBool,
    process: Mutex<Option<Process>>,
}

impl Worker {
    fn new(node: impl Into<Node>, package: Package, data: &Path, granted: BTreeSet<Capability>) -> Self {
        Self::with_policy(node, package, data, granted, IDLE_LIMIT, [1, 5, 30].map(Duration::from_secs))
    }

    fn with_policy(node: impl Into<Node>, package: Package, data: &Path, granted: BTreeSet<Capability>, idle: Duration, backoff: [Duration; 3]) -> Self {
        let host = Host {
            directory: data.join(&package.manifest.id),
            grants: granted.intersection(&package.manifest.capabilities).copied().collect(),
            notices: Mutex::default(),
            observe: package.manifest.contributes.hooks.contains(&Hook::PromptBefore),
        };
        let state = Arc::new(Mutex::new(State { child: None, next: None, last: Instant::now(), failed: 0, id: 1, jailed: false }));
        let weak = Arc::downgrade(&state);
        let _ = thread::Builder::new().name("plugin worker idle".into()).spawn(move || {
            let tick = idle.min(Duration::from_secs(1)).max(Duration::from_millis(5));
            loop {
                thread::sleep(tick);
                let Some(state) = weak.upgrade() else { return; };
                if let Ok(mut state) = state.try_lock()
                    && let Some(child) = &state.child {
                    if !child.process.is_running() {
                        state.failed(&backoff);
                    } else if state.last.elapsed() >= idle {
                        state.child = None;
                    }
                }
            }
        });
        Self { node:node.into(), package, host, state, slots: AtomicUsize::new(0), backoff,
            revoked: AtomicBool::new(false), process: Mutex::default() }
    }

    fn command(&self, id: &str, args: Value) -> Result<Value> {
        if !self.package.manifest.contributes.commands.iter().any(|command| command.id == id) {
            return Err("Worker 未声明此命令".into());
        }
        self.invoke("commands.run", json!({"id":id,"args":args}), COMMAND_LIMIT)
    }

    fn prompt(&self, text: &str) -> Result<()> {
        if !self.package.manifest.contributes.hooks.contains(&Hook::PromptBefore) {
            return Err("Worker 未声明 prompt.before".into());
        }
        if !self.invoke("hooks.run", json!({"name":"prompt.before","event":{"text":text}}), HOOK_LIMIT)?.is_null() {
            return Err("开发宿主只接受观察型钩子，不能改写或拦截消息".into());
        }
        Ok(())
    }

    fn invoke(&self, method: &str, params: Value, limit: Duration) -> Result<Value> {
        let (value, notices) = self.invoke_report(method, params, limit)?;
        self.host.notices.lock().map_err(extensions::err)?.extend(notices);
        Ok(value)
    }

    fn invoke_report(&self, method: &str, params: Value, limit: Duration) -> Result<(Value, Vec<String>)> {
        if self.slots.fetch_add(1, Ordering::AcqRel) >= api::MAX_IN_FLIGHT {
            self.slots.fetch_sub(1, Ordering::Release);
            return Err("Worker 正忙：最多 4 个待处理调用".into());
        }
        struct Slot<'a>(&'a AtomicUsize);
        impl Drop for Slot<'_> {
            fn drop(&mut self) { self.0.fetch_sub(1, Ordering::Release); }
        }
        let _slot = Slot(&self.slots);
        let deadline = Instant::now() + limit;
        let mut state = loop {
            if self.revoked.load(Ordering::Acquire) { return Err("Worker 已停用".into()); }
            if Instant::now() >= deadline { return Err("Worker 等待超时".into()); }
            match self.state.try_lock() {
                Ok(state) => break state,
                Err(TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(3)),
                Err(TryLockError::Poisoned(_)) => return Err("Worker 状态不可用".into()),
            }
        };
        if state.child.as_ref().is_some_and(|child| !child.process.is_running()) { state.failed(&self.backoff); }
        if state.failed >= 3 { return Err("Worker 出错：连续 3 次异常，须手动重试".into()); }
        if state.next.is_some_and(|next| next > Instant::now()) { return Err("Worker 稍后重试：正在退避".into()); }
        if state.child.is_none() {
            let launched = Child::start(&self.node.path, &self.package, &self.host.directory, &self.host.grants).and_then(|child| {
                {
                    let mut process = self.process.lock().map_err(extensions::err)?;
                    if self.revoked.load(Ordering::Acquire) { return Err("Worker 已停用".into()); }
                    *process = Some(child.process.clone());
                }
                let init = child.exchange(0, "initialize", json!({"protocolVersion":api::PROTOCOL,"api":self.package.manifest.api.trim_start_matches('^')}), deadline, None, &self.revoked)
                    .map_err(Failure::text)?;
                if init["protocolVersion"].as_u64() != Some(api::PROTOCOL.into()) { return Err("Worker 协议版本不兼容".into()); }
                Ok(child)
            });
            match launched {
                Ok(child) => state.child = Some(child),
                Err(error) => {
                    state.failed(&self.backoff);
                    if error.starts_with("无法启动沙箱") { state.failed = state.failed.max(3); state.jailed = true; }
                    return Err(error);
                }
            }
        }
        let id = state.id;
        state.id += 1;
        let host = Host { directory: self.host.directory.clone(), grants: self.host.grants.clone(),
            notices: Mutex::default(), observe: self.host.observe };
        let outcome = state.child.as_ref().expect("worker started").exchange(id, method, params, deadline, Some(&host), &self.revoked);
        state.last = Instant::now();
        match outcome {
            Ok(value) => { state.next = None; state.failed = 0; Ok((value, host.notices.into_inner().map_err(extensions::err)?)) }
            Err(error @ Failure::Remote(_)) => { state.next = None; state.failed = 0; Err(error.text()) }
            Err(error) => { state.failed(&self.backoff); Err(error.text()) }
        }
    }

    fn retry(&self) {
        let mut state = self.state.lock().unwrap();
        state.child = None;
        state.next = None;
        state.failed = 0;
        state.jailed = false;
    }

    fn stop(&self) {
        self.revoked.store(true, Ordering::Release);
        if let Ok(mut process) = self.process.lock() && let Some(process) = process.take() { process.kill(); }
        if let Ok(mut state) = self.state.try_lock() { state.child = None; }
    }
}

impl Worker {
    fn dev_view(&self, view: &str, action: Option<&str>) -> Result<Value> {
        let info = self.package.manifest.contributes.views.iter().find(|v| v.id == view)
            .ok_or("Worker 未声明这个插件页面")?;
        let (value, mut notices) = self.invoke_report("ui.render", json!({"view":view}), VIEW_LIMIT)?;
        let mut tree = api::ui::Tree::response(None,&value)?;
        if let Some(action) = action {
            tree.authorize_action(action)?;
            let (value, next) = self.invoke_report("ui.action", json!({"view":view,"action":action}), VIEW_LIMIT)?;
            tree = api::ui::Tree::response(Some(&tree),&value)?;
            notices.extend(next);
        }
        Ok(json!({"view":info,"tree":tree,"notices":notices}))
    }
}

pub(crate) struct PreviewPage {
    worker: Worker,
    _directory: tempfile::TempDir,
}

#[cfg(feature = "ui-test")]
const BOARD_MANIFEST: &str = include_str!("../../../../examples/plugins/project-board/dolina-plugin.json");

impl PreviewPage {
    #[cfg(not(feature = "ui-test"))]
    pub(crate) fn views() -> Vec<api::ui::View> { Vec::new() }

    #[cfg(not(feature = "ui-test"))]
    pub(crate) fn new() -> Result<Self> { Err("当前构建未启用页面预览".into()) }

    #[cfg(feature = "ui-test")]
    pub(crate) fn views() -> Vec<api::ui::View> {
        serde_json::from_str::<api::WorkerManifest>(BOARD_MANIFEST).expect("bundled preview manifest").contributes.views
    }

    #[cfg(feature = "ui-test")]
    pub(crate) fn new() -> Result<Self> {
        let directory = tempfile::tempdir().map_err(extensions::err)?;
        for (name, contents) in [
            ("dolina-plugin.json", BOARD_MANIFEST),
            ("main.mjs", include_str!("../../../../examples/plugins/project-board/main.mjs")),
            ("sdk.mjs", include_str!("../../../../examples/plugins/project-board/sdk.mjs")),
        ] {
            std::fs::write(directory.path().join(name), contents).map_err(extensions::err)?;
        }
        let package = Package::load(directory.path())?;
        if !package.manifest.capabilities.is_empty() {
            return Err("示例页面不得请求宿主权限".into());
        }
        let worker = Worker::new(node_runtime::worker(&extensions::root(), package.manifest.runtime.as_ref())?, package, directory.path(), BTreeSet::new());
        Ok(Self { worker, _directory: directory })
    }

    pub(crate) fn render(&self, view: &str, action: Option<&str>) -> Result<api::ui::Tree> {
        if !self.worker.package.manifest.contributes.views.iter().any(|item| item.id == view) {
            return Err("Worker 未声明这个插件页面".into());
        }
        let (method, params) = if let Some(action) = action {
            ("ui.action", json!({"view":view,"action":action}))
        } else {
            ("ui.render", json!({"view":view}))
        };
        let (value, _) = self.worker.invoke_report(method, params, VIEW_LIMIT)?;
        api::ui::Tree::decode(&value)
    }

    pub(crate) fn stop(&self) { self.worker.stop(); }
}

impl Drop for PreviewPage {
    fn drop(&mut self) { self.stop(); }
}

struct Live { dir: PathBuf, scope: extensions::PluginScope, worker: Arc<Worker> }
type LiveWorkers = BTreeMap<(PathBuf, String), Live>;
static LIVE: LazyLock<Mutex<LiveWorkers>> = LazyLock::new(Mutex::default);

pub(crate) fn sync(root: &Path, library: &extensions::Library) {
    pages::sync(root, library);
    if let Ok(mut registry) = LIVE.lock() {
        registry.retain(|(directory, id), live| {
            let keep = directory != root || library.plugins.iter().any(|plugin| {
                plugin.id == *id && plugin.dir == live.dir && plugin.scope == live.scope && plugin.worker.is_some() && plugin.on
            });
            if !keep { live.worker.stop(); }
            keep
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status { Idle, Running, Failed, NoSandbox }

pub(crate) fn status(root: &Path, plugin: &extensions::Plugin) -> Status {
    let worker = LIVE.lock().ok().and_then(|registry| registry.get(&(root.to_path_buf(), plugin.id.clone()))
        .filter(|live| live.dir == plugin.dir).map(|live| live.worker.clone()));
    let Some(worker) = worker else { return Status::Idle; };
    match worker.state.try_lock() {
        Ok(state) if state.failed >= 3 && state.jailed => Status::NoSandbox,
        Ok(state) if state.failed >= 3 => Status::Failed,
        Ok(state) if state.child.is_none() => Status::Idle,
        _ => Status::Running,
    }
}

pub(crate) fn retry(root: &Path, plugin: &extensions::Plugin) -> Result<()> {
    let registry = LIVE.lock().map_err(extensions::err)?;
    if let Some(live) = registry.get(&(root.to_path_buf(), plugin.id.clone())).filter(|live| live.dir == plugin.dir) {
        if !live.worker.state.try_lock().is_ok_and(|state| state.failed >= 3) {
            return Err("Worker 未处于需要重试的状态".into());
        }
        live.worker.retry();
        Ok(())
    } else { Err("Worker 已停用或版本已变化".into()) }
}

use super::declarative::CommandTarget;

pub(crate) fn commands(root: &Path, project: &Path, grants: &extensions::PluginGrants) -> Vec<(CommandTarget, String, String)> {
    let Ok(library) = extensions::Library::load(root) else { return vec![]; };
    library.plugins.into_iter().filter(|plugin| plugin.active(project, grants)).flat_map(|plugin| {
        let Some(review) = plugin.worker else { return vec![]; };
        review.manifest.contributes.commands.into_iter().map(|command| (
            CommandTarget { plugin: plugin.id.clone(), snapshot: plugin.dir.clone(), command: command.id },
            command.title, plugin.name.clone(),
        )).collect::<Vec<_>>()
    }).collect()
}

fn authorized(root: &Path, project: &Path, grants: &extensions::PluginGrants, id: &str, dir: &Path, observe: bool) -> Result<extensions::Plugin> {
    extensions::Library::load(root)?.plugins.into_iter().find(|plugin| {
        plugin.id == id && plugin.dir == dir && plugin.active(project, grants)
            && plugin.worker.as_ref().is_some_and(|review| !observe || review.observe)
    }).ok_or_else(|| "插件已关闭、卸载、更新或未在本对话开启".into())
}

fn acquire(root: &Path, project: &Path, grants: &extensions::PluginGrants, id: &str, dir: &Path, observe: bool) -> Result<Arc<Worker>> {
    let plugin = authorized(root, project, grants, id, dir, observe)?;
    let review = plugin.worker.as_ref().ok_or("Worker 权限无效")?;
    let key = (root.to_path_buf(), id.to_owned());
    if fingerprint(dir).ok().as_ref() != Some(&review.digest) {
        if let Ok(mut registry) = LIVE.lock() && registry.get(&key).is_some_and(|item| item.dir == dir)
            && let Some(item) = registry.remove(&key) { item.worker.stop(); }
        return Err("已审核的 Worker 文件已改变，请从安装来源重新确认".into());
    }
    {
        let registry = LIVE.lock().map_err(extensions::err)?;
        authorized(root, project, grants, id, dir, observe)?;
        if let Some(live) = registry.get(&key).filter(|live| live.dir == dir) { return Ok(live.worker.clone()); }
    }
    let package = Package::load(dir)?;
    if package.manifest.id != id { return Err("Worker ID 与授权不一致".into()); }
    let storage = review.storage.as_ref().filter(|key| extensions::valid_id(key)).ok_or("Worker 数据目录未授权")?;
    let mut worker = Worker::new(node_runtime::worker(root, package.manifest.runtime.as_ref())?, package, &root.join("worker-data").join(storage), review.manifest.capabilities.clone());
    worker.host.observe = review.observe;
    let mut registry = LIVE.lock().map_err(extensions::err)?;
    let active = authorized(root, project, grants, id, dir, observe)?;
    if let Some(live) = registry.get(&key).filter(|live| live.dir == dir) { return Ok(live.worker.clone()); }
    let worker = Arc::new(worker);
    if let Some(old) = registry.insert(key, Live { dir: dir.to_path_buf(), scope: active.scope, worker: worker.clone() }) { old.worker.stop(); }
    Ok(worker)
}

pub(crate) fn run(root: &Path, project: &Path, grants: &extensions::PluginGrants, target: &CommandTarget) -> Result<(Value, Vec<String>)> {
    let worker = acquire(root, project, grants, &target.plugin, &target.snapshot, false)?;
    if !worker.package.manifest.contributes.commands.iter().any(|command| command.id == target.command) {
        return Err("Worker 未声明此命令".into());
    }
    worker.invoke_report("commands.run", json!({"id":target.command,"args":{}}), COMMAND_LIMIT)
}

/// Observe only a normal conversation's typed body, never linked, automation,
/// group prompts, retrieved context, native CLI config, or attachments.
pub(crate) fn observe(conversation: &super::Conversation, text: &str) -> Vec<String> {
    if conversation.group || conversation.linked || conversation.automation || text.trim().is_empty() { return vec![]; }
    let Ok(library) = extensions::Library::load(&conversation.root) else { return vec![]; };
    let grants = &conversation.overrides.plugin_on;
    let eligible = library.plugins.into_iter().filter(|plugin| {
        plugin.active(&conversation.project, grants) && plugin.worker.as_ref().is_some_and(|review| review.observe)
    }).collect::<Vec<_>>();
    if eligible.is_empty() { return vec![]; }
    let deadline = Instant::now() + HOOK_LIMIT;
    let (sender, receiver) = mpsc::sync_channel(8);
    let conversation = conversation.clone();
    let text = text.to_owned();
    let _ = thread::Builder::new().name("plugin prompt observers".into()).spawn(move || {
        for plugin in eligible {
            if Instant::now() >= deadline { break; }
            let Ok(worker) = acquire(&conversation.root, &conversation.project, &conversation.overrides.plugin_on, &plugin.id, &plugin.dir, true) else { continue; };
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() { break; }
            if let Ok((value, notices)) = worker.invoke_report("hooks.run", json!({"name":"prompt.before","event":{"text":text}}), remaining)
                && value.is_null() && sender.try_send(notices).is_err() { break; }
        }
    });
    let mut notices = vec![];
    while let Ok(next) = receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) { notices.extend(next); }
    notices
}

pub(crate) fn job_call(root:&Path,project:&Path,plugin:&extensions::Plugin,method:&str,params:Value)->Result<Value>{
    let worker=acquire(root,project,&Default::default(),&plugin.id,&plugin.dir,false)?;
    worker.invoke(method,params,Duration::from_secs(30))
}

pub(crate) fn dev(args: impl Iterator<Item = std::ffi::OsString>) -> Result<Value> {
    let args = args.map(|arg| arg.into_string().map_err(|_| "参数不是 UTF-8".to_owned())).collect::<Result<Vec<_>>>()?;
    if let [action, path] = args.as_slice()
        && action == "validate" {
        let (manifest, files) = distribution(Path::new(path), &[])?;
        return Ok(json!({"valid":true,"manifest":manifest,"files":files.0.keys().collect::<Vec<_>>(),"digest":files.digest()}));
    }
    if let [action, path, output, additional @ ..] = args.as_slice()
        && action == "pack" {
        let (_, files) = distribution(Path::new(path), additional)?;
        return archive_files(files, Path::new(output));
    }
    if let [trust, path, verb, id] = args.as_slice()
        && verb == "status" {
        if trust != "--trust-local-code" { return Err("预览本机插件代码必须使用 --trust-local-code".into()); }
        let package = Package::load(Path::new(path))?;
        if !package.manifest.contributes.status_bar_items.iter().any(|item| &item.id == id) {
            return Err("底栏状态未声明".into());
        }
        let data = tempfile::tempdir().map_err(extensions::err)?;
        let worker = Worker::new(node_runtime::worker(&extensions::root(), package.manifest.runtime.as_ref())?, package, data.path(), BTreeSet::new());
        let response = worker.invoke_report("status.render", json!({"id":id}), pages::STATUS_LIMIT);
        worker.stop();
        return serde_json::to_value(api::ui::StatusValue::decode(response?.0)?).map_err(extensions::err);
    }
    if let [trust, path, verb, id, action @ ..] = args.as_slice()
        && verb == "view" {
        if trust != "--trust-local-code" { return Err("预览本机插件代码必须使用 --trust-local-code".into()); }
        if action.len() > 1 { return Err("用法：view <页面 ID> [明确要运行的动作 ID]".into()); }
        let package = Package::load(Path::new(path))?;
        if !matches!(package.manifest.api.strip_prefix('^'), Some(api::ui::API | api::tasks::API | api::composer::API | api::points::API | api::task_spec::API | api::task_spec::EXTENDED_API)) { return Err("view 需要 ^1.4 或更新的 Worker API".into()); }
        let data = tempfile::tempdir().map_err(extensions::err)?;
        let granted = package.manifest.capabilities.clone();
        let worker = Worker::new(node_runtime::worker(&extensions::root(), package.manifest.runtime.as_ref())?, package, data.path(), granted);
        return worker.dev_view(id, action.first().map(String::as_str));
    }
    if let [trust, path, verb, id, action @ ..] = args.as_slice()
        && verb == "message" {
        if trust != "--trust-local-code" { return Err("预览本机插件代码必须使用 --trust-local-code".into()); }
        if action.len() > 1 { return Err("用法：message <卡片 ID> [动作 ID]".into()); }
        let package = Package::load(Path::new(path))?;
        if !package.manifest.contributes.message_blocks.iter().any(|block| &block.id == id) {
            return Err("消息卡片未声明".into());
        }
        let data = tempfile::tempdir().map_err(extensions::err)?;
        let worker = Worker::new(node_runtime::worker(&extensions::root(), package.manifest.runtime.as_ref())?, package, data.path(), BTreeSet::new());
        let mut params = json!({"block":id,"event":{"agent":"pi","turn":1}});
        let card = api::blocks::Content::decode(worker.invoke("message.render", params.clone(), VIEW_LIMIT)?)?;
        let card = if let Some(action) = action.first() {
            let card = card.ok_or("当前轮次没有卡片")?;
            api::ui::Tree::decode(&card.tree)?.authorize_action(action)?;
            params["action"] = json!(action);
            api::blocks::Content::decode(worker.invoke("message.action", params, VIEW_LIMIT)?)?
        } else { card };
        return serde_json::to_value(card).map_err(extensions::err);
    }
    let (path, task) = development::parse(&args)?;
    let package = Package::load(path)?;
    let data = tempfile::tempdir().map_err(extensions::err)?;
    let granted = package.manifest.capabilities.clone();
    let worker = Worker::new(node_runtime::worker(&extensions::root(), package.manifest.runtime.as_ref())?, package, data.path(), granted);
    task.execute(&worker)
}

#[cfg(test)]
#[path = "worker_tests.rs"]
mod tests;

#[test]
fn task_declarations_require_a_strict_worker() {
    assert!(strict_api("^1.8"));
    assert!(strict_api("^1.9"));
    let root = tempfile::tempdir().unwrap();
    let mut manifest = json!({
        "manifestVersion":1,"id":"fixture.issues","name":"工单","version":"1.0.0","description":"工单测试",
        "execution":"worker","api":"^1.8","main":"main.mjs","capabilities":["network"],
        "contributes":{"views":[{"id":"issues","title":"工单","surface":"taskSource","taskConnection":"sharedPassword",
            "task":{"connection":[{"id":"url","label":"服务"},{"id":"account","label":"用户"},{"id":"secret","label":"密码"}],
                    "kinds":[{"id":"task","label":"工单","aliases":["issue"]}]}}]}
    });
    std::fs::write(root.path().join("main.mjs"),"export {};").unwrap();
    let load = |value:&Value| {
        std::fs::write(root.path().join(super::manifest::FILE),value.to_string()).unwrap();
        Package::load(root.path()).map(|_| ())
    };
    load(&manifest).unwrap();
    let mut extended=manifest.clone();
    extended["contributes"]["views"][0]["task"]["kinds"][0]["id"]=json!("incident");
    assert!(load(&extended).is_err());
    extended["api"]=json!("^1.9");
    load(&extended).unwrap();
    manifest["api"] = json!("^1.7");
    assert!(load(&manifest).is_err());
    manifest["contributes"]["views"][0].as_object_mut().unwrap().remove("task");
    load(&manifest).unwrap();
    manifest["api"] = json!("^1.8");
    assert!(load(&manifest).is_err());
}
