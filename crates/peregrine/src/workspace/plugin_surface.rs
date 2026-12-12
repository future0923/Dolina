use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

use gpui_kit::{TestSupportExt as _, assets::IconName};
use peregrine_plugin_api::ui::{Node, Tone, Tree, View};

use super::*;
use crate::extensions::settings::action;
use crate::plugins::worker::{PreviewPage, pages};
#[path = "task_page.rs"]
mod task_page;
#[path = "plugin_progress.rs"]
pub(crate) mod plugin_progress;


const PAGE_LIMIT: usize = 3;

enum Status {
    Loading,
    Ready(Arc<Tree>),
    Error,
    Revoked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    Preview(usize, View),
    Installed(pages::Target),
}
impl Entry {
    fn view(&self) -> &View {
        match self {
            Self::Preview(_, view) => view,
            Self::Installed(target) => &target.view,
        }
    }
    fn provider(&self) -> &str {
        match self {
            Self::Installed(target) => &target.name,
            Self::Preview(_, view) => match view.id.as_str() {
                "zentao" => "禅道示例",
                "build" => "DevOps 示例",
                "release" => "发版工具包",
                "deps" => "依赖助手示例",
                _ => "项目看板示例",
            },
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
    Preview(PreviewPage),
    Installed(pages::InstalledPage),
}
impl Backend {
    fn new(entry: &Entry) -> Result<Self, String> {
        match entry {
            Entry::Preview(..) => PreviewPage::new().map(Self::Preview),
            Entry::Installed(target) => {
                pages::InstalledPage::new(crate::extensions::root(), target.clone())
                    .map(Self::Installed)
            }
        }
    }
    fn stop(&self) {
        match self {
            Self::Preview(worker) => worker.stop(),
            Self::Installed(worker) => worker.stop(),
        }
    }
    fn render(&self, entry: &Entry, action: Option<(&Tree, &str)>) -> Result<Tree, String> {
        match self {
            Self::Preview(worker) => worker.render(&entry.view().id, action.map(|(_, id)| id)),
            Self::Installed(worker) => worker.render(action),
        }
    }
}

#[derive(Default)]
struct PageSlot {
    canceled: bool,
    backend: Option<Arc<Backend>>,
}

struct OpenPage {
    entry: Entry,
    generation: u64,
    status: Status,
    slot: Arc<Mutex<PageSlot>>,
    busy: bool,
    project: Option<PathBuf>,
    tasks: Option<task_page::Page>,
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

    fn enter_plugin_page(
        &mut self,
        entry: Entry,
        project: Option<PathBuf>,
        configure: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.plugin_surface.active(&entry) && project == self.plugin_project(cx);
        self.plugin_surface.generation += 1;
        let generation = self.plugin_surface.generation;
        let installed = entry.installed().is_some();
        let tasks = entry.installed().filter(|target| target.view.surface == peregrine_plugin_api::ui::Surface::TaskSource)
            .map(|target| task_page::Page::new(target, project.as_deref(), window, cx));
        let task_page = tasks.is_some();
        self.plugin_surface.open = Some(OpenPage {
            entry,
            project,
            generation,
            busy: false,
            tasks,
            slot: Arc::new(Mutex::new(PageSlot::default())),
            status: if active {
                Status::Loading
            } else {
                Status::Revoked
            },
        });
        window.focus(&self.plugin_surface.focus, cx);
        if active && task_page {
            if configure { self.edit_task_connection(window, cx); }
            else { self.refresh_task_page(window, cx); }
        } else if active {
            self.plugin_page_request(None, window, cx);
        } else {
            cx.notify();
        }
        if !active || !installed {
            return;
        }
        let lifetime = self.plugin_surface.open.as_ref().unwrap().slot.clone();
        cx.spawn_in(window, async move |workspace, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(180))
                    .await;
                let next = workspace
                    .update_in(cx, |workspace, window, cx| {
                        let valid = workspace.plugin_surface.open.as_ref().is_some_and(|page| {
                            Arc::ptr_eq(&page.slot, &lifetime)
                                && !matches!(page.status, Status::Revoked)
                        });
                        if valid {
                            workspace.recheck_plugin_page(cx);
                            workspace.maybe_refresh_task_page(window, cx);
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
        self.enter_plugin_page(entry, project, false, window, cx);
        true
    }

    pub(super) fn recheck_plugin_page(&mut self, cx: &mut Context<Self>) {
        if self.plugin_surface.open.as_ref().is_some_and(|page| {
            !matches!(page.status, Status::Revoked)
                && (!self.plugin_surface.active(&page.entry)
                    || page.project != self.plugin_project(cx))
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
        if page.busy || matches!(page.status, Status::Revoked) {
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
                    backend
                        .render(&entry, tree.as_deref().zip(action.as_deref()))
                        .map(Arc::new)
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
        let available = surface
            .views
            .iter()
            .enumerate()
            .filter(|(index, _)| !surface.revoked.contains(index))
            .map(|(index, view)| Entry::Preview(index, view.clone()))
            .chain(
                pages::available(&crate::extensions::root(), project.as_deref())
                    .into_iter()
                    .map(Entry::Installed),
            )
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
                            Icon::new(if view.surface == peregrine_plugin_api::ui::Surface::TaskSource { Lucide::Target } else { match view.id.as_str() {
                                "zentao" => Lucide::FileText,
                                "build" => Lucide::Server,
                                "release" => Lucide::Clock,
                                "deps" => Lucide::RefreshCw,
                                _ => Lucide::Grid2x2,
                            }})
                            .size(px(15.)),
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

    pub(super) fn render_plugin_page(&self, width: f32, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(page) = &self.plugin_surface.open else {
            return div().into_any_element();
        };
        let view = page.entry.view();
        if let Some(tasks) = &page.tasks {
            return self.render_task_page(page, tasks, width, window, cx);
        }
        let installed = page.entry.installed().is_some();
        let body = match &page.status {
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
        let project = if installed {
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
                    .max_w(px(780.))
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
