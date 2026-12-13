use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

use gpui_kit::{TestSupportExt as _, assets::IconName};
use peregrine_plugin_api::ui::{Node, Tone, Tree, View};
use peregrine_plugin_sdk::project::Projects as _;

use super::*;
use crate::extensions::settings::action;
use crate::plugins::worker::{PreviewPage, pages};
#[path = "task_page.rs"]
mod task_page;
#[path = "plugin_progress.rs"]
pub(crate) mod plugin_progress;

#[path = "plugin_backend.rs"]
mod backend;
pub(crate) use backend::accepts_surface;
#[path = "linked_surface.rs"]
mod linked;
pub(crate) use linked::{card_display, conversation_card, install_surfaces, page_reviews, settings_panels, status_indicator};

const PAGE_LIMIT: usize = 3;

enum Status {
    Native(
        gpui_kit::AnyView,
        Arc<crate::plugins::project_read::Access>,
        peregrine_plugin_sdk::Scope,
    ),
    Loading,
    Ready(Arc<Tree>),
    Error,
    Revoked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    Native(crate::plugins::native::Target),
    Service(crate::extensions::service_ui::Target),
    Linked(linked::Target),
    Preview(usize, View),
    Installed(pages::Target),
}
impl Entry {
    fn view(&self) -> &View {
        match self {
            Self::Native(target) => &target.view,
            Self::Service(target)=>&target.view,
            Self::Linked(target) => &target.view,
            Self::Preview(_, view) => view,
            Self::Installed(target) => &target.view,
        }
    }
    fn provider(&self) -> &str {
        match self {
            Self::Native(target) => target.name,
            Self::Service(target)=>&target.name,
            Self::Linked(target) => &target.name,
            Self::Installed(target) => &target.name,
            Self::Preview(_, view) => &view.title,
        }
    }
    fn installed(&self) -> Option<&pages::Target> {
        if let Self::Installed(target) = self {
            Some(target)
        } else {
            None
        }
    }
}

enum Backend {
    Service(crate::extensions::service_ui::Page),
    Preview(PreviewPage),
    Installed(pages::InstalledPage),
}
impl Backend {
    fn new(entry: &Entry) -> Result<Self, String> {
        match entry {
            Entry::Service(target)=>crate::extensions::service_ui::Page::new(crate::extensions::root(),target.clone()).map(Self::Service),
            Entry::Native(_) | Entry::Linked(_) => Err("原生页面由插件直接挂载".into()),
            Entry::Preview(..) => PreviewPage::new().map(Self::Preview),
            Entry::Installed(target) => {
                pages::InstalledPage::new(crate::extensions::root(), target.clone())
                    .map(Self::Installed)
            }
        }
    }
    fn stop(&self) {
        match self {
            Self::Service(_) => (),
            Self::Preview(worker) => worker.stop(),
            Self::Installed(worker) => worker.stop(),
        }
    }
    fn render(&self, entry: &Entry, action: Option<(&Tree, &str)>) -> Result<Arc<Tree>, String> {
        match self {
            Self::Preview(worker) => worker.render(&entry.view().id, action.map(|(_, id)| id)).map(Arc::new),
            Self::Service(page) => page.render(action),
            Self::Installed(worker) => worker.render(action).map(Arc::new),
        }
    }
}

#[derive(Default)]
struct PageSlot {
    canceled: bool,
    backend: Option<Arc<Backend>>,
}

struct OpenPage {
    origin_project: Option<PathBuf>,
    entry: Entry,
    generation: u64,
    status: Status,
    slot: Arc<Mutex<PageSlot>>,
    busy: bool,
    project: Option<PathBuf>,
    tasks: Option<task_page::Page>,
    width: Rc<Cell<f32>>,
}
impl Drop for OpenPage {
    fn drop(&mut self) {
        self.stop();
    }
}
impl OpenPage {
    fn stop(&self) {
        if let Ok(mut slot) = self.slot.lock() {
            slot.canceled = true;
            if let Some(worker) = slot.backend.take() {
                worker.stop();
            }
        }
    }
}

pub(super) struct Surface {
    views: Vec<View>,
    focus: FocusHandle,
    folded: bool,
    expanded: bool,
    generation: u64,
    open: Option<OpenPage>,
    resume: Option<(Entry, Option<PathBuf>)>,
    revoked: BTreeSet<usize>,
}

impl Surface {
    pub(super) fn new(cx: &mut Context<Workspace>) -> Self {
        Self {
            views: if preview_enabled() {
                PreviewPage::views()
            } else {
                vec![]
            },
            focus: cx.focus_handle(),
            folded: false,
            expanded: false,
            generation: 0,
            open: None,
            resume: None,
            revoked: BTreeSet::new(),
        }
    }
    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }
    pub(super) fn close(&mut self) {
        self.open = None;
        self.resume = None;
    }
    fn active(&self, entry: &Entry) -> bool {
        match entry {
            Entry::Service(target)=>target.active(&crate::extensions::root()),
            Entry::Native(target) => target.page().is_some(),
            Entry::Linked(target) => target.active(),
            Entry::Preview(index, view) => {
                self.views.get(*index) == Some(view) && !self.revoked.contains(index)
            }
            Entry::Installed(target) => target.active(&crate::extensions::root()),
        }
    }
}
fn preview_enabled() -> bool {
    cfg!(feature = "ui-test")
        && std::env::var_os("PEREGRINE_PLUGIN_UI_PREVIEW").is_some_and(|value| value == "1")
}

impl Workspace {
    pub(crate) fn plugin_project(&self, cx: &App) -> Option<PathBuf> {
        let session = self.focused_session(cx)?;
        self.plugin_project_for(session.read(cx).project())
    }

    pub(crate) fn plugin_project_for(&self, session_project: &Path) -> Option<PathBuf> {
        let path = self.project_key(session_project);
        self.project_dirs()
            .contains(&path)
            .then(|| crate::extensions::canonical(&path))
    }

