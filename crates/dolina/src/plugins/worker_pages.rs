use std::sync::Weak;

use super::*;
use api::ui::Tree;
use api::ui::{StatusItem, StatusValue};
use api::blocks::{Block, Content, TurnEnd};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub plugin: String,
    pub name: String,
    pub view: api::ui::View,
    pub snapshot: PathBuf,
    project: Option<PathBuf>,
    scope: extensions::PluginScope,
    digest: String,
    desktop: Option<String>,
    epoch: u64,
}

// Never substitute the Worker-only implementation when an approved desktop
// companion for this installation could not be activated.
fn desktop_available(plugin: &extensions::Plugin) -> bool {
    if plugin.desktop.is_some() {
        return crate::plugins::desktop::get(&plugin.id, &plugin.dir).is_some();
    }
    plugin.native_tasks.as_ref().is_none_or(|r| crate::task_sources::native::linked(&r.manifest, &r.digest))
}

fn in_scope(scope: &extensions::PluginScope, project: Option<&Path>) -> bool {
    match scope {
        extensions::PluginScope::All => true,
        extensions::PluginScope::Project { root } => project == Some(root.as_path()),
        extensions::PluginScope::Manual => false,
    }
}

impl Target {
    pub(crate) fn installation(&self, root: &Path) -> Option<String> {
        self.installed(&extensions::Library::load(root).ok()?)?.storage.clone()
    }

    pub(crate) fn skip_node_lookup(&self, library: &extensions::Library) -> bool {
        self.installed(library).is_some_and(|review| review.manifest.execution == "native" || review.manifest.runtime.is_some())
    }

    pub(crate) fn fingerprint(&self) -> &str { &self.digest }
    pub(crate) fn requires_desktop(&self) -> bool { self.desktop.is_some() }
    pub(crate) fn desktop_receipt(&self) -> Option<&str> { self.desktop.as_deref() }
    pub(crate) fn view_epoch(&self) -> u64 { self.epoch }
    pub(crate) fn native_authorized(&self, library: &extensions::Library, storage: &str) -> bool {
        self.installed(library).is_some_and(|review| {
            review.storage.as_deref() == Some(storage)
                && review.manifest.capabilities.contains(&api::Capability::Network)
        })
    }

    pub(crate) fn belongs_to(&self, project: Option<&Path>) -> bool {
        self.project.as_deref() == project
    }
    fn installed<'a>(&self, library: &'a extensions::Library) -> Option<&'a Review> {
        let plugin = library.plugins.iter().find(|plugin| {
            plugin.id == self.plugin
                && plugin.dir == self.snapshot
                && plugin.scope == self.scope
                && plugin.on
                && plugin.desktop == self.desktop
                && desktop_available(plugin)
                && (in_scope(&plugin.scope, self.project.as_deref())
                    || (self.view.surface.composer() && plugin.scope == extensions::PluginScope::Manual))
        })?;
        let review = plugin.review()?;
        (review.digest == self.digest
            && matches!(review.manifest.api.strip_prefix('^'), Some(api::ui::API | api::tasks::API | api::composer::API | api::points::API | api::task_spec::API | api::task_spec::EXTENDED_API))
            && review.approved_views.get(&self.view.id) == Some(&self.view)
            && review.view_epochs.get(&self.view.id) == Some(&self.epoch)
            && review.manifest.contributes.views.contains(&self.view))
        .then_some(review)
    }

    pub(crate) fn active(&self, root: &Path) -> bool {
        extensions::Library::load(root).is_ok_and(|library| self.installed(&library).is_some())
    }
}

impl Target {
    pub(crate) fn composer_task(&self, root: &Path) -> Option<Self> {
        let id = self.view.task_source.as_ref()?;
        available(root, self.project.as_deref()).into_iter()
            .find(|target| target.plugin == self.plugin && target.snapshot == self.snapshot
                && target.view.id == *id && target.view.surface == api::ui::Surface::TaskSource)
    }

