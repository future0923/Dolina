//! A linked adapter is a transport for an already reviewed task source.
//! Discovery, connection revisions and the final write gesture stay in the host.
mod http;
#[cfg(test)]
mod tests;
use super::{Config, Target, can_write_item, extensions, shared};
use crate::plugins::review;
use dolina_gpui::task as ui;
use dolina_plugin_api::ui::Surface;
use dolina_plugin_sdk::{
    tasks::{Error, Registration, Session},
    valid_id,
};
use serde_json::{Value, json};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

static ADAPTERS: OnceLock<&'static [Registration]> = OnceLock::new();

pub(crate) fn install(adapters: &'static [Registration]) {
    assert!(
        ADAPTERS.set(adapters).is_ok(),
        "task adapters already registered"
    );
}

fn select<'a>(
    adapters: &'a [Registration],
    plugin: &str,
    source: &str,
    digest: &str,
) -> Result<Option<&'a Registration>, Error> {
    select_entry(adapters, |adapter| adapter, plugin, source, digest)
}

// Select the layout and transport as one contribution. An invalid or duplicate
// entry must not fall through to a different adapter that could receive secrets.
fn select_entry<'a, T>(
    entries: &'a [T],
    registration: fn(&T) -> &Registration,
    plugin: &str,
    source: &str,
    digest: &str,
) -> Result<Option<&'a T>, Error> {
    let mut entries = entries.iter().filter(|item| {
        let a = registration(item);
        a.plugin == plugin && a.source == source
    });
    let Some(entry) = entries.next() else {
        return Ok(None);
    };
    let adapter = registration(entry);
    if entries.next().is_some()
        || !valid_id(plugin)
        || !valid_id(source)
        || !valid_id(adapter.revision)
        || !adapter.fingerprints.contains(&digest)
        || adapter.fingerprints.iter().any(|hash| {
            hash.len() != 64 || !hash.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        })
    {
        return Err(Error::Invalid);
    }
    Ok(Some(entry))
}

/// Static builds may admit a data-only declaration pinned into the host binary.
/// A stock client has no such registrations. Never authorize an unsigned image.
pub(crate) fn linked(manifest: &dolina_plugin_api::CodeManifest, digest: &str) -> bool {
    let Some(adapters) = ADAPTERS.get() else { return false };
    manifest.files.is_empty() && manifest.contributes.views.iter()
        .filter(|view| view.surface == Surface::TaskSource)
        .all(|view| matches!(select(adapters, &manifest.id, &view.id, digest), Ok(Some(_))))
}

fn installed(
    target: &Target,
    tasks: &'static [ui::Contribution],
) -> Result<Option<&'static ui::Contribution>, Error> {
    select_entry(
        tasks,
        |task| &task.adapter,
        &target.plugin,
        &target.view.id,
        target.fingerprint(),
    )
}

pub(crate) fn layout(target: &Target) -> Option<&'static dyn ui::Layout> {
    if target.requires_desktop() {
        let exports = crate::plugins::desktop::get(&target.plugin, &target.snapshot)?;
        return installed(target, exports.tasks)
            .ok()
            .flatten()
            .map(|task| task.layout);
    }
    let binding = binding(target).ok()??;
    ui::find(&target.plugin, &target.view.id, &binding)
}

fn adapter(target: &Target) -> Result<Option<&'static Registration>, Error> {
    if target.requires_desktop() {
        let exports =
            crate::plugins::desktop::get(&target.plugin, &target.snapshot).ok_or(Error::Revoked)?;
        let task = installed(target, exports.tasks)?.ok_or(Error::Invalid)?;
        return Ok(Some(&task.adapter));
    }
    select(
        ADAPTERS.get().copied().unwrap_or_default(),
        &target.plugin,
        &target.view.id,
        target.fingerprint(),
    )
}

/// A missing adapter means Worker routing. The caller also binds a Worker
/// connection to its reviewed snapshot before lending it any credentials.
pub(super) fn marker(revision: &str, digest: &str, epoch: u64) -> String {
    format!("{revision}:{digest}:{epoch}")
}

pub(crate) fn binding(target: &Target) -> Result<Option<String>, String> {
    let adapter = adapter(target).map_err(|_| "任务来源版本与当前桌面组件不匹配，请检查安装包")?;
    Ok(adapter.map(|a| marker(a.revision, target.fingerprint(), target.view_epoch())))
}