    pub(super) fn close_plugin_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.plugin_surface.is_open() {
            return;
        }
        self.plugin_surface.close();
        self.focus_pane(self.focused, true, window, cx);
        cx.notify();
    }

    fn open_plugin_page(&mut self, entry: Entry, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.plugin_project(cx);
        if !self.plugin_surface.active(&entry)
            || matches!(&entry,Entry::Service(target) if Some(&target.project)!=project.as_ref())
            || matches!(&entry, Entry::Linked(target) if Some(&target.project) != project.as_ref())
            || entry
                .installed()
                .is_some_and(|target| !target.belongs_to(project.as_deref()))
        {
            return;
        }
        self.leave_pages();
        self.sidebar_peek = false;
        self.close_project_card(cx);
        self.project_menu_open = None;
        self.enter_plugin_page(entry, project, false, window, cx);
    }

    pub(crate) fn open_worker_status_page(&mut self, target: pages::Target, window: &mut Window, cx: &mut Context<Self>) {
        self.open_plugin_page(Entry::Installed(target), window, cx);
    }

    pub(crate) fn open_task_connection(&mut self, target: pages::Target, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.plugin_project(cx);
        let source = pages::available(&crate::extensions::root(), project.as_deref()).into_iter()
            .find(|source| source.plugin == target.plugin && source.view.id == target.view.id);
        if let Some(source) = source {
            self.leave_pages();
            self.enter_plugin_page(Entry::Installed(source), project, true, window, cx);
        }
    }

    pub(crate) fn open_attached_task(&mut self, link: &crate::task_sources::Link, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let project = self.plugin_project(cx);
        let Some(target) = pages::available(&crate::extensions::root(), project.as_deref()).into_iter().find(|source|
            source.plugin == link.plugin && source.view.id == link.source && crate::task_sources::shared(&source.view)
                && crate::task_sources::config(source, project.as_deref().unwrap_or(Path::new(""))).is_some_and(|config| config.revision == link.revision)) else { return false; };
        self.open_plugin_page(Entry::Installed(target), window, cx);
        self.show_attached_task(link, window, cx);
        true
    }

    fn native_project(&self, root: Option<&Path>) -> Option<peregrine_gpui::Project> {
        let root = root?;
        let project = store::owning_project(&self.projects, root)?;
        Some(peregrine_gpui::Project {
            name: project.name(),
            root: root.to_path_buf(),
            extra_dirs: project.config.extra_dirs.clone(),
        })
    }

    fn enter_plugin_page(
        &mut self,
        entry: Entry,
        project: Option<PathBuf>,
        configure: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.enter_plugin_route(entry, project, configure, serde_json::Value::Null, window, cx);
    }

    fn enter_plugin_route(
        &mut self,
        entry: Entry,
        project: Option<PathBuf>,
        configure: bool,
        route: serde_json::Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let origin_project = self.plugin_project(cx);
        let active = self.plugin_surface.active(&entry) && match &entry {
            Entry::Linked(t) => Some(&t.project) == project.as_ref() && self.project_dirs().contains(&t.project),
            _ => project == origin_project,
        };
        self.plugin_surface.generation += 1;
        let generation = self.plugin_surface.generation;
        let installed = entry.installed().is_some() || matches!(entry,Entry::Service(_));
        let tasks = entry.installed().filter(|target| active && target.view.surface == peregrine_plugin_api::ui::Surface::TaskSource)
            .map(|target| task_page::Page::new(target, project.as_deref(), window, cx));
        let width = Rc::new(Cell::new(0.));
        let linked = matches!(entry, Entry::Linked(_));
        let task_page = tasks.is_some();
        let native = matches!(entry, Entry::Native(_));
        let status = if !active {
            Status::Revoked
        } else if native || linked {
            let (plugin, scope) = match &entry {
                Entry::Native(target) => (target.plugin, peregrine_plugin_sdk::Scope::child(&target.lifetime)),
                Entry::Linked(target) => (target.plugin, peregrine_plugin_sdk::Scope::default()),
                _ => unreachable!(),
            };
            let project = self.native_project(project.as_deref());
            let reads = crate::plugins::project_read::Access::new(
                plugin, project.clone(), scope.lifetime(),
            );
            let host = peregrine_gpui::Host {
                menu: Self::plugin_menu(cx, scope.lifetime()),
                projects: reads.clone(),
                git: reads.clone(),
                storage: peregrine_plugin_sdk::storage::Storage::new(reads.clone()),
                references: peregrine_plugin_sdk::references::References::new(reads.clone()),
                lifetime: scope.lifetime(),
                project,
                palette: || peregrine_gpui::Palette {
                    text: color(theme::TEXT),
                    muted: color(theme::MUTED),
                    line: color(theme::LINE),
                    surface: color(theme::LANE),
                    hover: color(theme::HOVER),
                    accent_text: color(theme::ACCENT_TEXT),
                },
            };
            let view = match &entry {
                Entry::Native(target) => {
                    let Some(page) = target.page_for_mount() else { return };
                    (page.mount)(host, window, cx)
                }
                Entry::Linked(target) => {
                    let Some(view) = target.mount(self, host, route, width.clone(), window, cx) else { return };
                    view
                }
                _ => unreachable!(),
            };
            Status::Native(view, reads, scope)
        } else {
            Status::Loading
        };
        self.plugin_surface.open = Some(OpenPage {
            origin_project,
            entry,
            project,
            generation,
            busy: false,
            tasks,
            width,
            slot: Arc::new(Mutex::new(PageSlot::default())),
            status,
        });
        window.focus(&self.plugin_surface.focus, cx);
        if native {
            cx.notify();
            return;
        }
        if linked { cx.notify(); }
        else if active && task_page {
            if configure { self.edit_task_connection(window, cx); }
            else { self.refresh_task_page(window, cx); }
        } else if active {
            self.plugin_page_request(None, window, cx);
        } else {
            cx.notify();
        }
        if !active || (!installed && !linked) {
            return;
        }
        let lifetime = self.plugin_surface.open.as_ref().unwrap().slot.clone();
        let mut revision = crate::extensions::library_change();
        cx.spawn_in(window, async move |workspace, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(180))
                    .await;
                let next = workspace
                    .update_in(cx, |workspace, window, cx| {
                        let Some(page) = workspace.plugin_surface.open.as_ref()
                            .filter(|page| Arc::ptr_eq(&page.slot, &lifetime)) else { return false };
                        let valid = !matches!(page.status, Status::Revoked);
                        let current = crate::extensions::library_change();
                        // A frame may already have invalidated the old snapshot.
                        if revision != current && workspace.reload_plugin_snapshot(window, cx) {
                            return false;
                        }
                        if valid {
                            if revision != current {
                                workspace.recheck_plugin_page(cx);
                                revision = current;
                            }
                            if !linked { workspace.maybe_refresh_task_page(window, cx); }
                        }
                        valid
                    })
                    .is_ok_and(|state| state);
                if !next {
                    break;
                }
            }
        })
        .detach();
    }

    fn manage_plugin_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let saved = self
            .plugin_surface
            .open
            .as_ref()
            .map(|page| (page.entry.clone(), page.project.clone()));
        if let Some((Entry::Installed(target), _)) = &saved {
            crate::extensions::settings::show_page_permissions(self, &target.plugin, window, cx);
            self.plugin_surface.resume = saved;
        } else {
            self.show_settings(SettingsTab::Plugins, window, cx);
        }
    }

    pub(super) fn resume_plugin_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((entry, project)) = self.plugin_surface.resume.take() else {
            return false;
        };
        let entry = Self::replacement_page(&entry, project.as_deref()).unwrap_or(entry);
        self.enter_plugin_page(entry, project, false, window, cx);
        true
    }

    // Resolve again on return from permission settings as well as on a live
    // upgrade. Only an approved entry for this project and source may replace it.
    fn replacement_page(entry: &Entry, project: Option<&Path>) -> Option<Entry> {
        let root = crate::extensions::root();
        match entry {
            Entry::Installed(old) => pages::available(&root, project).into_iter()
                .find(|t| t.plugin == old.plugin && t.view.id == old.view.id
                    && t.view.surface == old.view.surface && t.snapshot != old.snapshot)
                .map(Entry::Installed),
            Entry::Linked(old) => linked::available(project).into_iter()
                .find(|t| t.plugin == old.plugin && t.server == old.server && t.snapshot != old.snapshot)
                .map(Entry::Linked),
            Entry::Service(old) => crate::extensions::service_ui::available(&root, project).into_iter()
                .find(|t| t.plugin == old.plugin && t.view.id == old.view.id && t.snapshot != old.snapshot)
                .map(Entry::Service),
            _ => None,
        }
    }

    fn reload_plugin_snapshot(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(page) = self.plugin_surface.open.as_ref() else { return false };
        if page.origin_project != self.plugin_project(cx) { return false }
        let Some(entry) = Self::replacement_page(&page.entry, page.project.as_deref()) else { return false };
        // Remount task pages too, discarding the old form, list, connection
        // state and generation before any new request is issued.
        self.enter_plugin_page(entry, page.project.clone(), false, window, cx);
        true
    }

    pub(super) fn recheck_plugin_page(&mut self, cx: &mut Context<Self>) {
        if self.plugin_surface.open.as_ref().is_some_and(|page| {
            !matches!(page.status, Status::Revoked)
                && (!self.plugin_surface.active(&page.entry)
                    || page.origin_project != self.plugin_project(cx)
                    || matches!(&page.status, Status::Native(_, old, scope) if !scope.is_current() || old.current() != self.native_project(page.project.as_deref()).as_ref())
                    || matches!(&page.entry, Entry::Linked(t) if page.project != page.origin_project && !self.project_dirs().contains(&t.project)))
        }) {
            self.revoke_plugin_page(cx);
        }
    }

    fn plugin_page_request(
        &mut self,
        action: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recheck_plugin_page(cx);
        let Some(page) = self.plugin_surface.open.as_mut() else {
            return;
        };
        if page.busy || matches!(page.status, Status::Revoked | Status::Native(..)) {
            return;
        }
        let tree = if let Some(action) = &action {
            let Status::Ready(tree) = &page.status else {
                return;
            };
            if tree.authorize_action(action).is_err() {
                return;
            }
            Some(tree.clone())
        } else {
            page.status = Status::Loading;
            None
        };
        page.busy = true;
        self.plugin_surface.generation += 1;
        page.generation = self.plugin_surface.generation;
        let generation = page.generation;
        let (entry, slot) = (page.entry.clone(), page.slot.clone());
        cx.notify();
        cx.spawn_in(window, async move |workspace, cx| {
            let result = cx
                .background_spawn(async move {
                    let existing = slot.lock().map_err(crate::extensions::err)?.backend.clone();
                    let backend = match existing {
                        Some(backend) => backend,
                        None => {
                            let backend = Arc::new(Backend::new(&entry)?);
                            let mut slot = slot.lock().map_err(crate::extensions::err)?;
                            if slot.canceled {
                                return Err("页面已关闭".into());
                            }
                            slot.backend = Some(backend.clone());
                            backend
                        }
                    };
                    backend.render(&entry, tree.as_deref().zip(action.as_deref()))
                })
                .await;
            let _ = workspace.update_in(cx, |workspace, window, cx| {
                workspace.recheck_plugin_page(cx);
                let Some(page) = workspace.plugin_surface.open.as_mut().filter(|page| {
                    page.generation == generation && !matches!(page.status, Status::Revoked)
                }) else {
                    return;
                };
                page.busy = false;
                match result {
                    Ok(tree) => page.status = Status::Ready(tree),
                    Err(error) => {
                        log::warn!("plugin page error: {error}");
                        if let Ok(mut slot) = page.slot.lock()
                            && let Some(backend) = slot.backend.take()
                        {
                            backend.stop();
                        }
                        page.status = Status::Error;
                        window.focus(&workspace.plugin_surface.focus, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn revoke_plugin_page(&mut self, cx: &mut Context<Self>) {
        if let Some(page) = self.plugin_surface.open.as_mut() {
            if let Entry::Preview(index, _) = page.entry {
                self.plugin_surface.revoked.insert(index);
            }
            self.plugin_surface.generation += 1;
            page.generation = self.plugin_surface.generation;
            page.stop();
            page.tasks = None;
            page.busy = false;
            page.status = Status::Revoked;
            cx.notify();
        }
    }

    pub(super) fn plugin_sidebar(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let surface = &self.plugin_surface;
        let selected = surface
            .open
            .as_ref()
            .and_then(|page| (!matches!(page.status, Status::Revoked)).then_some(&page.entry));
        let open = !surface.folded;
        let project = self.plugin_project(cx);
        let linked_pages = linked::available(project.as_deref());
        let services = crate::extensions::service_ui::available(&crate::extensions::root(), project.as_deref());
        let available = surface
            .views
            .iter()
            .enumerate()
            .filter(|(index, _)| !surface.revoked.contains(index))
            .map(|(index, view)| Entry::Preview(index, view.clone()))
            .chain(crate::plugins::native::available().map(Entry::Native))
            .chain(
                pages::available(&crate::extensions::root(), project.as_deref())
                    .into_iter()
                    .map(Entry::Installed),
            )
            .chain(services.into_iter().filter(|service| !linked_pages.iter().any(|page|
                page.plugin == service.plugin && page.server == service.server && page.view.id == service.view.id
            )).map(Entry::Service))
            .chain(linked_pages.iter().cloned().map(Entry::Linked))
            .collect::<Vec<_>>();
        let total = available.len();
        if total == 0 {
            return None;
        }
        let active =
            selected.and_then(|selected| available.iter().position(|entry| entry == selected));
        let mut visible = visible_pages(total, surface.expanded, active)
            .into_iter()
            .collect::<Vec<_>>();
        if !open {
            visible.clear();
        }
        let focus = window
            .use_keyed_state("plugin-sidebar-header-focus", cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        let header = h_flex()
            .id("plugin-sidebar-fold")
            .test_support()
            .track_focus(&focus)
            .tab_index(0)
            .role(Role::Button)
            .aria_label("插件")
            .aria_expanded(open)
            .pt(px(16.))
            .pb(px(6.))
            .px(px(10.))
            .gap(px(4.))
            .text_size(px(12.5))
            .text_color(color(theme::MUTED))
            .cursor_pointer()
            .hover(|row| row.text_color(color(theme::TEXT)))
            .focus_visible(|row| row.text_color(color(theme::ACCENT_TEXT)))
            .child("插件")
            .child(
                Icon::new(if open {
                    Lucide::ChevronDown
                } else {
                    Lucide::ChevronRight
                })
                .size(px(11.)),
            )
            .child(div().flex_1())
            .when(total > 1, |row| {
                row.child(
                    div()
                        .text_color(color(theme::FAINT))
                        .child(total.to_string()),
                )
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.plugin_surface.folded = !this.plugin_surface.folded;
                window.focus(&focus, cx);
                cx.notify();
            }))
            .on_key_down(cx.listener(|this, event: &gpui_kit::KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    this.plugin_surface.folded = !this.plugin_surface.folded;
                    cx.notify();
                }
            }));
        let hidden = total - visible.len();
        Some(
            v_flex()
                .child(header)
                .children(visible.into_iter().map(|index| {
                    let entry = available[index].clone();
                    let keyboard = entry.clone();
                    let view = entry.view();
                    let selected = selected == Some(&entry);
                    let id = match &entry {
                        Entry::Native(target) => ElementId::from(format!("native-sidebar:{}:{}", target.plugin, view.id)),
                        Entry::Linked(target) => ElementId::from(format!("plugin-sidebar:{}:{}", target.plugin, view.id)),
                        Entry::Service(target)=>ElementId::from(format!("plugin-sidebar:{}:{}",target.plugin,view.id)),
                        Entry::Installed(target) => {
                            ElementId::from(format!("plugin-sidebar:{}:{}", target.plugin, view.id))
                        }
                        Entry::Preview(index, _) => {
                            ElementId::from(("plugin-sidebar-page", *index))
                        }
                    };
                    h_flex()
                        .id(id)
                        .test_support()
                        .role(Role::Button)
                        .aria_label(view.title.clone())
                        .aria_selected(selected)
                        .tab_index(0)
                        .h(px(34.))
                        .px(px(10.))
                        .gap(px(10.))
                        .rounded(px(9.))
                        .text_size(px(14.))
                        .cursor_pointer()
                        .text_color(color(theme::TEXT_2))
                        .when(selected, |row| {
                            row.bg(color(theme::RAISED_2))
                                .text_color(color(theme::TEXT))
                        })
                        .hover(|row| row.bg(color(theme::HOVER)))
                        .focus_visible(|row| row.bg(color(theme::HOVER)))
                        .child(
                            Icon::new(match &entry {
                                Entry::Native(target) => target.icon,
                                Entry::Linked(target) => target.icon,
                                _ if view.surface == peregrine_plugin_api::ui::Surface::TaskSource => Lucide::Target,
                                _ => Lucide::Grid2x2,
                            }).size(px(15.)),
                        )
                        .child(div().truncate().child(view.title.clone()))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_plugin_page(entry.clone(), window, cx)
                        }))
                        .on_key_down(cx.listener(
                            move |this, event: &gpui_kit::KeyDownEvent, window, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                    cx.stop_propagation();
                                    this.open_plugin_page(keyboard.clone(), window, cx);
                                }
                            },
                        ))
                }))
                .when(open && hidden > 0, |group| {
                    group.child(
                        h_flex()
                            .id("plugin-sidebar-more")
                            .test_support()
                            .role(Role::Button)
                            .tab_index(0)
                            .h(px(30.))
                            .pl(px(36.))
                            .rounded(px(9.))
                            .text_size(px(13.))
                            .text_color(color(theme::MUTED))
                            .cursor_pointer()
                            .hover(|row| row.bg(color(theme::HOVER)))
                            .focus_visible(|row| row.bg(color(theme::HOVER)))
                            .child(format!("展开其余 {hidden} 个"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.plugin_surface.expanded = true;
                                cx.notify();
                            }))
                            .on_key_down(cx.listener(
                                |this, event: &gpui_kit::KeyDownEvent, _, cx| {
                                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                        cx.stop_propagation();
                                        this.plugin_surface.expanded = true;
                                        cx.notify();
                                    }
                                },
                            )),
                    )
                })
                .into_any_element(),
        )
    }

    pub(super) fn render_plugin_page(&self, width: f32, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(page) = &self.plugin_surface.open else {
            return div().into_any_element();
        };
        let view = page.entry.view();
        page.width.set(width);
        if let Some(tasks) = &page.tasks {
            return self.render_task_page(page, tasks, width, window, cx);
        }
        let installed = page.entry.installed().is_some() || matches!(page.entry, Entry::Service(_) | Entry::Linked(_));
        let body = match &page.status {
            Status::Native(view, ..) => {
                // The plugin owns the whole content area, including its scrolling and layout.
                return div()
                    .id("native-plugin-page")
                    .test_support()
                    .key_context("PeregrinePluginPage")
                    .track_focus(&self.plugin_surface.focus)
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .on_action(cx.listener(|this, _: &CloseSettings, window, cx| {
                        this.close_plugin_page(window, cx)
                    }))
                    .child(view.clone())
                    .into_any_element();
            }
            Status::Ready(tree) => draw_node(&tree.root, page.generation, page.busy, cx),
            Status::Loading => panel_message(
                IconName::RefreshCw,
                "正在加载插件页面…",
                "其他对话可以照常使用。",
                None,
            ),
            Status::Error => panel_message(
                IconName::TriangleAlert,
                "这个插件页面出错了",
                "没有收到可显示的内容。可重试这个页面，不会影响其他插件或对话。",
                Some(page_button(None, page.generation, "重试".into(), false, cx)),
            ),
            Status::Revoked => panel_message(
                IconName::Lock,
                "此插件页面已不可用",
                if installed {
                    "这个入口已关闭，或不再对当前项目生效。页面内容和操作已收回，已存数据不受影响。"
                } else {
                    "此项目已不再授权该插件。已撤回页面内容和操作，不影响你的对话。"
                },
                Some(
                    action(
                        "plugin-page-manage",
                        Some(IconName::Settings),
                        "管理插件",
                        false,
                    )
                    .on_click(
                        cx.listener(|this, _, window, cx| this.manage_plugin_page(window, cx)),
                    )
                    .on_key_down(
                        cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                cx.stop_propagation();
                                this.manage_plugin_page(window, cx);
                            }
                        }),
                    )
                    .into_any_element(),
                ),
            ),
        };
        let provider = page.entry.provider();
        let project = if installed || matches!(page.entry, Entry::Native(_)) {
            page.project
                .as_ref()
                .map_or_else(|| "所有项目".into(), |path| self.project_title(path))
        } else {
            "样例项目".into()
        };
        let pad = if window.viewport_size().width < px(760.) {
            20.
        } else {
            40.
        };
        div()
            .id("native-plugin-page")
            .test_support()
            .key_context("PeregrinePluginPage")
            .track_focus(&self.plugin_surface.focus)
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .on_action(
                cx.listener(|this, _: &CloseSettings, window, cx| {
                    this.close_plugin_page(window, cx)
                }),
            )
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(if matches!(page.entry, Entry::Service(_) | Entry::Linked(_)){1180.}else{780.}))
                    .mx_auto()
                    .px(px(pad))
                    .pt(px(60.))
                    .pb(px(64.))
                    .gap(px(25.))
                    .child(
                        h_flex()
                            .items_start()
                            .gap(px(12.))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(5.))
                                    .child(detail(format!("插件页面 · 由{provider}提供")))
                                    .child(
                                        div()
                                            .text_size(px(22.))
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .child(view.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .text_color(color(theme::MUTED))
                                            .child(format!("{project} · 页面由 Peregrine 绘制")),
                                    ),
                            )
                            .when(
                                installed && !matches!(page.status, Status::Revoked),
                                |row| {
                                    row.child(
                                        action(
                                            "plugin-page-permissions",
                                            Some(IconName::Settings),
                                            "页面权限",
                                            false,
                                        )
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.manage_plugin_page(window, cx)
                                        }))
                                        .on_key_down(cx.listener(
                                            |this, event: &gpui_kit::KeyDownEvent, window, cx| {
                                                if matches!(
                                                    event.keystroke.key.as_str(),
                                                    "enter" | "space"
                                                ) {
                                                    cx.stop_propagation();
                                                    this.manage_plugin_page(window, cx);
                                                }
                                            },
                                        )),
                                    )
                                },
                            ),
                    )
                    .child(body),
            )
            .into_any_element()
    }
}