    pub(crate) fn composer_request(&self, root: &Path, method: &str, choice: Option<&str>, cancelled: Arc<AtomicBool>) -> Result<Value> {
        let valid = match self.view.surface {
            api::ui::Surface::ComposerButton => method == "composer.run",
            api::ui::Surface::ComposerSource => matches!(method, "composer.list" | "composer.select") && self.view.task_source.is_none(),
            _ => false,
        };
        if !valid || !self.active(root) || cancelled.load(Ordering::Acquire) {
            return Err("输入框入口已不可用".into());
        }
        let package = Package::load(&self.snapshot)?;
        if fingerprint(&self.snapshot)? != self.digest || !package.manifest.contributes.views.contains(&self.view) {
            return Err("已审核的 Worker 文件已改变".into());
        }
        let data = tempfile::tempdir().map_err(extensions::err)?;
        let worker = Arc::new(Worker::new(node_runtime::worker(root, package.manifest.runtime.as_ref())?, package, data.path(), BTreeSet::new()));
        {
            let mut leases = PAGES.lock().map_err(extensions::err)?;
            if !self.active(root) { return Err("输入框入口授权已撤回".into()); }
            leases.retain(|lease| lease.worker.strong_count() > 0);
            leases.push(Lease { root: root.to_owned(), target: self.clone(), worker: Arc::downgrade(&worker) });
        }
        let (done, finished) = mpsc::channel();
        let running = Arc::downgrade(&worker);
        thread::spawn(move || {
            while let Err(mpsc::RecvTimeoutError::Timeout) = finished.recv_timeout(Duration::from_millis(80)) {
                if cancelled.load(Ordering::Acquire) {
                    if let Some(worker) = running.upgrade() { worker.stop(); }
                    break;
                }
            }
        });
        let response = worker.invoke_report(method, json!({"id": self.view.id, "choice": choice}), Duration::from_secs(10));
        let _ = done.send(());
        worker.stop();
        if !self.active(root) { return Err("输入框入口授权已撤回".into()); }
        Ok(response?.0)
    }
}

pub(crate) fn available(root: &Path, project: Option<&Path>) -> Vec<Target> {
    let Ok(library) = extensions::Library::load(root) else {
        return vec![];
    };
    available_in(&library, project)
}

pub(crate) fn available_in(library: &extensions::Library, project: Option<&Path>) -> Vec<Target> {
    approved(library, project).into_iter().filter(|target| !target.view.surface.composer()).collect()
}

pub(crate) fn composer_targets(root: &Path, project: &Path, grants: &extensions::PluginGrants) -> Vec<Target> {
    let Ok(library) = extensions::Library::load(root) else { return vec![]; };
    composer_targets_in(&library, project, grants)
}

pub(crate) fn composer_targets_in(library: &extensions::Library, project: &Path, grants: &extensions::PluginGrants) -> Vec<Target> {
    approved_for(library, Some(project), Some(grants)).into_iter()
        .filter(|target| target.view.surface.composer()).collect()
}

fn approved(library: &extensions::Library, project: Option<&Path>) -> Vec<Target> {
    approved_for(library, project, None)
}

