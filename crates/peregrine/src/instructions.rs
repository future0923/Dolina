//! Settings → 系统指令. Keep unsaved buffers local to this window. The preview only reads disk.
use crate::{
    agents::AgentKind,
    extensions::{
        self,
        base_prompt::{self as prompt, Delivery, ENGINES, Preference, SOURCES, Snapshot, TASKS},
    },
    model_settings::{self as controls, menu},
    session::Session,
    store,
    theme::{self, alpha, color},
};
use agent_core::PermissionMode;
use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName as IconId;
use gpui_kit::component::{
    Icon, WindowExt as _, h_flex,
    input::{InputEvent, Textarea, TextareaState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, FocusHandle, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Render, Role, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Instant,
};

struct Editor {
    initial: Preference,
    input: Entity<TextareaState>,
    _changes: Subscription,
    _focus: [Subscription; 2],
}

#[derive(Clone, Copy)]
enum Picker {
    Project,
    Preview,
    Engine,
    Task,
}

pub(crate) struct Page {
    focus: FocusHandle,
    scroll: ScrollHandle,
    menus: [(FocusHandle, menu::Highlight); 4],
    session: Option<Entity<Session>>,
    projects: Vec<(PathBuf, String)>,
    editors: HashMap<Option<PathBuf>, Editor>,
    scope: Option<PathBuf>,
    last_project: Option<PathBuf>,
    preview: bool,
    next: bool,
    next_project: Option<PathBuf>,
    snapshot: Option<Snapshot>,
    engine: usize,
    task: usize,
    expanded: [bool; 7],
    toggled: [Option<Instant>; 7],
    editor_height: f32,
    drag_origin: Option<f32>,
    focus_changed: Option<Instant>,
}

impl Page {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            scroll: Default::default(),
            menus: std::array::from_fn(|_| (cx.focus_handle(), menu::Highlight::tabbable())),
            session: None,
            projects: Vec::new(),
            editors: HashMap::new(),
            scope: None,
            last_project: None,
            preview: false,
            next: false,
            next_project: None,
            snapshot: None,
            engine: 0,
            task: 0,
            expanded: [false; 7],
            toggled: [None; 7],
            editor_height: 138.,
            drag_origin: None,
            focus_changed: None,
        }
    }

    pub fn open(
        &mut self,
        projects: &[store::Project],
        session: Option<Entity<Session>>,
        scroll: ScrollHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session = session;
        self.scroll = scroll;
        self.projects = projects
            .iter()
            .filter(|p| !p.config.hidden && !store::is_chat_dir(&p.cwd))
            .map(|p| (p.cwd.clone(), p.name()))
            .collect();
        self.editors
            .retain(|_, editor| editor.input.read(cx).value().as_str() != editor.initial.text);
        self.last_project = self
            .project(cx)
            .filter(|path| self.projects.iter().any(|p| &p.0 == path))
            .or_else(|| self.projects.first().map(|p| p.0.clone()));
        self.engine = ENGINES
            .iter()
            .position(|item| item.0 == self.agent(cx).descriptor().id)
            .unwrap_or(ENGINES.len() - 1);
        self.change_scope(None, window, cx);
        self.show(false, window, cx);
    }
    fn agent(&self, cx: &App) -> AgentKind {
        self.session.as_ref().map_or(AgentKind::Pi, |s| s.read(cx).agent)
    }
    fn project(&self, cx: &App) -> Option<PathBuf> {
        let path = self.session.as_ref()?.read(cx).project();
        (!store::is_chat_dir(path)).then(|| path.to_owned())
    }
    fn name(&self, project: Option<&Path>) -> String {
        let Some(path) = project else {
            return "独立对话".into();
        };
        self.projects
            .iter()
            .find(|(p, _)| p == path)
            .map(|p| p.1.clone())
            .unwrap_or_else(|| path.file_name().unwrap_or_default().to_string_lossy().into())
    }
    fn change_scope(&mut self, project: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editors.contains_key(&project) {
            let initial = match prompt::read(&extensions::root(), project.as_deref()) {
                Ok(saved) => saved,
                Err(error) => {
                    window.push_notification(error, cx);
                    return;
                }
            };
            let placeholder = if project.is_some() {
                "例如，修改前先阅读项目约定，完成后运行相关测试。"
            } else {
                "例如，使用中文回答，先给结论，再说明依据。"
            };
            let input = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .submit_on_enter(false)
                    .placeholder(placeholder)
                    .default_value(initial.text.clone())
            });
            let changes = cx.subscribe(&input, |_, _, _: &InputEvent, cx| cx.notify());
            let handle = input.focus_handle(cx);
            let focus = [
                cx.on_focus(&handle, window, |page, _, cx| {
                    page.focus_changed = Some(Instant::now());
                    cx.notify()
                }),
                cx.on_blur(&handle, window, |page, _, cx| {
                    page.focus_changed = Some(Instant::now());
                    cx.notify()
                }),
            ];
            self.editors.insert(
                project.clone(),
                Editor {
                    initial,
                    input,
                    _changes: changes,
                    _focus: focus,
                },
            );
        }
        if project.is_some() {
            self.last_project = project.clone()
        }
        self.scope = project;
        cx.notify();
    }
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editors.get_mut(&self.scope) else {
            return;
        };
        let text = editor.input.read(cx).value().to_string();
        if text == editor.initial.text {
            return;
        }
        match prompt::save(
            &extensions::root(),
            self.scope.as_deref(),
            editor.initial.revision,
            &text,
        ) {
            Ok(pref) => {
                let scope = if self.scope.is_some() { "项目" } else { "全局" };
                let action = if pref.text.is_empty() { "清空" } else { "保存" };
                if text != pref.text {
                    editor
                        .input
                        .update(cx, |input, cx| input.set_value(pref.text.clone(), window, cx));
                }
                editor.initial = pref;
                window.push_notification(format!("{scope}指令已{action}，新对话生效"), cx);
                cx.notify();
            }
            Err(error) => {
                window.push_notification(error, cx);
            }
        }
    }
    fn show(&mut self, preview: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.preview = preview;
        self.next = false;
        self.expanded.fill(false);
        self.toggled.fill(None);
        self.next_project = self.scope.clone().or_else(|| self.project(cx));
        self.snapshot = None;
        if preview {
            self.update_preview(window, cx)
        }
        self.scroll.set_offset(Default::default());
        window.focus(&self.focus, cx);
        cx.notify();
    }
    fn compute(&self, cx: &App) -> Result<Option<Snapshot>, String> {
        let root = extensions::root();
        let agent = self.agent(cx).descriptor().id;
        if !prompt::supported(agent) {
            return Ok(None);
        }
        let session = self.session.as_ref().map(|s| s.read(cx));
        if !self.next {
            let Some(id) = session.and_then(Session::conversation_id) else {
                return Ok(None);
            };
            return Ok(prompt::load(&root, id)?.filter(|s| s.agent == agent && s.delivery == Delivery::Sent));
        }
        let project = self.next_project.as_deref();
        let mode = session.map_or(PermissionMode::Ask, Session::mode);
        let chat = store::chats_root();
        let ext = extensions::preview_instructions(
            &root,
            project.unwrap_or(&chat),
            agent,
            matches!(mode, PermissionMode::Plan | PermissionMode::ReadOnly),
        )?;
        Snapshot::build(&root, agent, project, mode, &ext).map(Some)
    }
    fn update_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.snapshot = match self.compute(cx) {
            Ok(s) => s,
            Err(e) => {
                window.push_notification(e, cx);
                None
            }
        };
        cx.notify();
    }

    fn picker(&self, kind: Picker, cx: &Context<Self>) -> AnyElement {
        let (label, current, values) = match kind {
            Picker::Engine => (
                "查看引擎指令",
                self.engine,
                ENGINES.iter().map(|e| e.1.to_owned()).collect::<Vec<_>>(),
            ),
            Picker::Task => (
                "查看任务指令",
                self.task,
                TASKS.iter().map(|t| t.0.to_owned()).collect(),
            ),
            Picker::Project | Picker::Preview => {
                let preview = matches!(kind, Picker::Preview);
                let scope = if preview { &self.next_project } else { &self.scope };
                let mut names = Vec::new();
                if preview {
                    names.push("独立对话".to_string())
                }
                names.extend(self.projects.iter().map(|(_, name)| name.clone()));
                let current = self
                    .projects
                    .iter()
                    .position(|(p, _)| Some(p) == scope.as_ref())
                    .map_or(0, |i| i + usize::from(preview));
                (if preview { "预览项目" } else { "选择项目" }, current, names)
            }
        };
        let title = values.get(current).cloned().unwrap_or_default();
        let entries = values
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let page = cx.weak_entity();
                let item = menu::Item::choice(name.clone(), current == i, move |window, cx| {
                    page.update(cx, |page, cx| {
                        match kind {
                            Picker::Engine => page.engine = i,
                            Picker::Task => page.task = i,
                            Picker::Project => page.change_scope(Some(page.projects[i].0.clone()), window, cx),
                            Picker::Preview => {
                                page.next_project = i.checked_sub(1).map(|i| page.projects[i].0.clone());
                                page.update_preview(window, cx);
                            }
                        }
                        cx.notify();
                    })
                    .ok();
                });
                let item = if values.iter().filter(|n| *n == name).count() > 1
                    && matches!(kind, Picker::Project | Picker::Preview)
                {
                    let offset = usize::from(matches!(kind, Picker::Preview));
                    if i >= offset {
                        item.desc(self.projects[i - offset].0.display().to_string())
                    } else {
                        item
                    }
                } else {
                    item
                };
                menu::Entry::Item(item)
            })
            .collect();
        let (focus, highlight) = &self.menus[kind as usize];
        menu::action_menu(
            label,
            focus,
            highlight,
            move |_| {
                h_flex()
                    .id(("instruction-menu", kind as usize))
                    .test_support()
                    .role(Role::Button)
                    .aria_label(label)
                    .tab_index(0)
                    .px(px(10.))
                    .h(px(30.))
                    .max_w(px(230.))
                    .gap(px(9.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(color(theme::LINE))
                    .bg(color(theme::RAISED))
                    .text_color(color(theme::TEXT_2))
                    .text_size(px(13.))
                    .cursor_pointer()
                    .hover(|s| s.bg(color(theme::HOVER)))
                    .focus_visible(|s| s.border_color(color(theme::ACCENT)))
                    .child(div().min_w_0().truncate().child(title))
                    .child(
                        Icon::new(IconId::ChevronDown)
                            .size(px(13.))
                            .text_color(color(theme::MUTED)),
                    )
                    .into_any_element()
            },
            entries,
        )
        .into_any_element()
    }
    fn segments(&self, narrow: bool, cx: &Context<Self>) -> Div {
        let preview = self.preview;
        let active = if preview { self.next } else { self.scope.is_some() };
        h_flex()
            .flex_none()
            .gap(px(2.))
            .p(px(3.))
            .rounded(px(10.))
            .bg(color(theme::FIELD))
            .children([false, true].map(|second| {
                let label = match (preview, second) {
                    (true, true) => "新对话",
                    (true, false) => "当前对话",
                    (false, true) => "项目",
                    _ => "全局",
                };
                let enabled = preview || !second || self.last_project.is_some();
                h_flex()
                    .id(label)
                    .test_support()
                    .role(Role::Button)
                    .aria_label(label)
                    .h(px(28.))
                    .rounded(px(7.))
                    .gap(px(6.))
                    .px(px(if narrow { 8. } else { 12. }))
                    .text_size(px(13.))
                    .text_color(color(theme::MUTED))
                    .when(active == second, |d| {
                        d.bg(color(theme::Tone::new(0x2a2a2d, 0xffffff)))
                            .text_color(color(theme::TEXT))
                            .shadow_sm()
                    })
                    .when(!enabled, |d| d.opacity(0.46))
                    .when(enabled, |d| {
                        d.cursor_pointer()
                            .tab_index(0)
                            .hover(|s| s.text_color(color(theme::TEXT)))
                            .focus_visible(|s| s.border_1().border_color(color(theme::ACCENT)))
                            .on_click(cx.listener(move |page, _, window, cx| {
                                if preview {
                                    page.next = second;
                                    page.update_preview(window, cx)
                                } else {
                                    page.change_scope(if second { page.last_project.clone() } else { None }, window, cx)
                                }
                            }))
                    })
                    .when(!preview, |d| {
                        d.child(Icon::new(if second { IconId::Folder } else { IconId::Users }).size(px(14.)))
                    })
                    .child(label)
            }))
    }

    fn edit(&self, narrow: bool, window: &mut Window, cx: &Context<Self>) -> Div {
        let Some(editor) = self.editors.get(&self.scope) else {
            return div();
        };
        let input = &editor.input;
        let text = input.read(cx).value();
        let dirty = text.as_str() != editor.initial.text;
        let saved = !dirty && !text.is_empty();
        let count = prompt::tokens(&text);
        let estimate = format!(
            "{} 字 · 约 {count} tokens{}",
            text.chars().count(),
            if count > 2000 { " · 超过建议用量" } else { "" }
        );
        let focused = input.focus_handle(cx).is_focused(window);
        let t = if cx.reduce_motion() {
            1.
        } else {
            self.focus_changed
                .map_or(1., |time| (time.elapsed().as_secs_f32() / 0.15).min(1.))
        };
        if t < 1. {
            window.request_animation_frame()
        }
        let strength = if focused { t } else { 1. - t };
        let height = self
            .editor_height
            .min((f32::from(window.viewport_size().height) * 0.55).max(116.));
        let bar = || {
            h_flex()
                .flex_wrap()
                .px(px(if narrow { 11. } else { 16. }))
                .gap(px(if narrow { 7. } else { 10. }))
                .text_size(px(12.5))
                .text_color(color(theme::MUTED))
        };
        card()
            .when(strength > 0., |d| {
                d.border_color(color(theme::LINE).blend(alpha(theme::ACCENT, strength)))
                    .shadow(vec![gpui_kit::BoxShadow {
                        inset: false,
                        color: alpha(theme::ACCENT, 0.12 * strength),
                        offset: Default::default(),
                        blur_radius: px(0.),
                        spread_radius: px(3.),
                    }])
            })
            .child(
                bar()
                    .pt(px(13.))
                    .child(self.segments(narrow, cx))
                    .when(self.scope.is_some(), |d| d.child(self.picker(Picker::Project, cx)))
                    .child(
                        h_flex()
                            .ml_auto()
                            .gap(px(6.))
                            .when(saved, |d| {
                                d.child(
                                    Icon::new(IconId::CircleCheck)
                                        .size(px(14.))
                                        .text_color(color(theme::GREEN)),
                                )
                            })
                            .child(if dirty {
                                "未保存"
                            } else if saved {
                                "已保存"
                            } else {
                                "未配置"
                            }),
                    ),
            )
            .child(
                div()
                    .id("instructions-edit")
                    .test_support()
                    .relative()
                    .h(px(height))
                    .w_full()
                    .px(px(18.))
                    .py(px(16.))
                    .text_size(px(14.))
                    .line_height(px(25.2))
                    .text_color(color(theme::TEXT))
                    .child(
                        Textarea::new(input)
                            .appearance(false)
                            .h_full()
                            .aria_label(if self.scope.is_none() {
                                "全局指令".to_string()
                            } else {
                                format!("{} 项目指令", self.name(self.scope.as_deref()))
                            }),
                    )
                    .child(
                        div()
                            .id("instruction-resize")
                            .absolute()
                            .right_0()
                            .bottom_0()
                            .size(px(16.))
                            .cursor_row_resize()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |page, event: &gpui_kit::MouseDownEvent, window, cx| {
                                    page.drag_origin = Some(f32::from(event.position.y) - height);
                                    window.prevent_default();
                                    cx.stop_propagation();
                                }),
                            ),
                    ),
            )
            .child(
                bar()
                    .py(px(12.))
                    .border_t_1()
                    .border_color(color(theme::LINE_SOFT))
                    .child(estimate)
                    .child(div().flex_1())
                    .child(
                        h_flex()
                            .id("instructions-reset")
                            .test_support()
                            .role(Role::Button)
                            .aria_label("撤销更改")
                            .text_size(px(12.))
                            .rounded(px(7.))
                            .px(px(10.))
                            .h(px(26.))
                            .child("撤销更改")
                            .when(!dirty, |d| d.opacity(0.46))
                            .when(dirty, |d| {
                                d.tab_index(0)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(color(theme::HOVER)))
                                    .focus_visible(|s| s.border_1().border_color(color(theme::ACCENT)))
                                    .on_click(cx.listener(|page, _, window, cx| {
                                        if let Some(editor) = page.editors.get_mut(&page.scope) {
                                            match prompt::read(&extensions::root(), page.scope.as_deref()) {
                                                Ok(saved) => editor.initial = saved,
                                                Err(error) => {
                                                    window.push_notification(error, cx);
                                                    return;
                                                }
                                            }
                                            editor.input.update(cx, |input, cx| {
                                                input.set_value(editor.initial.text.clone(), window, cx)
                                            });
                                            window.focus(&editor.input.focus_handle(cx), cx);
                                            cx.notify();
                                        }
                                    }))
                            }),
                    )
                    .child(
                        controls::small_button("instructions-save", None, "保存", controls::Kind::Primary)
                            .test_support()
                            .when(!dirty, |d| d.opacity(0.46).tab_index(-1).cursor_default())
                            .when(dirty, |d| {
                                d.on_click(cx.listener(|page, _, window, cx| page.save(window, cx)))
                            }),
                    ),
            )
    }

    fn row(
        &self,
        i: usize,
        desc: String,
        body: &str,
        empty: &str,
        narrow: bool,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> Div {
        let icon = [
            IconId::MessageSquareText,
            IconId::Terminal,
            IconId::Monitor,
            IconId::Target,
            IconId::Users,
            IconId::Folder,
            IconId::Grid2x2,
        ][i];
        let is_open = self.expanded[i] && !body.is_empty();
        let elapsed = self.toggled[i].map_or(1., |time| (time.elapsed().as_secs_f32() / 0.18).min(1.));
        let progress = if cx.reduce_motion() {
            1.
        } else {
            1. - (1. - elapsed).powi(3)
        };
        if progress < 1. {
            window.request_animation_frame()
        }
        let turn = if is_open { progress } else { 1. - progress };
        let fade = crate::settings::fade(self.toggled[i], window, cx);
        let title = SOURCES[i];
        let mut line = h_flex()
            .w_full()
            .px(px(if narrow { 12. } else { 17. }))
            .py(px(if self.preview { 11. } else { 15. }))
            .gap(px(if narrow { 8. } else { 13. }))
            .when(!narrow, |d| {
                d.child(
                    h_flex()
                        .size(px(32.))
                        .flex_none()
                        .justify_center()
                        .bg(color(theme::SIDE))
                        .rounded(px(9.))
                        .text_color(color(theme::TEXT_2))
                        .child(Icon::new(icon).size(px(17.))),
                )
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        div()
                            .text_size(px(14.))
                            .line_height(px(21.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color(theme::TEXT))
                            .child(title),
                    )
                    .when(!desc.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(px(12.5))
                                .line_height(px(19.4))
                                .text_color(color(theme::MUTED))
                                .child(desc),
                        )
                    }),
            )
            .text_size(px(12.5))
            .text_color(color(theme::MUTED));
        let row = v_flex()
            .w_full()
            .when(i != 0, |d| d.border_t_1().border_color(color(theme::LINE_SOFT)));
        if body.is_empty() {
            return row.child(line.child(div().pr(px(30.)).child(empty.to_owned())));
        }
        if self.preview {
            line = line.child(
                h_flex()
                    .gap(px(14.))
                    .when(!narrow, |d| d.child(format!("约 {} tokens", prompt::tokens(body))))
                    .child(if self.next {
                        controls::status("将加入", controls::State::Warn)
                    } else {
                        controls::status("已发送", controls::State::Ok)
                    }),
            );
        }
        row.child(
            line.id(("instruction-source", i))
                .test_support()
                .role(Role::Button)
                .aria_label(title)
                .tab_index(0)
                .cursor_pointer()
                .hover(|s| s.bg(color(theme::HOVER)))
                .focus_visible(|s| s.border_1().border_color(color(theme::ACCENT)))
                .on_click(cx.listener(move |page, _, _, cx| {
                    page.expanded[i] = !page.expanded[i];
                    page.toggled[i] = Some(Instant::now());
                    cx.notify();
                }))
                .child(
                    Icon::new(IconId::ChevronRight)
                        .size(px(16.))
                        .rotate(gpui_kit::radians(turn * std::f32::consts::FRAC_PI_2)),
                ),
        )
        .when(is_open, |d| {
            d.child(
                v_flex()
                    .opacity(fade)
                    .items_start()
                    .gap(px(12.))
                    .bg(color(theme::SIDE))
                    .border_t_1()
                    .border_color(color(theme::LINE_SOFT))
                    .px(px(if narrow { 12. } else { 20. }))
                    .py(px(if narrow { 12. } else { 16. }))
                    .when(!self.preview && i == 1, |d| d.child(self.picker(Picker::Engine, cx)))
                    .when(!self.preview && i == 3, |d| d.child(self.picker(Picker::Task, cx)))
                    .child(
                        div()
                            .w_full()
                            .text_size(px(13.5))
                            .line_height(px(24.3))
                            .text_color(color(theme::TEXT_2))
                            .child(gpui_kit::base::SelectableText::new(
                                format!("instructions-body-{i}"),
                                body.to_string(),
                            )),
                    ),
            )
        })
    }

    fn preview(&self, narrow: bool, window: &mut Window, cx: &Context<Self>) -> Div {
        let agent = self.agent(cx).descriptor();
        let project = if self.next {
            self.next_project.clone()
        } else {
            self.project(cx)
        };
        let snapshot = self.snapshot.as_ref();
        let unsupported = !prompt::supported(agent.id);
        let mut list = card();
        let mut count = 0;
        let mut total = 0;
        for i in 0..SOURCES.len() {
            let desc = match i {
                1 => agent.label.into(),
                2 => {
                    if cfg!(target_os = "macos") {
                        "macOS".into()
                    } else {
                        std::env::consts::OS.into()
                    }
                }
                3 => snapshot.map_or_else(String::new, |s| s.task.clone()),
                5 if project.is_some() => self.name(project.as_deref()),
                _ => String::new(),
            };
            let body = snapshot.map_or("", |s| s.parts[i].as_str());
            if !body.is_empty() {
                count += 1;
                total += prompt::tokens(body)
            }
            let empty = if unsupported {
                "引擎不支持"
            } else if snapshot.is_none() {
                "未记录"
            } else if i == 5 && project.is_none() {
                "无关联项目"
            } else {
                "未配置"
            };
            list = list.child(self.row(i, desc, body, empty, narrow, window, cx));
        }
        let status = if unsupported {
            "当前引擎不支持系统指令".into()
        } else if snapshot.is_none() {
            "这次对话没有指令记录".into()
        } else {
            format!("共 {count} 项{}", if self.next { "将加入" } else { "已发送" })
        };
        v_flex()
            .child(
                h_flex()
                    .mt(px(24.))
                    .mb(px(14.))
                    .gap(px(12.))
                    .flex_wrap()
                    .child(self.segments(narrow, cx))
                    .when(self.next, |d| d.child(self.picker(Picker::Preview, cx)))
                    .child(note(if self.next {
                        "沿用当前引擎和任务，使用最新保存的指令。"
                    } else {
                        "显示本次对话启动时 Peregrine 加入的指令。"
                    })),
            )
            .child(
                list.child(
                    h_flex()
                        .flex_wrap()
                        .bg(color(theme::SIDE))
                        .border_t_1()
                        .border_color(color(theme::LINE_SOFT))
                        .px(px(17.))
                        .py(px(14.))
                        .gap(px(8.))
                        .text_size(px(13.))
                        .text_color(color(theme::MUTED))
                        .child(Icon::new(IconId::Gauge).size(px(15.)))
                        .child(
                            div()
                                .id(if unsupported {
                                    "instructions-unsupported"
                                } else if snapshot.is_none() {
                                    "instructions-missing"
                                } else {
                                    "instructions-count"
                                })
                                .test_support()
                                .child(status),
                        )
                        .when(snapshot.is_some(), |d| {
                            d.child(
                                div()
                                    .ml_auto()
                                    .text_color(color(theme::TEXT))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(format!("预计占用 {total} tokens")),
                            )
                        }),
                ),
            )
            .child(note("仅展示 Peregrine 追加的内容。引擎自身的系统提示词不计入估算。"))
    }
}
fn card() -> Div {
    v_flex()
        .w_full()
        .rounded(px(14.))
        .border_1()
        .border_color(color(theme::LINE))
        .bg(color(controls::CARD))
        .overflow_hidden()
}
fn note(label: &'static str) -> Div {
    div()
        .my(px(10.))
        .mx(px(2.))
        .text_size(px(12.5))
        .line_height(px(20.))
        .text_color(color(theme::MUTED))
        .child(label)
}
fn section(label: &'static str) -> Div {
    h_flex()
        .flex_wrap()
        .mt(px(28.))
        .mb(px(8.))
        .mx(px(2.))
        .gap(px(8.))
        .text_size(px(12.5))
        .text_color(color(theme::MUTED))
        .child(label)
}
impl Render for Page {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = f32::from(window.viewport_size().width);
        let content = width
            - if width < 720. {
                56. + 126. + 32.
            } else {
                56. + 288. + 80.
            };
        let narrow = content <= 480.;
        let preview = self.preview;
        let (title, subtitle, button, icon) = if preview {
            let title = self
                .session
                .as_ref()
                .filter(|_| !self.next)
                .map(|s| s.read(cx).title().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "新对话".into());
            let project = if self.next {
                self.next_project.clone()
            } else {
                self.project(cx)
            };
            (
                "指令预览",
                format!(
                    "{title} · {} · {}",
                    self.name(project.as_deref()),
                    self.agent(cx).descriptor().label
                ),
                "返回系统指令",
                IconId::ChevronLeft,
            )
        } else {
            (
                "系统指令",
                "设定智能体的工作偏好。项目中的对话会同时使用全局指令和项目指令。".into(),
                "预览当前对话",
                IconId::Eye,
            )
        };
        v_flex()
            .id("instructions-page")
            .test_support()
            .w_full()
            .track_focus(&self.focus)
            .on_mouse_move(cx.listener(|page, event: &gpui_kit::MouseMoveEvent, window, cx| {
                if let Some(origin) = page.drag_origin {
                    if event.pressed_button == Some(MouseButton::Left) {
                        page.editor_height = (f32::from(event.position.y) - origin)
                            .clamp(116., (f32::from(window.viewport_size().height) * 0.55).max(116.));
                        cx.notify();
                    } else {
                        page.drag_origin = None;
                    }
                }
            }))
            .capture_any_mouse_up(cx.listener(|page, _: &gpui_kit::MouseUpEvent, _, _| page.drag_origin = None))
            .on_key_down(cx.listener(|page, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                if !page.preview && key.key == "s" && (key.modifiers.platform || key.modifiers.control) {
                    page.save(window, cx);
                    cx.stop_propagation();
                    window.prevent_default();
                }
            }))
            .child(
                h_flex()
                    .items_start()
                    .gap(px(14.))
                    .when(content < 500., |d| d.flex_col())
                    .child(
                        v_flex()
                            .when(content >= 500., |d| d.flex_1())
                            .min_w_0()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(22.))
                                    .line_height(px(28.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .line_height(px(20.))
                                    .text_color(color(theme::MUTED))
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        controls::small_button("instruction-preview", Some(icon), button, controls::Kind::Plain)
                            .test_support()
                            .when(content >= 500., |d| d.self_center())
                            .h(px(32.))
                            .text_size(px(13.))
                            .px(px(12.))
                            .rounded(px(9.))
                            .on_click(cx.listener(move |page, _, window, cx| page.show(!preview, window, cx))),
                    ),
            )
            .when(preview, |d| d.child(self.preview(narrow, window, cx)))
            .when(!preview, |d| {
                d.child(
                    section("自定义指令")
                        .child(div().flex_1())
                        .child("保存后对支持此功能的新对话生效"),
                )
                .child(self.edit(narrow, window, cx))
                .child(
                    section("内置指令")
                        .child(prompt::VERSION)
                        .child(div().flex_1())
                        .child(Icon::new(IconId::Lock).size(px(13.)))
                        .child("只读"),
                )
                .child(
                    card()
                        .child(self.row(
                            0,
                            "理解用户意图、使用工具、保护数据和交付结果".into(),
                            prompt::BASE.trim(),
                            "",
                            narrow,
                            window,
                            cx,
                        ))
                        .child(self.row(
                            1,
                            "根据当前引擎的工具和权限补充操作约定".into(),
                            ENGINES[self.engine].2.trim(),
                            "",
                            narrow,
                            window,
                            cx,
                        ))
                        .child(self.row(
                            3,
                            "按编程、设计、审查等任务选择对应的工作方式".into(),
                            TASKS[self.task].1.trim(),
                            "",
                            narrow,
                            window,
                            cx,
                        )),
                )
                .child(note("内置指令随 Peregrine 更新。展开可查看不同引擎和任务的指令内容。"))
            })
    }
}