struct Client {
    http: http::Http,
    session: Box<dyn Session>,
}
struct Lease {
    root: PathBuf,
    target: Target,
    installation: String,
    revision: String,
    url: String,
    account: String,
    revoked: AtomicBool,
    client: Mutex<Option<Client>>,
}
struct Entry {
    // The mutex is shared for as long as any borrower exists, even after a
    // failed login or if the cookie expires while another request is queued.
    lease: Weak<Lease>,
    // Only a live cookie keeps an otherwise idle client in memory.
    cached: Option<(Instant, Arc<Lease>)>,
}
static POOL: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
const MAX_IDLE: Duration = Duration::from_secs(300);

fn invalidate(predicate: impl Fn(&Lease) -> bool) {
    if let Ok(mut pool) = POOL.lock() {
        pool.retain(|entry| {
            let Some(lease) = entry.lease.upgrade() else {
                return false;
            };
            if !predicate(&lease) {
                return true;
            }
            lease.revoked.store(true, Ordering::Release);
            false
        });
    }
}
pub(crate) fn sync(root: &Path, library: &extensions::Library) {
    invalidate(|lease| {
        lease.root == root && !lease.target.native_authorized(library, &lease.installation)
    });
}
pub(crate) fn end_connection(revision: &str) {
    invalidate(|lease| lease.revision == revision);
}

fn acquire(root: &Path, target: &Target, cfg: &Config) -> Result<Arc<Lease>, Error> {
    let installation = target.installation(root).ok_or(Error::Revoked)?;
    let mut pool = POOL.lock().map_err(|_| Error::Revoked)?;
    pool.retain(|e| e.lease.strong_count() > 0);
    if let Some((i, lease)) = pool.iter().enumerate().find_map(|(i, e)| {
        let l = e.lease.upgrade()?;
        (l.root == root
            && l.installation == installation
            && l.revision == cfg.revision
            && l.target.plugin == target.plugin
            && l.target.view.id == target.view.id
            && l.target.view_epoch() == target.view_epoch()
            && l.target.fingerprint() == target.fingerprint()
            && l.url == cfg.url
            && l.account == cfg.account)
            .then_some((i, l))
    }) {
        let entry = pool.remove(i);
        pool.push(entry);
        return Ok(lease);
    }
    if pool.len() >= 16 {
        let i = pool
            .iter()
            .position(|e| e.lease.strong_count() <= usize::from(e.cached.is_some()))
            .ok_or(Error::Network)?;
        pool.remove(i);
    }
    let lease = Arc::new(Lease {
        root: root.into(),
        target: target.clone(),
        installation,
        revision: cfg.revision.clone(),
        url: cfg.url.clone(),
        account: cfg.account.clone(),
        revoked: AtomicBool::new(false),
        client: Mutex::new(None),
    });
    pool.push(Entry {
        lease: Arc::downgrade(&lease),
        cached: None,
    });
    Ok(lease)
}

fn cached(lease: &Arc<Lease>) -> bool {
    POOL.lock().is_ok_and(|pool| {
        pool.iter().any(|e| {
            e.cached.as_ref().is_some_and(|(deadline, client)| {
                Arc::ptr_eq(lease, client) && *deadline > Instant::now()
            })
        })
    })
}

fn release_cookie(lease: &Weak<Lease>, deadline: Instant) {
    if let Ok(mut pool) = POOL.lock()
        && let Some(entry) = pool.iter_mut().find(|e| e.lease.ptr_eq(lease))
        && entry.cached.as_ref().is_some_and(|(d, _)| *d == deadline)
    {
        entry.cached = None;
    }
}

// Repeated reads keep the original cookie deadline. No background polling.
fn expire(lease: &Arc<Lease>, ttl: Option<Duration>) {
    let Ok(mut pool) = POOL.lock() else { return };
    let weak = Arc::downgrade(lease);
    let Some(entry) = pool.iter_mut().find(|e| e.lease.ptr_eq(&weak)) else {
        return;
    };
    let ttl = ttl.unwrap_or_default().min(MAX_IDLE);
    if ttl.is_zero() {
        entry.cached = None;
        return;
    }
    let now = Instant::now();
    let deadline = now + ttl;
    if entry
        .cached
        .as_ref()
        .is_some_and(|(d, _)| *d > now && *d <= deadline)
    {
        return;
    }
    entry.cached = Some((deadline, lease.clone()));
    smol::spawn(async move {
        smol::Timer::at(deadline).await;
        release_cookie(&weak, deadline);
    })
    .detach();
}

