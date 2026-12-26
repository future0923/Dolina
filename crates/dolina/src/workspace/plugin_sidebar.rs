//! Sidebar rows describe approved pages, never a running provider. Resolve
//! the project and recheck the installation only when opening a row.
use super::*;
use crate::extensions::{self, Library, PluginScope, Scope};

#[derive(Clone)]
enum Source {
    Local(Entry),
    Worker(u64),
    Service(String),
    Linked(String),
}

#[derive(Clone)]
pub(super) struct Row {
    source: Source,
    plugin: String,
    snapshot: PathBuf,
    project: Option<PathBuf>,
    id: String,
    pub title: String,
    pub icon: Lucide,
}

impl Row {
    fn local(entry: Entry) -> Self {
        let icon = match &entry {
            Entry::Native(t) => t.icon,
            _ => Lucide::Grid2x2,
        };
        Self {
            plugin: String::new(),
            snapshot: PathBuf::new(),
            project: None,
            id: entry.view().id.clone(),
            title: entry.view().title.clone(),
            source: Source::Local(entry),
            icon,
        }
    }

    pub fn element_id(&self) -> ElementId {
        match &self.source {
            Source::Local(Entry::Native(t)) => {
                format!("native-sidebar:{}:{}", t.plugin, self.id).into()
            }
            Source::Local(Entry::Preview(index, _)) => ("plugin-sidebar-page", *index).into(),
            _ => format!("plugin-sidebar:{}:{}", self.plugin, self.id).into(),
        }
    }

    pub fn matches(&self, entry: &Entry) -> bool {
        if self.id != entry.view().id {
            return false;
        }
        match (&self.source, entry) {
            (Source::Local(local), _) => local == entry,
            (Source::Worker(epoch), Entry::Installed(t)) => {
                t.plugin == self.plugin && t.snapshot == self.snapshot && t.view_epoch() == *epoch
            }
            (Source::Linked(server), Entry::Linked(t)) => {
                t.plugin == self.plugin && t.snapshot == self.snapshot && t.server == server
            }
            (Source::Service(server), Entry::Service(t)) => {
                t.plugin == self.plugin && t.snapshot == self.snapshot && &t.server == server
            }
            _ => false,
        }
    }

    fn resolve(&self, project: Option<&Path>) -> Option<Entry> {
        let root = extensions::root();
        match &self.source {
            Source::Local(entry) => Some(entry.clone()),
            Source::Worker(_) => pages::available(&root, project)
                .into_iter()
                .map(Entry::Installed)
                .find(|e| self.matches(e)),
            Source::Linked(_) => linked::available(project)
                .into_iter()
                .map(Entry::Linked)
                .find(|e| self.matches(e)),
            Source::Service(_) => extensions::service_ui::available(&root, project)
                .into_iter()
                .map(Entry::Service)
                .find(|e| self.matches(e)),
        }
    }
}

pub(super) fn rows(surface: &Surface) -> Vec<Row> {
    let mut rows: Vec<_> = surface
        .views
        .iter()
        .enumerate()
        .filter(|(index, _)| !surface.revoked.contains(index))
        .map(|(index, view)| Entry::Preview(index, view.clone()))
        .chain(crate::plugins::native::available().map(Entry::Native))
        .map(Row::local)
        .collect();
    if let Ok(lib) = Library::for_display(&extensions::root()) {
        rows.extend(installed(&lib));
    }
    rows
}