fn visible_pages(total: usize, expanded: bool, selected: Option<usize>) -> Vec<usize> {
    if expanded || total <= PAGE_LIMIT {
        return (0..total).collect();
    }
    if let Some(selected) = selected.filter(|selected| *selected >= PAGE_LIMIT && *selected < total)
    {
        return (0..PAGE_LIMIT - 1).chain([selected]).collect();
    }
    (0..PAGE_LIMIT).collect()
}

fn detail(text: impl Into<SharedString>) -> gpui_kit::Div {
    div()
        .min_w_0()
        .text_size(px(12.))
        .text_color(color(theme::MUTED))
        .child(text.into())
}

fn panel_message(
    icon: IconName,
    title: &str,
    message: &str,
    end: Option<AnyElement>,
) -> AnyElement {
    h_flex()
        .p(px(14.))
        .gap(px(10.))
        .rounded(px(10.))
        .border_1()
        .border_color(color(theme::LINE))
        .child(
            Icon::new(icon)
                .size(px(16.))
                .text_color(color(theme::MUTED)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(4.))
                .child(div().text_size(px(14.)).child(title.to_owned()))
                .child(detail(message.to_owned())),
        )
        .children(end)
        .into_any_element()
}

fn page_button(
    id: Option<String>,
    generation: u64,
    label: String,
    disabled: bool,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let pointer = id.clone();
    let trigger = move |this: &mut Workspace,
                        id: Option<&str>,
                        window: &mut Window,
                        cx: &mut Context<Workspace>| {
        if disabled {
            return;
        }
        let Some(page) = this
            .plugin_surface
            .open
            .as_ref()
            .filter(|page| page.generation == generation)
        else {
            return;
        };
        if let Some(id) = id {
            this.plugin_page_request(Some(id.into()), window, cx);
        } else if matches!(page.status, Status::Error) {
            this.plugin_page_request(None, window, cx);
        }
    };
    action(
        id.as_ref().map_or("plugin-page-retry".into(), |id| {
            format!("plugin-page-action-{id}")
        }),
        (id.as_deref() == Some("refresh")).then_some(IconName::RefreshCw),
        label,
        false,
    )
    .when(disabled, |button| button.opacity(0.45).tab_stop(false))
    .on_click(cx.listener(move |this, _, window, cx| trigger(this, pointer.as_deref(), window, cx)))
    .on_key_down(
        cx.listener(move |this, event: &gpui_kit::KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                trigger(this, id.as_deref(), window, cx);
            }
        }),
    )
    .into_any_element()
}