fn approved_for(library: &extensions::Library, project: Option<&Path>, grants: Option<&extensions::PluginGrants>) -> Vec<Target> {
    library
        .plugins
        .iter()
        .filter(|plugin| match (project, grants) {
            (Some(project), Some(grants)) => plugin.active(project, grants),
            _ => plugin.on && in_scope(&plugin.scope, project),
        })
        .filter(|plugin| desktop_available(plugin))
        .flat_map(|plugin| {
            let Some(review) = plugin
                .review()
                .filter(|review| matches!(review.manifest.api.strip_prefix('^'), Some(api::ui::API | api::tasks::API | api::composer::API | api::points::API | api::task_spec::API | api::task_spec::EXTENDED_API)))
            else {
                return vec![];
            };
            review
                .manifest
                .contributes
                .views
                .iter()
                .filter_map(|view| {
                    if review.approved_views.get(&view.id) != Some(view) {
                        return None;
                    }
                    Some(Target {
                        plugin: plugin.id.clone(),
                        name: plugin.name.clone(),
                        view: view.clone(),
                        snapshot: plugin.dir.clone(),
                        project: project.map(Path::to_owned),
                        scope: plugin.scope.clone(),
                        digest: review.digest.clone(),
                        desktop: plugin.desktop.clone(),
                        epoch: *review.view_epochs.get(&view.id)?,
                    })
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StatusTarget {
    pub page: Target,
    pub item: StatusItem,
}

pub(crate) const STATUS_LIMIT: Duration = Duration::from_millis(1500);

pub(crate) fn status_targets(root: &Path, project: &Path) -> Vec<StatusTarget> {
    let Ok(library) = extensions::Library::load(root) else { return vec![]; };
    approved(&library, Some(project)).into_iter().flat_map(|page| {
        page.installed(&library).into_iter().flat_map(|review| {
            review.manifest.contributes.status_bar_items.iter()
        }).filter(|item| item.view == page.view.id)
            .map(|item| StatusTarget { page: page.clone(), item: item.clone() }).collect::<Vec<_>>()
    }).take(8).collect()
}

#[derive(Clone)]
pub(crate) struct BlockTarget {
    pub page: Target,
    pub block: Block,
}

pub(crate) fn block_targets(root: &Path, project: &Path) -> Vec<BlockTarget> {
    let Ok(library) = extensions::Library::load(root) else { return vec![]; };
    approved(&library, Some(project)).into_iter().flat_map(|page| {
        page.installed(&library).into_iter().flat_map(|review| &review.manifest.contributes.message_blocks)
            .filter(|block| block.view == page.view.id)
            .map(|block| BlockTarget { page: page.clone(), block: block.clone() }).collect::<Vec<_>>()
    }).take(8).collect()
}

impl BlockTarget {
    pub(crate) fn revision(&self) -> String {
        format!("{}:{}", self.page.digest, self.page.epoch)
    }

    pub(crate) fn render(&self, root: &Path, event: &TurnEnd, action: Option<(&Content, &str)>) -> Result<Option<Content>> {
        let live = || extensions::Library::load(root).is_ok_and(|library| {
            self.page.installed(&library).is_some_and(|review| review.manifest.contributes.message_blocks.contains(&self.block))
        });
        if !live() { return Err("消息卡片授权已撤回".into()); }
        let package = Package::load(&self.page.snapshot)?;
        if fingerprint(&self.page.snapshot)? != self.page.digest
            || !package.manifest.contributes.message_blocks.contains(&self.block)
        {
            return Err("已审核的 Worker 文件已改变".into());
        }
        let mut params = json!({"block": self.block.id, "event": event});
        let method = if let Some((content, id)) = action {
            Tree::decode(&content.tree)?.authorize_action(id)?;
            params["action"] = json!(id);
            "message.action"
        } else { "message.render" };
        let data = tempfile::tempdir().map_err(extensions::err)?;
        let worker = Arc::new(Worker::new(node_runtime::worker(root, package.manifest.runtime.as_ref())?, package, data.path(), BTreeSet::new()));
        {
            let mut leases = PAGES.lock().map_err(extensions::err)?;
            if !live() { return Err("消息卡片授权已撤回".into()); }
            leases.retain(|lease| lease.worker.strong_count() > 0);
            leases.push(Lease { root: root.to_owned(), target: self.page.clone(), worker: Arc::downgrade(&worker) });
        }
        let result = worker.invoke_report(method, params, VIEW_LIMIT);
        worker.stop();
        if !live() { return Err("消息卡片授权已撤回".into()); }
        Content::decode(result?.0)
    }
}

impl StatusTarget {
    pub(crate) fn snapshot(&self, root: &Path) -> Result<Option<StatusValue>> {
        let live = |library: &extensions::Library| {
            self.page.installed(library).is_some_and(|review| review.manifest.contributes.status_bar_items.contains(&self.item))
        };
        if !live(&extensions::Library::load(root)?) { return Err("底栏状态授权已撤回".into()); }
        let package = Package::load(&self.page.snapshot)?;
        if fingerprint(&self.page.snapshot)? != self.page.digest
            || !package.manifest.contributes.status_bar_items.contains(&self.item)
        {
            return Err("已审核的 Worker 文件已改变，请从安装来源重新确认".into());
        }
        let data = tempfile::tempdir().map_err(extensions::err)?;
        let worker = Arc::new(Worker::new(node_runtime::worker(root, package.manifest.runtime.as_ref())?, package, data.path(), BTreeSet::new()));
        {
            let mut leases = PAGES.lock().map_err(extensions::err)?;
            if !live(&extensions::Library::load(root)?) { return Err("底栏状态授权已撤回".into()); }
            leases.retain(|lease| lease.worker.strong_count() > 0);
            leases.push(Lease { root: root.to_owned(), target: self.page.clone(), worker: Arc::downgrade(&worker) });
        }
        let response = worker.invoke_report("status.render", json!({"id":self.item.id}), STATUS_LIMIT);
        worker.stop();
        if !live(&extensions::Library::load(root)?) { return Err("底栏状态授权已撤回".into()); }
        StatusValue::decode(response?.0)
    }
}

struct Lease {
    root: PathBuf,
    target: Target,
    worker: Weak<Worker>,
}

static PAGES: LazyLock<Mutex<Vec<Lease>>> = LazyLock::new(Mutex::default);

pub(super) fn sync(root: &Path, library: &extensions::Library) {
    crate::task_sources::native::sync(root, library);
    if let Ok(mut pages) = PAGES.lock() {
        pages.retain(|lease| {
            let Some(worker) = lease.worker.upgrade() else {
                return false;
            };
            if lease.root != root || lease.target.installed(library).is_some() {
                return true;
            }
            worker.stop();
            false
        });
    }
}

pub(crate) struct InstalledPage {
    root: PathBuf,
    target: Target,
    worker: Arc<Worker>,
    actions: Mutex<Option<BTreeSet<String>>>,
}

// Only explicitly opted-in sources share a Worker. No credentials in this index.
// Idle children are reaped by Worker, and sync() revokes disabled installations.
static CONNECTION_PAGES: Mutex<Vec<(String,Arc<InstalledPage>)>> = Mutex::new(Vec::new());
impl InstalledPage {
    pub(crate) fn for_connection(root:PathBuf, target:&Target, revision:&str)->Result<Arc<Self>> {
        if revision.is_empty() || !target.view.task.as_ref().is_some_and(|s| s.reuse_session) {
            return Self::new(root,target.clone()).map(Arc::new);
        }
        let mut pool=CONNECTION_PAGES.lock().map_err(extensions::err)?;
        pool.retain(|(_,page)| !page.worker.revoked.load(Ordering::Acquire));
        if let Some(i)=pool.iter().position(|(r,p)|r==revision && p.root==root && &p.target==target) {
            let entry=pool.remove(i);
            let result=entry.1.clone();
            pool.push(entry);
            return Ok(result);
        }
        let page=Arc::new(Self::new(root,target.clone())?);
        if pool.len()>=16 {pool.remove(0);}
        pool.push((revision.into(),page.clone()));
        Ok(page)
    }

    pub(crate) fn end_connection(revision:&str) {
        crate::task_sources::native::end_connection(revision);
        if let Ok(mut pool)=CONNECTION_PAGES.lock() {
            pool.retain(|(r,p)| {
                if r!=revision {return true;}
                p.worker.stop();
                false
            });
        }
    }

    pub(crate) fn task_request(&self, method: &str, params: Value) -> Result<Value> {
        if self.target.view.surface != api::ui::Surface::TaskSource
            || !matches!(method, "tasks.list" | "tasks.get" | "tasks.write" | "tasks.image" | "tasks.lookup")
            || method == "tasks.lookup" && !crate::task_sources::shared(&self.target.view)
            || method == "tasks.write" && crate::task_sources::shared(&self.target.view) && params["connection"]["allowWrite"] != true
            || !self.target.active(&self.root)
            || fingerprint(&self.target.snapshot).ok().as_ref() != Some(&self.target.digest)
        {
            return Err("任务来源授权已失效或安装文件已改变".into());
        }
        let result = self.worker.invoke_report(method, params, Duration::from_secs(10))?.0;
        self.target.active(&self.root).then_some(result).ok_or_else(|| "任务来源授权已撤回".into())
    }

    pub(crate) fn new(root: PathBuf, target: Target) -> Result<Self> {
        let library = extensions::Library::load(&root)?;
        let review = target.installed(&library).ok_or("页面授权已撤回")?;
        let package = Package::load(&target.snapshot)?;
        if package.manifest.id != target.plugin
            || !package.manifest.contributes.views.contains(&target.view)
            || fingerprint(&target.snapshot)? != target.digest
        {
            return Err("已审核的 Worker 文件已改变，请从安装来源重新确认".into());
        }
        let storage = review
            .storage
            .as_ref()
            .filter(|id| extensions::valid_id(id))
            .ok_or("Worker 存储未授权")?;
        let worker = Arc::new(Worker::new(
            node_runtime::worker(&root, package.manifest.runtime.as_ref())?,
            package,
            &root.join("worker-data").join(storage),
            review.manifest.capabilities.clone(),
        ));
        {
            let mut pages = PAGES.lock().map_err(extensions::err)?;
            if !target.active(&root) {
                return Err("页面授权已撤回".into());
            }
            pages.retain(|lease| lease.worker.strong_count() > 0);
            pages.push(Lease {
                root: root.clone(),
                target: target.clone(),
                worker: Arc::downgrade(&worker),
            });
        }
        Ok(Self {
            root,
            target,
            worker,
            actions: Mutex::new(None),
        })
    }

    pub(crate) fn render(&self, action: Option<(&Tree, &str)>) -> Result<Tree> {
        if self.target.view.surface != api::ui::Surface::SidebarPage {
            return Err("任务来源不接受页面动作".into());
        }
        let mut approved = self.actions.lock().map_err(extensions::err)?;
        if !self.target.active(&self.root) {
            self.stop();
            return Err("页面授权已撤回".into());
        }
        if fingerprint(&self.target.snapshot).ok().as_ref() != Some(&self.target.digest) {
            self.stop();
            return Err("已审核的 Worker 文件已改变，请从安装来源重新确认".into());
        }
        let view = &self.target.view.id;
        let (method, params) = match action {
            Some((tree, action)) => {
                tree.authorize_action(action)?;
                if !approved
                    .as_ref()
                    .is_some_and(|actions| actions.contains(action))
                {
                    return Err("动作未在当前页面启用".into());
                }
                ("ui.action", json!({"view":view,"action":action}))
            }
            None => ("ui.render", json!({"view":view})),
        };
        *approved = None;
        let (value, _) = self.worker.invoke_report(method, params, VIEW_LIMIT)?;
        if !self.target.active(&self.root) {
            self.stop();
            return Err("页面授权已撤回".into());
        }
        let tree = Tree::response(action.map(|(tree,_)|tree),&value)?;
        *approved = Some(tree.actions.clone());
        Ok(tree)
    }

    pub(crate) fn stop(&self) {
        self.worker.stop();
    }
}

impl Drop for InstalledPage {
    fn drop(&mut self) {
        self.stop();
    }
}