fn invoke(
    root: &Path,
    target: &Target,
    adapter: &Registration,
    cfg: &Config,
    secret: &str,
    method: &str,
    task: &Value,
    pending: bool,
    inherited: Option<&str>,
) -> Result<Value, Error> {
    let write = method == "tasks.write";
    let wire = super::transport_config(target, cfg, method, task).map_err(|_| Error::Denied)?;
    if target.view.surface != Surface::TaskSource
        || !shared(&target.view)
        || cfg.token
        || cfg.revision.is_empty()
        || !matches!(
            method,
            "tasks.list" | "tasks.get" | "tasks.image" | "tasks.lookup" | "tasks.write"
        )
        || write
            && !task["id"]
                .as_str()
                .is_some_and(|id| can_write_item(&wire, id))
        || review::fingerprint(&target.snapshot).as_deref() != Ok(target.fingerprint())
    {
        return Err(Error::Revoked);
    }
    let lease = acquire(root, target, cfg)?;
    let live_revision = || {
        if pending {
            method == "tasks.list"
                && inherited.is_none_or(|previous| {
                    super::config(target, Path::new("")).is_some_and(|cfg| cfg.revision == previous)
                })
        } else {
            super::config(target, Path::new("")).is_some_and(|saved| {
                saved.revision == cfg.revision
                    && saved.account == cfg.account
                    && saved.url == cfg.url
                    && saved.allow_write == cfg.allow_write
                    && saved.write_id == cfg.write_id
            })
        }
    };
    let valid = || {
        !lease.revoked.load(Ordering::Acquire)
            && live_revision()
            && extensions::Library::load(root)
                .is_ok_and(|lib| target.native_authorized(&lib, &lease.installation))
    };
    let mut guard = lease.client.lock().map_err(|_| Error::Revoked)?;
    if !valid() {
        expire(&lease, None);
        return Err(Error::Revoked);
    }
    // Check after locking: the preceding call may have failed or the timer
    // may have fired while this borrower was waiting for the client.
    if guard.is_some() && !cached(&lease) {
        *guard = None;
    }
    let mut ttl = None;
    let response = catch_unwind(AssertUnwindSafe(|| {
        if guard.is_none() {
            *guard = Some(Client {
                http: http::Http::new()?,
                session: (adapter.create)(),
            });
        }
        let client = guard.as_mut().unwrap();
        let result = client
            .http
            .invoke(adapter, &wire, secret, write, &valid, |http| {
                client.session.dispatch(http, method, task)
            });
        if target.view.task.as_ref().is_some_and(|s| s.reuse_session) {
            ttl = client.session.remaining();
        }
        result
    }))
    .unwrap_or(Err(if write {
        Error::Unknown
    } else {
        Error::Service
    }));
    if !valid() || review::fingerprint(&target.snapshot).as_deref() != Ok(target.fingerprint()) {
        expire(&lease, None);
        return Err(Error::Revoked);
    }
    expire(&lease, ttl);
    response
}

pub(super) fn request(
    root: &Path,
    target: &Target,
    method: &str,
    cfg: &Config,
    secret: &str,
    task: &Value,
    pending: bool,
    inherited: Option<&str>,
) -> Result<Option<Value>, String> {
    if cfg.adapter.as_deref() != Some(super::connection_marker(target)?.as_str()) {
        return Err("任务来源已切换，请重新连接".into());
    }
    let Some(adapter) = adapter(target).map_err(|_| "任务来源注册无效")? else {
        return Ok(None);
    };
    match invoke(
        root, target, adapter, cfg, secret, method, task, pending, inherited,
    ) {
        Ok(value) => Ok(Some(value)),
        Err(Error::Revoked) => Err("任务来源授权已失效，请重新检查连接".into()),
        Err(_) if method == "tasks.write" => Err("未收到任务来源的提交回执，请先核对记录".into()),
        Err(Error::Login | Error::Expired) => Ok(Some(json!({"connectionError":"login"}))),
        Err(Error::Network) => Ok(Some(json!({"connectionError":"network"}))),
        Err(Error::Denied) => Err("没有查看该事项的权限".into()),
        Err(Error::Missing) => Err("没有这个编号".into()),
        Err(_) => Ok(Some(json!({"connectionError":"service"}))),
    }
}