fn draw_node(node: &Node, generation: u64, busy: bool, cx: &mut Context<Workspace>) -> AnyElement {
    draw_component(node, &mut |text, id, disabled| {
        page_button(Some(id.into()), generation, text.into(), disabled || busy, cx)
    })
}

pub(crate) fn draw_component(node: &Node, button: &mut impl FnMut(&str, &str, bool) -> AnyElement) -> AnyElement {
    use crate::model_settings::{State as Pill, status};
    match node {
        Node::Split { left,right,basis,below } => h_flex().w_full().min_w_0().items_start().flex_wrap().gap(px(16.))
            .child(div().min_w_0().flex_grow(1.).flex_basis(px(*basis as f32)).child(draw_component(left,button)))
            .child(div().min_w_0().flex_grow(2.).flex_basis(px((*below-*basis-16) as f32)).child(draw_component(right,button))).into_any_element(),
        Node::Outline { children } => v_flex().w_full().min_w_0().py(px(4.)).rounded(px(12.))
            .border_1().border_color(color(theme::LINE)).bg(color(theme::RAISED))
            .children(children.iter().map(|n|draw_component(n,button))).into_any_element(),
        Node::Branch { title,action,expanded,children } => v_flex().min_w_0().px(px(10.)).py(px(4.))
            .child(h_flex().gap(px(6.)).child(Icon::new(if *expanded{Lucide::ChevronDown}else{Lucide::ChevronRight})
                .size(px(12.)).text_color(color(theme::MUTED))).child(button(title,action,false)))
            .when(*expanded,|col|col.child(v_flex().gap(px(8.)).ml(px(6.)).pl(px(14.)).py(px(7.))
                .border_l_1().border_color(color(theme::LINE)).children(children.iter().map(|n|draw_component(n,button)))))
            .into_any_element(),
        Node::Meter{label,value,detail:hint}=>v_flex().min_w_0().gap(px(6.)).child(detail(label.clone()))
            .child(div().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).child(value.clone()))
            .when_some(hint.clone(),|col,hint|col.child(detail(hint))).into_any_element(),
        Node::Panel { children } => v_flex().w_full().min_w_0().gap(px(12.)).p(px(16.))
            .border_1().border_color(color(theme::LINE)).rounded(px(12.)).bg(color(theme::RAISED))
            .children(children.iter().map(|n|draw_component(n,button))).into_any_element(),
        Node::Columns { basis, children } => h_flex().w_full().min_w_0().items_start().flex_wrap().gap(px(12.))
            .children(children.iter().map(|n|div().min_w_0().flex_grow(1.).flex_basis(px(*basis as f32)).child(draw_component(n,button)))).into_any_element(),
        Node::Tabs { selected, items } => h_flex().gap(px(6.)).flex_wrap().border_b_1().border_color(color(theme::LINE))
            .children(items.iter().map(|n|match n {
                Node::Button{action,text,..} if action==selected=>div().px(px(10.)).py(px(7.)).text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM).border_b_2().border_color(color(theme::ACCENT)).child(text.clone()).into_any_element(),
                _=>draw_component(n,button),
            })).into_any_element(),
        Node::Table { headers, rows } => v_flex().min_w_0().w_full()
            .child(h_flex().w_full().py(px(8.)).gap(px(8.)).children(headers.iter().map(|header|
                div().flex_1().min_w_0().text_size(px(12.)).text_color(color(theme::MUTED)).child(header.clone()))))
            .children(rows.iter().map(|cells|h_flex().min_w_0().w_full().gap(px(8.)).py(px(9.))
                .border_t_1().border_color(color(theme::LINE_SOFT)).children(cells.iter().map(|n|
                    div().flex_1().min_w_0().child(draw_component(n,button)))))).into_any_element(),
        Node::Stack { children } => v_flex()
            .gap(px(16.))
            .children(
                children
                    .iter()
                    .map(|node| draw_component(node, button)),
            )
            .into_any_element(),
        Node::Row { children } => h_flex()
            .flex_wrap()
            .gap(px(8.))
            .children(children.iter().enumerate().map(|(index, node)| {
                let content = draw_component(node, button);
                div()
                    .when(
                        index == 0
                            && matches!(
                                node,
                                Node::Badge {
                                    tone: Tone::Neutral,
                                    ..
                                }
                            ),
                        |row| row.flex_1(),
                    )
                    .child(content)
            }))
            .into_any_element(),
        Node::Progress { id, value, max, label } => plugin_progress::Progress {
            id: id.clone(), target: value.map(|n| n as f32 / *max as f32), label: label.clone(),
        }.into_any_element(),
        Node::Heading { text } => div()
            .text_size(px(16.))
            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
            .child(text.clone())
            .into_any_element(),
        Node::Text { text } => detail(text.clone()).into_any_element(),
        Node::Quote { text } => div().px(px(12.)).py(px(8.)).rounded(px(8.)).bg(color(theme::RAISED))
            .text_size(px(13.)).text_color(color(theme::TEXT_2)).child(text.clone()).into_any_element(),
        Node::Badge { text, tone } => match tone {
            Tone::Neutral => div()
                .text_size(px(13.))
                .child(text.clone())
                .into_any_element(),
            other => status(
                text.clone(),
                match other {
                    Tone::Success => Pill::Ok,
                    Tone::Warning | Tone::Danger => Pill::Warn,
                    Tone::Neutral => Pill::Off,
                },
            )
            .into_any_element(),
        },
        Node::Button {
            text,
            action,
            disabled,
        } => button(text, action, *disabled),
        Node::List { items } => v_flex()
            .rounded(px(12.))
            .border_1()
            .border_color(color(theme::LINE))
            .overflow_hidden()
            .children(items.iter().enumerate().map(|(index, row)| {
                div()
                    .when(index > 0, |row| {
                        row.border_t_1().border_color(color(theme::LINE))
                    })
                    .child(draw_component(row, button))
            }))
            .into_any_element(),
        Node::ListItem {
            title,
            detail: info,
            badge,
        } => h_flex()
            .gap(px(8.))
            .p(px(15.))
            .min_h(px(66.))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(title.clone()),
                    )
                    .when_some(info.clone(), |row, text| row.child(detail(text))),
            )
            .when_some(badge.clone(), |row, badge| {
                let tone = match badge.as_str() {
                    "已完成" | "通过" => Pill::Ok,
                    "进行中" | "失败" => Pill::Warn,
                    _ => Pill::Off,
                };
                row.child(status(badge, tone))
            })
            .into_any_element(),
        Node::KeyValue { label, value } => detail(format!("{label} · {value}")).into_any_element(),
        Node::EmptyState {
            title,
            detail: info,
        } => panel_message(
            IconName::FileText,
            title,
            info.as_deref().unwrap_or(""),
            None,
        ),
        Node::Callout { text, tone } => h_flex()
            .min_h(px(44.))
            .px(px(14.))
            .py(px(9.))
            .gap(px(10.))
            .rounded(px(10.))
            .border_1()
            .border_color(color(theme::LINE))
            .child(
                Icon::new(if *tone == Tone::Neutral {
                    IconName::FileText
                } else {
                    IconName::TriangleAlert
                })
                .size(px(14.)),
            )
            .child(div().text_size(px(12.5)).child(text.clone()))
            .into_any_element(),
        Node::Unsupported { component } => {
            detail(format!("暂不支持的组件：{component}")).into_any_element()
        }
    }
}

