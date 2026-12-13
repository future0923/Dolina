use super::{Library, Result, Transport, bridge::Broker};
use crate::plugins::{declarative::CallContext, worker};
use peregrine_plugin_api::ui::{Tree, View};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub plugin: String,
    pub name: String,
    pub server: String,
    pub project: PathBuf,
    pub snapshot: PathBuf,
    pub view: View,
    pub project_context: bool,
}

impl Target {
    pub fn authorized(&self, library: &Library) -> bool {
        library.plugins.iter().any(|p| {
            p.id == self.plugin
                && p.dir == self.snapshot
                && p.active(&self.project, &Default::default())
                && p.declarations.wants(CallContext::Project) == self.project_context
                && p.declarations.ui.as_ref().is_some_and(|ui| {
                    ui.provider.server == self.server && ui.views.contains(&self.view)
                })
        }) && library.mcp.iter().any(|s| {
            s.name == self.server
                && s.owner.as_ref() == Some(&self.plugin)
                && s.on
                && !s.options.manual
                && s.scope.includes(&self.project)
                && matches!(s.transport, Transport::Stdio { .. })
        })
    }
    pub fn active(&self, root: &Path) -> bool {
        Library::load(root).is_ok_and(|lib| self.authorized(&lib))
    }
}

pub(crate) fn available(root: &Path, project: Option<&Path>) -> Vec<Target> {
    let (Ok(lib), Some(project)) = (Library::load(root), project) else {
        return vec![];
    };
    let mut targets = Vec::new();
    for plugin in &lib.plugins {
        let Some(ui) = &plugin.declarations.ui else {
            continue;
        };
        for view in &ui.views {
            let t = Target {
                plugin: plugin.id.clone(),
                name: plugin.name.clone(),
                server: ui.provider.server.clone(),
                project: project.into(),
                snapshot: plugin.dir.clone(),
                view: view.clone(),
                project_context: plugin.declarations.wants(CallContext::Project),
            };
            if t.authorized(&lib) {
                targets.push(t);
            }
        }
    }
    targets
}

pub(crate) struct Page {
    root: PathBuf,
    target: Target,
    instance: String,
    digest: String,
    // Revisions are scoped to a provider instance. A different installation
    // (including a rollback) may return the same revision and action names.
    // Bind dispatch to the exact frame held by the UI without retaining it.
    current: Mutex<Weak<Tree>>,
}

impl Page {
    pub fn new(root: PathBuf, target: Target) -> Result<Self> {
        if !target.active(&root) {
            return Err("插件页面已停用".into());
        }
        let digest = worker::fingerprint(&target.snapshot)?;
        Ok(Self {
            root,
            target,
            instance: agent_core::ConversationId::new_v4().to_string(),
            digest,
            current: Mutex::new(Weak::new()),
        })
    }
    pub fn render(&self, event: Option<(&Tree, &str)>) -> Result<Arc<Tree>> {
        let mut current = self.current.lock().map_err(super::err)?;
        let lib = Library::load(&self.root)?;
        let target = &self.target;
        if !target.authorized(&lib) || worker::fingerprint(&target.snapshot)? != self.digest {
            *current = Weak::new();
            return Err("页面授权或安装内容已变化".into());
        }
        let mut params = json!({"protocol":2,"instanceId":self.instance,"view":target.view.id});
        if let Some((tree, action)) = event {
            tree.authorize_action(action)?;
            if !current
                .upgrade()
                .is_some_and(|last| std::ptr::eq(last.as_ref(), tree))
            {
                return Err("页面动作已过期".into());
            }
            params["action"] = json!(action);
            params["revision"] = json!(tree.revision);
            params["eventId"] = json!(agent_core::ConversationId::new_v4());
        }
        *current = Weak::new();
        let server = lib
            .mcp
            .into_iter()
            .find(|s| s.name == target.server && s.owner.as_ref() == Some(&target.plugin))
            .ok_or("找不到页面服务")?;
        let broker = Broker::new(
            &self.root,
            &target.project,
            Path::new(&self.instance),
            &self.instance,
            vec![server],
            true,
        )
        .host_read();
        let value = broker.page_request(target, params)?;
        if value["instanceId"].as_str() != Some(&self.instance) || !target.active(&self.root) {
            return Err("页面会话已失效".into());
        }
        let tree = Tree::response(event.map(|e| e.0), &value["update"])?;
        if tree.revision == 0 {
            return Err("服务页面缺少版本".into());
        }
        let tree = Arc::new(tree);
        *current = Arc::downgrade(&tree);
        Ok(tree)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::{PluginScope, catalog};

    #[test]
    #[ignore = "requires the built Rust project-lens package, offline"]
    fn installed_rust_page_checks_scope_revision_and_revocation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let project = root.join("demo");
        std::fs::create_dir(&project).unwrap();
        let folder = std::env::var("PEREGRINE_RUST_PAGE_FIXTURE").unwrap();
        let mut draft = catalog::plugin_source(&folder).unwrap();
        assert_eq!(draft.plugin.id, "example.project-lens");
        draft.plugin.scope = PluginScope::Project {
            root: project.clone(),
        };
        catalog::install_plugin(&root, draft).unwrap();
        assert!(available(&root, Some(&root)).is_empty());
        let target = available(&root, Some(&project))
            .pop()
            .expect("no installed page");
        let page = Page::new(root.clone(), target).unwrap();
        let first = page.render(None).unwrap();
        assert_eq!(first.revision, 1);
        assert!(page.render(Some((&first, "not-visible"))).is_err());
        let next = page.render(Some((&first, "close"))).unwrap();
        assert_eq!(next.revision, 2);
        assert!(next.actions.contains("open"));
        assert!(page.render(Some((&first, "close"))).is_err());
        Library::update(&root, |lib| {
            lib.plugins[0].on = false;
            Ok(())
        })
        .unwrap();
        assert!(page.render(Some((&next, "open"))).is_err());
    }
}

#[cfg(test)]
#[path = "service_ui_lifecycle.rs"]
mod lifecycle;