fn installed(lib: &Library) -> Vec<Row> {
    let mut rows = Vec::new();
    for p in &lib.plugins {
        if !p.on || (p.desktop.is_some() && crate::plugins::desktop::get(&p.id, &p.dir).is_none()) {
            continue;
        }
        let project = match &p.scope {
            PluginScope::Manual => continue,
            PluginScope::Project { root } => Some(root.clone()),
            PluginScope::All => None,
        };
        let row = |source, id: &str, title: &str, icon, project| Row {
            source,
            plugin: p.id.clone(),
            snapshot: p.dir.clone(),
            project,
            id: id.into(),
            title: title.into(),
            icon,
        };
        if let Some(worker) = p.review() {
            for view in &worker.manifest.contributes.views {
                if view.surface.composer() || worker.approved_views.get(&view.id) != Some(view) {
                    continue;
                }
                let Some(epoch) = worker.view_epochs.get(&view.id) else {
                    continue;
                };
                let icon = if view.surface == dolina_plugin_api::ui::Surface::TaskSource {
                    Lucide::Target
                } else {
                    Lucide::Grid2x2
                };
                rows.push(row(
                    Source::Worker(*epoch),
                    &view.id,
                    &view.title,
                    icon,
                    project.clone(),
                ));
            }
        }
        for server in lib
            .mcp
            .iter()
            .filter(|s| s.on && !s.options.manual && s.owner.as_ref() == Some(&p.id))
        {
            let scope = match &server.scope {
                Scope::Project { root } if project.as_ref().is_some_and(|dir| dir != root) => {
                    continue;
                }
                Scope::Project { root } => Some(root.clone()),
                Scope::All => project.clone(),
            };
            let native = linked::registered(&p.id, &p.dir, &server.name).filter(|item| {
                backend::declaration(p, &server.name).is_some_and(|d| (item.accepts)(&d))
            });
            // Native desktop surfaces carry their own page title and icon.
            // Show them even when a modern plugin uses only the tools/jobs
            // declaration and has no legacy `ui` block.
            if let Some(item) = native {
                rows.push(row(
                    Source::Linked(server.name.clone()),
                    item.page,
                    item.title,
                    crate::assets::plugin_icon_or_default(p.declarations.icon.as_deref()),
                    scope.clone(),
                ));
            }
            if let Some(ui) = p
                .declarations
                .ui
                .as_ref()
                .filter(|ui| ui.provider.server == server.name)
            {
                for view in &ui.views {
                    if native.is_some_and(|item| item.page == view.id) {
                        continue;
                    }
                    rows.push(row(
                        Source::Service(server.name.clone()),
                        &view.id,
                        &view.title,
                        Lucide::Grid2x2,
                        scope.clone(),
                    ));
                }
            }
        }
    }
    rows
}

impl Workspace {
    pub(super) fn open_sidebar_row(
        &mut self,
        row: &Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Source::Local(entry) = &row.source {
            return self.open_plugin_page(entry.clone(), window, cx);
        }
        let dirs = self.project_dirs();
        let project = if let Some(root) = &row.project {
            if !dirs.contains(root) {
                window.push_notification("请先添加此插件已授权的项目", cx);
                return;
            }
            Some(root.clone())
        } else {
            self.plugin_project(cx)
                .or_else(|| {
                    self.plugin_surface
                        .last_project
                        .clone()
                        .filter(|p| dirs.contains(p))
                })
                .or_else(|| dirs.first().cloned())
        };
        if project.is_none() && !matches!(row.source, Source::Worker(_)) {
            window.push_notification("请先从对话侧栏打开一个项目文件夹", cx);
            return;
        }
        if let Some(entry) = row.resolve(project.as_deref()) {
            self.open_page_in(entry, project, window, cx);
        } else {
            window.push_notification("此插件页面已不可用", cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_page_is_listed_without_a_chat_but_only_approved_views_are_shown() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/project-board");
        let mut draft = extensions::catalog::read_plugin(&path).unwrap();
        let root = PathBuf::from("/workspace/only");
        draft.plugin.scope = PluginScope::Project { root: root.clone() };
        let worker = draft.plugin.worker.as_mut().unwrap();
        let view = worker.manifest.contributes.views[0].clone();
        worker.approved_views.insert(view.id.clone(), view.clone());
        worker.view_epochs.insert(view.id.clone(), 1);
        let mut lib = Library::default();
        lib.plugins.push(draft.plugin);
        let rows = installed(&lib);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, view.id);
        assert_eq!(rows[0].project.as_ref(), Some(&root));
        lib.plugins[0].on = false;
        assert!(installed(&lib).is_empty());
        lib.plugins[0].on = true;
        lib.plugins[0].scope = PluginScope::Manual;
        assert!(installed(&lib).is_empty());
        lib.plugins[0].scope = PluginScope::All;
        lib.plugins[0].worker.as_mut().unwrap().approved_views.clear();
        assert!(installed(&lib).is_empty());
    }
}