#[cfg(all(test, feature = "ui-test"))]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, VisualTestContext, test::TestWindowExt as _};

    #[test]
    fn sidebar_caps_initial_pages_and_keeps_selection() {
        assert_eq!(visible_pages(5, false, Some(0)), [0, 1, 2]);
        assert_eq!(visible_pages(5, false, Some(4)), [0, 1, 4]);
        assert_eq!(visible_pages(5, true, Some(4)), [0, 1, 2, 3, 4]);
    }

    #[gpui_kit::test]
    #[ignore = "requires a fresh pg-task-upgrade-* PEREGRINE_DATA_DIR; offline"]
    fn task_upgrade_remounts_only_an_approved_replacement(cx: &mut TestAppContext) {
        use crate::extensions::{self, Library, catalog};

        let root = extensions::root();
        assert!(root.file_name().unwrap().to_string_lossy().starts_with("pg-task-upgrade-"));
        assert!(!root.join("library.json").exists());
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/plugins/incident-desk")
            .canonicalize().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().canonicalize().unwrap();
        catalog::copy_tree(&fixture, &source).unwrap();
        let install = |consent| {
            let mut draft = catalog::plugin_source(source.to_str().unwrap()).unwrap();
            catalog::prepare_worker_review(&root, &mut draft).unwrap();
            catalog::install_reviewed_worker(&root, draft, consent).unwrap();
        };
        install(catalog::WorkerConsent {
            sidebar: ["incidents".into()].into(),
            ..Default::default()
        });
        let project = tempfile::tempdir().unwrap();
        let path = project.path().canonicalize().unwrap();
        let (handle, workspace) = cx.update(|cx| {
            gpui_kit::init(cx);
            theme::apply_test(cx);
            cx.set_global(AgentHost::fixture());
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
                let projects = vec![Project::new(path.clone())];
                cx.new(|cx| Workspace::new_with(window, cx, Some(path), Some(projects)))
            }).unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| workspace.update(cx, |ws, cx| {
            let current = ws.plugin_project(cx);
            let old = pages::available(&root, current.as_deref()).remove(0);
            ws.open_plugin_page(Entry::Installed(old.clone()), window, cx);
            let page = ws.plugin_surface.open.as_ref().unwrap();
            assert!(page.tasks.is_some());
            let old_generation = page.generation;
            let slot = page.slot.clone();
            assert!(!ws.reload_plugin_snapshot(window, cx));
            // An unchanged page retains its original permission on update.
            // Selecting it again would be an invalid review of a new entry.
            let manifest = source.join("peregrine-plugin.json");
            let mut data: serde_json::Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
            data["version"] = "1.0.1".into();
            std::fs::write(manifest, serde_json::to_vec(&data).unwrap()).unwrap();
            install(Default::default());
            assert!(ws.reload_plugin_snapshot(window, cx));
            let page = ws.plugin_surface.open.as_ref().unwrap();
            let next = page.entry.installed().unwrap();
            assert!(page.tasks.is_some() && page.generation > old_generation);
            assert!(slot.lock().unwrap().canceled);
            assert_ne!(next.snapshot, old.snapshot);
            assert_ne!(next.fingerprint(), old.fingerprint());
            assert_ne!(next.view_epoch(), old.view_epoch());
            assert!(!old.active(&root));
            let plugin = Library::load(&root).unwrap().plugins.remove(0);
            catalog::set_worker_page(&root, &plugin, &next.view, false).unwrap();
            assert!(!ws.reload_plugin_snapshot(window, cx));
            ws.recheck_plugin_page(cx);
            let page = ws.plugin_surface.open.as_ref().unwrap();
            assert!(page.tasks.is_none() && matches!(page.status, Status::Revoked));
        }));
    }

    #[cfg(native_fixture)]
    include!(concat!(env!("OUT_DIR"), "/native_fixture.rs"));

    #[cfg(native_fixture)]
    #[gpui_kit::test]
    #[ignore = "requires an empty, isolated PEREGRINE_DATA_DIR; offline"]
    fn linked_gpui_plugin_owns_page_and_events(cx: &mut TestAppContext) {
        let root = crate::extensions::root();
        assert!(root.file_name().unwrap().to_string_lossy().starts_with("pg-native-"));
        assert!(!root.join("plugins.json").exists());
        crate::plugins::native::install(fixture_plugin::PLUGINS);
        crate::plugins::plugins(&root);
        assert!(crate::plugins::native::check_install("native.project").is_err());
        let project = tempfile::tempdir().unwrap();
        let main = project.path().canonicalize().unwrap();
        let extra = tempfile::tempdir().unwrap();
        for (dir, branch) in [(main.as_path(), "one"), (extra.path(), "two")] {
            assert!(
                std::process::Command::new("git")
                    .current_dir(dir)
                    .env_clear()
                    .env("PATH", agent_core::agent_path())
                    .args(["init", "-q", "-b", branch])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let mut fixture = Project::new(main.clone());
        fixture.config.extra_dirs.push(extra.path().to_path_buf());
        let (handle, workspace) = cx.update(|cx| {
            gpui_kit::init(cx);
            theme::apply_test(cx);
            cx.bind_keys(key_bindings());
            cx.set_global(AgentHost::fixture());
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| Workspace::new_with(window, cx, Some(main), Some(vec![fixture])))
            }).unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(gpui_kit::size(px(1440.), px(900.)));
        visual.run_until_parked();
        let sidebar = "native-sidebar:native.project:directories";
        let access = visual.update(|window, cx| {
            window.render_frame(cx);
            window.click(sidebar, cx);
            window.render_frame(cx);
            let open = workspace.read(cx).plugin_surface.open.as_ref().unwrap();
            let Status::Native(_, reads, _) = &open.status else {
                panic!("no native project")
            };
            let access = reads.clone();
            assert_eq!(reads.current().unwrap().extra_dirs, [extra.path()]);
            assert!(open.slot.lock().unwrap().backend.is_none());
            window.press("enter", cx);
            window.render_frame(cx);
            assert!(window.try_find("native-project-paths").is_none());
            window.click("native-project-toggle", cx);
            window.render_frame(cx);
            assert!(window.find("native-project-paths").visible());
            access
        });
        use peregrine_plugin_sdk::project::{Git as _, ReadError};
        let directories = smol::block_on(access.roots()).unwrap();
        assert_eq!(directories.len(), 2);
        for (dir, branch) in directories.iter().zip(["one", "two"]) {
            let repo = smol::block_on(access.inspect(&dir.id)).unwrap();
            assert_eq!(repo.branch.as_deref(), Some(branch));
        }
        visual.simulate_resize(gpui_kit::size(px(720.), px(560.)));
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.find("native-project-paths").visible());
            window.press("enter", cx);
            window.render_frame(cx);
            assert!(window.try_find("native-project-paths").is_none());
            window.press("space", cx);
            window.render_frame(cx);
            assert!(window.find("native-project-paths").visible());
            let mut targets = crate::plugins::native::available();
            let old = targets.next().unwrap();
            let sibling = targets.next().unwrap();
            assert_eq!(old.view.id, sibling.view.id);
            assert_ne!(old.plugin, sibling.plugin);
            let Status::Native(_, _, scope) = &workspace.read(cx).plugin_surface.open.as_ref().unwrap().status else { panic!() };
            let first = scope.lifetime();
            assert!(first.is_current());
            crate::plugins::set_enabled(&root, "native.project", false).unwrap();
            assert!(!first.is_current());
            workspace.update(cx, |_, cx| cx.notify());
            window.render_frame(cx);
            assert!(window.try_find("native-project-toggle").is_none());
            assert!(window.try_find(sidebar).is_none());
            assert!(sibling.lifetime.is_current());
            window.click("native-sidebar:native.summary:directories", cx);
            window.render_frame(cx);
            assert!(window.find("native-summary-page").visible());
            crate::plugins::set_enabled(&root, "native.project", true).unwrap();
            assert!(old.page().is_none());
            assert!(!first.is_current());
            workspace.update(cx, |_, cx| cx.notify());
            window.render_frame(cx);
            window.click(sidebar, cx);
            window.render_frame(cx);
            assert!(window.find("native-project-toggle").visible());
            assert!(window.try_find("native-project-paths").is_none());
            let Status::Native(_, _, scope) = &workspace.read(cx).plugin_surface.open.as_ref().unwrap().status else { panic!() };
            let second = scope.lifetime();
            assert!(second.is_current());
            workspace.update(cx, |ws, cx| {
                ws.projects.iter_mut().for_each(|p| p.config.extra_dirs.clear());
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.try_find("native-project-toggle").is_none());
            assert!(!second.is_current());
            assert!(crate::plugins::native::available().next().unwrap().page().is_some());
        });
        assert_eq!(
            smol::block_on(access.inspect(&directories[0].id)),
            Err(ReadError::Revoked)
        );
    }

    #[gpui_kit::test]
    #[ignore = "requires real Node and an isolated directory; no model calls"]
    fn real_worker_native_page_switch_retry_and_revocation(cx: &mut TestAppContext) {
        let project = tempfile::tempdir().unwrap();
        let (handle, workspace) = cx.update(|cx| {
            gpui_kit::init(cx);
            theme::apply_test(cx);
            cx.bind_keys(key_bindings());
            cx.set_global(AgentHost::fixture());
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    let mut workspace = Workspace::new_with(
                        window,
                        cx,
                        Some(project.path().into()),
                        Some(Vec::new()),
                    );
                    workspace.plugin_surface.views = PreviewPage::views();
                    workspace
                })
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(gpui_kit::size(px(1440.), px(900.)));
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.find(("plugin-sidebar-page", 0usize)).visible());
            assert!(window.try_find(("plugin-sidebar-page", 3usize)).is_none());
            window.click(("plugin-sidebar-page", 0usize), cx);
        });
        let wait_ready = |visual: &mut VisualTestContext| {
            for _ in 0..100 {
                visual.run_until_parked();
                if visual.update(|_, cx| {
                    workspace
                        .read(cx)
                        .plugin_surface
                        .open
                        .as_ref()
                        .is_some_and(|p| !p.busy && matches!(p.status, Status::Ready(_)))
                }) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(12));
            }
            panic!("native example page did not render");
        };
        wait_ready(&mut visual);
        visual.update(|window, cx| {
            window.render_frame(cx);
            let generation = workspace.read(cx).plugin_surface.generation;
            window.press("enter", cx);
            assert_eq!(workspace.read(cx).plugin_surface.generation, generation);
            window.click("plugin-page-action-toggle-open", cx);
        });
        wait_ready(&mut visual);
        visual.update(|window, cx| {
            let surface = &workspace.read(cx).plugin_surface;
            let Status::Ready(tree) = &surface.open.as_ref().unwrap().status else {
                panic!("missing plugin tree");
            };
            let Node::Stack { children } = &tree.root else {
                panic!("expected sample stack");
            };
            assert!(matches!(&children[2], Node::List { items } if items.len() == 2));
            window.render_frame(cx);
            window.click("plugin-sidebar-more", cx);
            window.render_frame(cx);
            window.click(("plugin-sidebar-page", 3usize), cx);
        });
        wait_ready(&mut visual);
        visual.simulate_resize(gpui_kit::size(px(720.), px(560.)));
        visual.update(|window, cx| {
            assert!(matches!(
                workspace
                    .read(cx)
                    .plugin_surface
                    .open
                    .as_ref()
                    .unwrap()
                    .entry,
                Entry::Preview(3, _)
            ));
            workspace.update(cx, |workspace, _| {
                workspace.plugin_surface.open.as_mut().unwrap().status = Status::Error;
            });
            window.render_frame(cx);
            assert!(window.find("plugin-page-retry").visible());
            window.click("plugin-page-retry", cx);
        });
        wait_ready(&mut visual);
        visual.update(|window, cx| {
            window.render_frame(cx);
            window.click("plugin-page-action-refresh", cx);
            workspace.update(cx, |workspace, cx| workspace.revoke_plugin_page(cx));
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.find("plugin-page-manage").visible());
            assert!(window.try_find("plugin-page-action-refresh").is_none());
            assert!(window.try_find(("plugin-sidebar-page", 3usize)).is_none());
            assert!(matches!(
                workspace
                    .read(cx)
                    .plugin_surface
                    .open
                    .as_ref()
                    .unwrap()
                    .status,
                Status::Revoked
            ));
        });
    }
}
