use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui_kit::component::menu::PopupMenu;
use dolina_plugin_api::{composer, ui::Surface};
use crate::plugins::{ComposerToolbar, worker::pages::{self, Target}};
use crate::task_sources as tasks;

const BAR_LIMIT: usize = 2;

#[derive(Clone)]
pub(super) enum Entry {
    Native(ComposerToolbar),
    Worker(Target),
}

impl Entry {
    fn icon(&self) -> Lucide {
        match self {
            Self::Native(entry) => entry.icon,
            Self::Worker(target) if target.view.task_source.is_some() => Lucide::Target,
            Self::Worker(target) if target.view.surface == Surface::ComposerSource => Lucide::FolderOpen,
            Self::Worker(_) => Lucide::Camera,
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Native(entry) => entry.title.into(),
            Self::Worker(target) => format!("{} · 插件「{}」", target.view.title, target.name),
        }
    }

    fn id(&self) -> String {
        match self {
            Self::Native(entry) => entry.id.into(),
            Self::Worker(target) => format!("composer-plugin-{}-{}", target.plugin, target.view.id),
        }
    }
}

fn project(pane: &Pane, session: &Session, cx: &App) -> PathBuf {
    let key = session.project();
    pane.workspace.upgrade().map_or_else(|| key.to_owned(), |workspace| workspace.read(cx).project_key(key))
}

pub(super) fn entries(pane: &Pane, session: &Session, cx: &App) -> (Vec<Entry>, Vec<Entry>) {
    let root = crate::extensions::root();
    let mut bar = Vec::new();
    let mut menu = Vec::new();
    let narrow = pane.width <= 480.;
    if session.group.is_none() && session.automation_id().is_none()
        && let Ok(library) = crate::extensions::Library::for_display(&root)
    {
        for target in pages::composer_targets_in(&library, &project(pane, session, cx), &session.extension_overrides.plugin_on) {
            let items = if !narrow && bar.len() < BAR_LIMIT && target.view.surface == Surface::ComposerButton { &mut bar } else { &mut menu };
            items.push(Entry::Worker(target));
        }
    }
    let native = crate::plugins::composer_toolbar(&root).into_iter().map(Entry::Native);
    if narrow { menu.extend(native); } else { bar.extend(native); }
    (bar, menu)
}

fn live(pane: &Pane, session: &Session, target: &Target, cx: &App) -> bool {
    session.group.is_none() && session.automation_id().is_none()
        && pages::composer_targets(&crate::extensions::root(), &project(pane, session, cx), &session.extension_overrides.plugin_on)
            .contains(target)
}

type Work = Result<Option<Effect>, String>;

enum Effect {
    DraftText(String),
    Attachments(Vec<attachments::Attachment>),
}

fn content(value: serde_json::Value, provider: String) -> Work {
    use composer::Content;
    Ok(match Content::decode(value)? {
        None => None,
        Some(Content::Text { text }) => Some(Effect::DraftText(text)),
        Some(output) => {
            let image = matches!(output, Content::Image { .. });
            let (name, data) = match output {
                Content::Image { name, data } | Content::File { name, data } => (name, data),
                Content::Text { .. } => unreachable!(),
            };
            let bytes = STANDARD.decode(data).map_err(|_| "插件附件编码无效")?;
            Some(Effect::Attachments(vec![attachments::Attachment::from_composer(name, bytes, image, provider)?]))
        }
    })
}

#[derive(Clone)]
struct Selection {
    target: Target,
    choice: Option<Choice>,
}

#[derive(Clone)]
enum Choice {
    Worker(composer::Choice),
    Task { source: Target, backend: tasks::ComposerBackend, task: Box<dolina_plugin_api::tasks::Task>, from_lookup: bool },
}

impl Choice {
    fn parts(&self) -> (String, &str, String) {
        match self {
            Self::Worker(choice) => (choice.id.clone(), &choice.title, choice.detail.clone()),
            Self::Task { task, .. } => (task.label(), &task.title, [&task.severity, &task.status, &task.updated]
                .into_iter().filter(|part| !part.is_empty()).map(String::as_str).collect::<Vec<_>>().join(" · ")),
        }
    }
}

pub(crate) struct Job {
    selection: Selection,
    cancelled: Arc<AtomicBool>,
    error: Option<String>,
}

impl Drop for Job {
    fn drop(&mut self) { self.cancelled.store(true, Ordering::Release); }
}

pub(super) struct Picker {
    session: EntityId,
    target: Target,
    input: Entity<InputState>,
    result: Option<Result<Vec<Choice>, String>>,
    selected: Option<usize>,
    cancel: Arc<AtomicBool>,
    opened: Instant,
    scroll: ScrollHandle,
    _sub: Subscription,
    source: Option<Target>,
    project: PathBuf,
    lookup: Option<tasks::Lookup>,
    lookup_result: Option<Result<tasks::LookupResults, String>>,
    lookup_choices: Vec<Choice>,
    revision: u64,
    disconnected: bool,
    go_back: FocusHandle,
}

impl Drop for Picker {
    fn drop(&mut self) { self.cancel.store(true, Ordering::Release); }
}

impl Picker {
    fn filtered(&self, cx: &App) -> Vec<&Choice> {
        let query = self.input.read(cx).value().trim().to_lowercase();
        if self.lookup.is_some() { return self.lookup_choices.iter().collect(); }
        self.result.as_ref().and_then(|result| result.as_ref().ok()).into_iter().flatten()
            .filter(|choice| {
                let (id, title, _) = choice.parts();
                query.is_empty() || if self.source.is_some() { title.to_lowercase().contains(&query) }
                    else { format!("{id} {title}").to_lowercase().contains(&query) }
            }).collect()
    }
}

impl Pane {
    fn open_composer_picker(&mut self, session: &Entity<Session>, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let project = project(self, session.read(cx), cx);
        let source = target.composer_task(&crate::extensions::root()).filter(|source| tasks::shared(&source.view));
        let disconnected = source.as_ref().is_some_and(|source| tasks::config(source, &project).is_none());
        let placeholder = if let Some(t) = &source { format!("搜索待办，或输入编号：{}", tasks::examples(t.view.task.as_ref(), 1)) } else { "搜索编号或标题…".into() };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let sub = cx.subscribe_in(&input, window, |pane, _, event, window, cx| match event {
            InputEvent::Change => {
                if let Some(picker) = &mut pane.composer_picker {
                    picker.selected = None;
                    picker.scroll.set_offset(point(px(0.), px(0.)));
                }
                pane.lookup_composer_task(false, window, cx);
            }
            InputEvent::PressEnter { secondary: false, shift: false } => {
                if let Some(index) = pane.composer_picker.as_ref().and_then(|picker| picker.selected) {
                    pane.select_composer_choice(index, window, cx);
                } else {
                    pane.lookup_composer_task(true, window, cx);
                }
            }
            _ => {}
        });
        let id = session.entity_id();
        let cancel = Arc::new(AtomicBool::new(false));
        let go_back = cx.focus_handle();
        self.composer_picker = Some(Picker { session: id, target: target.clone(), input: input.clone(),
            result: None, selected: None, cancel: cancel.clone(), opened: Instant::now(), scroll: ScrollHandle::new(), _sub: sub,
            source, project: project.clone(), lookup: None, lookup_result: None, lookup_choices: Vec::new(), revision: 0,
            disconnected, go_back: go_back.clone() });
        if disconnected { window.focus(&go_back, cx); } else { input.focus_handle(cx).focus(window, cx); }
        cx.notify();
        if disconnected { return; }
        cx.spawn_in(window, async move |owner, cx| {
            let loading = cancel.clone();
            let result = cx.background_spawn(async move {
                let root = crate::extensions::root();
                if target.view.task_source.is_some() {
                    let source = target.composer_task(&root).ok_or("请先允许此插件的任务来源")?;
                    let (backend, list) = tasks::composer_list(&target, &source, &project)?;
                    Ok(list.into_iter().map(|task| Choice::Task {
                        source: source.clone(), backend: backend.clone(), task: Box::new(task), from_lookup: false,
                    }).collect::<Vec<_>>())
                } else {
                    let value = target.composer_request(&root, "composer.list", None, loading)?;
                    Ok(composer::choices(value)?.into_iter().map(Choice::Worker).collect())
                }
            }).await;
            let _ = owner.update_in(cx, |pane, _, cx| {
                if let Some(picker) = &mut pane.composer_picker && Arc::ptr_eq(&picker.cancel, &cancel) {
                    picker.result = Some(result);
                    cx.notify();
                }
            });
        }).detach();
    }

    fn lookup_composer_task(&mut self, immediate: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = &mut self.composer_picker else { return; };
        let Some(source) = picker.source.clone() else { cx.notify(); return; };
        let lookup = tasks::Lookup::parse_for(picker.input.read(cx).value().as_ref(), source.view.task.as_ref());
        if immediate && (lookup.is_none() || picker.lookup == lookup && picker.lookup_result.as_ref().is_some_and(Result::is_ok)) { return; }
        picker.revision += 1;
        picker.lookup = lookup.clone();
        picker.lookup_result = None;
        picker.lookup_choices.clear();
        cx.notify();
        let Some(lookup) = lookup else { return; };
        let project = picker.project.clone();
        let Some(revision) = tasks::config(&source, &project).map(|config| config.revision) else {
            picker.lookup_result = Some(Err(format!("请先连接{}",source.view.title))); return;
        };
        let generation = picker.revision;
        let cancel = picker.cancel.clone();
        cx.spawn_in(window, async move |owner, cx| {
            if !immediate { cx.background_executor().timer(Duration::from_millis(300)).await; }
            if !owner.update(cx, |pane, _| pane.composer_picker.as_ref().is_some_and(|picker|
                Arc::ptr_eq(&picker.cancel, &cancel) && picker.revision == generation)).unwrap_or(false) { return; }
            let (provider, configured) = (source.clone(), revision.clone());
            let result = cx.background_spawn(async move { tasks::lookup(&source, &project, &revision, &lookup) }).await;
            let _ = owner.update_in(cx, |pane, _, cx| {
                let Some(picker) = pane.composer_picker.as_mut().filter(|picker| Arc::ptr_eq(&picker.cancel, &cancel)
                    && picker.revision == generation) else { return; };
                if let Ok(result) = &result {
                    picker.lookup_choices = result.tasks.iter().cloned().map(|task| Choice::Task {
                        source: provider.clone(), backend: tasks::ComposerBackend::Rest(configured.clone()), task: Box::new(task), from_lookup: true,
                    }).collect();
                }
                picker.lookup_result = Some(result);
                cx.notify();
            });
        }).detach();
    }

    pub(super) fn close_composer_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer_picker = None;
        self.focus_input(window, cx);
        cx.notify();
    }

    fn select_composer_choice(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = &self.composer_picker else { return; };
        let Some(session) = self.active_session().filter(|session| session.entity_id() == picker.session).cloned() else { return; };
        let Some(choice) = picker.filtered(cx).get(index).map(|choice| (*choice).clone()) else { return; };
        let target = picker.target.clone();
        self.close_composer_picker(window, cx);
        self.run_composer_job(session, Selection { target, choice: Some(choice) }, window, cx);
    }

    pub(super) fn render_composer_picker(&self, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let picker = self.composer_picker.as_ref().filter(|picker| picker.session == session.entity_id()
            && live(self, session.read(cx), &picker.target, cx))?;
        let bounds = self.composer_bounds.bounds();
        let viewport = window.viewport_size().width;
        let provider = picker.source.as_ref().map_or(picker.target.name.as_str(), |t| &t.view.title);
        let task_picker = picker.source.is_some();
        let limit = if task_picker { px((self.width - 24.).clamp(0., 540.)) } else { px(380.) };
        let width = (viewport - px(16.)).max(px(0.)).min(limit);
        let above = bounds.bottom() - px(54.);
        let rows_height = (above - px(120.)).clamp(px(72.), px(212.));
        let anchor_left = bounds.left() + px(12.);
        let left = if task_picker {
            let pane_left = bounds.center().x - px(self.width / 2.);
            anchor_left.min(pane_left + px(self.width - 12.) - width).max(pane_left + px(12.))
        } else { anchor_left };
        let origin = point(left, (above - rows_height - px(118.)).max(px(8.)));
        let opacity = entrance(Some(picker.opened).filter(|_| !cx.reduce_motion()), Duration::from_millis(160), window, cx);
        let choices = picker.filtered(cx);
        let numbered = picker.lookup.as_ref();
        let result = numbered.map(|_| picker.lookup_result.as_ref().map(|result| result.as_ref().map(|_| ()))).unwrap_or_else(||
            picker.result.as_ref().map(|result| result.as_ref().map(|_| ())));
        let unavailable = picker.lookup_result.as_ref().and_then(|result| result.as_ref().ok()).map(|result| result.unavailable.as_slice()).unwrap_or_default();
        let rows = v_flex().id("composer-plugin-choices").h(rows_height).overflow_y_scroll().track_scroll(&picker.scroll)
            .p(px(6.)).when(picker.source.is_some(), |rows| rows.child(div().px(px(8.)).pt(px(4.)).pb(px(3.))
                .text_size(px(11.5)).text_color(color(theme::FAINT)).child(if let Some(query) = numbered {
                    format!("{} · 按编号查，含已关闭", query.label(picker.source.as_ref().and_then(|t| t.view.task.as_ref())))
                } else {
                    picker.result.as_ref().and_then(|result| result.as_ref().ok()).map_or_else(|| "我的待办".into(), |rows| format!("我的待办 · {}", rows.len()))
                }))).children(choices.iter().enumerate().map(|(index, choice)| {
                let (id, title, detail) = choice.parts();
                let detail_padding = if task_picker { px(80.) } else { px(0.) };
                v_flex().id(("composer-choice", index)).test_support().role(Role::Button).tab_index(0)
                    .aria_label(format!("{id} {title}")).px(px(8.)).py(px(5.)).h(px(48.)).flex_none().rounded(px(8.))
                    .cursor_pointer().hover(|row| row.bg(color(theme::HOVER)))
                    .focus_visible(|row| row.bg(color(theme::HOVER)))
                    .when(picker.selected == Some(index), |row| row.bg(color(theme::HOVER)))
                    .child(h_flex().gap(px(8.)).text_size(px(13.)).child(div().flex_none().when(task_picker, |id| id.w(px(72.)).truncate())
                        .text_size(px(12.)).text_color(color(theme::ACCENT_TEXT)).child(id))
                        .child(div().min_w_0().truncate().child(title.to_owned())))
                    .child(div().pl(detail_padding).text_size(px(11.5)).text_color(color(theme::MUTED)).truncate().child(detail))
                    .on_click(cx.listener(move |pane, _, window, cx| pane.select_composer_choice(index, window, cx)))
                    .on_key_down(cx.listener(move |pane, event: &gpui_kit::KeyDownEvent, window, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            cx.stop_propagation();
                            pane.select_composer_choice(index, window, cx);
                        }
                    }))
            })).children(unavailable.iter().map(|(kind, issue)| h_flex().gap(px(6.)).p(px(8.)).text_size(px(12.))
                .text_color(color(theme::MUTED)).child(Icon::new(if matches!(issue, tasks::LookupIssue::Denied) { Lucide::Lock } else { Lucide::Minus }).size(px(12.)))
                .child(div().flex_none().child(format!("{} {}", crate::task_sources::kind_label(picker.source.as_ref().and_then(|t| t.view.task.as_ref()),*kind), numbered.map_or("", |query| query.id.as_str()))))
                .child(div().min_w_0().child(issue.text(provider)))))
            .when(choices.is_empty() && unavailable.is_empty(), |rows| rows.child(h_flex().id(match result {
                    None => "composer-source-loading",
                    Some(Err(_)) => "composer-source-error",
                    Some(Ok(_)) => "composer-source-empty",
                }).test_support().gap(px(8.)).p(px(8.)).text_size(px(12.5))
                .text_color(color(theme::MUTED)).when(result.is_none(), |row| row.child(running_mark(12.)))
                .child(match result {
                    None => format!("正在从{}读取…", picker.target.name),
                    Some(Err(error)) => error.clone(),
                    Some(Ok(_)) if picker.source.is_some() => format!("没有匹配的待办，输入编号可以查{provider}事项"),
                    Some(Ok(_)) => "没有匹配的事项".into(),
                })));
        let source = picker.source.clone();
        let panel = v_flex().id("composer-source-picker").test_support().role(Role::Dialog).aria_label("选择插件附件")
            .track_focus(&picker.go_back).occlude().w(width).rounded(px(12.)).border_1().border_color(color(theme::MENU_BORDER)).bg(color(theme::MENU))
            .shadow(vec![BoxShadow { color: theme::shadow(0.45, 0.12), offset: point(px(0.), px(18.)), blur_radius: px(40.), spread_radius: px(0.), inset: false }])
            .relative().top(px(4. * (1. - opacity))).opacity(opacity)
            .on_mouse_down_out(cx.listener(|pane, _, _, cx| { pane.composer_picker = None; cx.notify(); }))
            .on_action(cx.listener(|pane, _: &InputEscape, window, cx| { cx.stop_propagation(); pane.close_composer_picker(window, cx); }))
            .on_action(cx.listener(|pane, _: &MoveDown, _, cx| { cx.stop_propagation(); pane.step_composer_picker(1, cx); }))
            .on_action(cx.listener(|pane, _: &MoveUp, _, cx| { cx.stop_propagation(); pane.step_composer_picker(-1, cx); }))
            .child(h_flex().px(px(14.)).h(px(40.)).gap(px(8.)).text_size(px(13.5))
                .child(Icon::new(Lucide::Target).size(px(15.)).text_color(color(theme::ACCENT_TEXT)))
                .child(if picker.source.is_some() { picker.target.name.clone() } else { format!("从{}选一条", picker.target.name) })
                .child(div().min_w_0().truncate().text_size(px(12.)).text_color(color(theme::MUTED)).child(format!("插件「{}」提供", picker.target.name)))
                .child(div().flex_1())
                .child(Button::new("close-composer-picker").small().ghost().h(px(20.)).px(px(7.))
                    .border_1().border_color(color(theme::LINE)).rounded(px(5.)).label("esc").accessibility_label("关闭来源选择器")
                    .on_click(cx.listener(|pane, _, window, cx| pane.close_composer_picker(window, cx)))))
            .when(picker.disconnected, |panel| panel.child(v_flex().px(px(14.)).pb(px(14.)).gap(px(6.))
                .child(div().text_size(px(13.)).child(format!("还没连接{provider}")))
                .child(div().text_size(px(12.5)).text_color(color(theme::MUTED)).child("连接后可以选待办，或按编号查事项。"))
                .child(h_flex().child(Button::new("composer-source-connect").small().label("去连接")
                    .on_click(cx.listener(move |pane, _, window, cx| {
                        if let Some(source) = source.clone() {
                            pane.close_composer_picker(window, cx);
                            let _ = pane.workspace.update(cx, |workspace, cx| workspace.open_task_connection(source, window, cx));
                        }
                    }))))))
            .when(!picker.disconnected, |panel| panel.child(div().px(px(10.)).child(Input::new(&picker.input).small()
                .prefix(Icon::new(Lucide::Search).size(px(14.)).text_color(color(theme::MUTED)))))
                .child(rows).child(div().border_t_1().border_color(color(theme::MENU_BORDER)).px(px(14.)).py(px(8.))
                    .text_size(px(11.5)).text_color(color(theme::MUTED)).child("选中的一条放进草稿，不会发送")));
        Some(gpui_kit::deferred(gpui_kit::anchored().position(origin).snap_to_window_with_margin(px(8.)).child(panel))
            .with_priority(2).into_any_element())
    }

    fn step_composer_picker(&mut self, direction: isize, cx: &mut Context<Self>) {
        let Some(picker) = &mut self.composer_picker else { return; };
        let count = picker.filtered(cx).len();
        if count == 0 { return; }
        picker.selected = match picker.selected {
            None if direction > 0 => Some(0),
            Some(index) if direction < 0 => index.checked_sub(1),
            Some(index) => Some((index + 1).min(count - 1)),
            None => None,
        };
        if let Some(index) = picker.selected { picker.scroll.scroll_to_item(index + usize::from(picker.source.is_some())); }
        cx.notify();
    }

    pub(super) fn composer_menu(mut menu: PopupMenu, entries: &[Entry], session: EntityId, owner: &WeakEntity<Pane>) -> PopupMenu {
        if entries.is_empty() { return menu; }
        menu = menu.separator().label("来自插件");
        for entry in entries {
            let entry = entry.clone();
            let owner = owner.clone();
            let icon = entry.icon();
            let item = if let Entry::Worker(target) = &entry {
                let id = entry.id();
                let title = target.view.title.clone();
                let description = if target.composer_task(&crate::extensions::root()).is_some_and(|source| tasks::shared(&source.view)) {
                    format!("插件「{}」· 待办或按编号查", target.name)
                } else { format!("插件「{}」", target.name) };
                PopupMenuItem::element(move |_, _| v_flex().id(id.clone()).test_support().gap(px(2.)).py(px(3.))
                    .child(div().text_size(px(13.5)).child(title.clone()))
                    .child(div().text_size(px(12.)).text_color(color(theme::MUTED)).child(description.clone())))
                    .accessibility_label(entry.label())
            } else { PopupMenuItem::new(entry.label()) };
            menu = menu.item(item.icon(Icon::new(icon)).on_click(move |_, window, cx| {
                let (entry, owner) = (entry.clone(), owner.clone());
                window.defer(cx, move |window, cx| {
                    let _ = owner.update(cx, |pane, cx| pane.run_composer_entry(session, entry, window, cx));
                });
            }));
        }
        menu
    }

    pub(super) fn composer_button(&self, session: &Entity<Session>, entry: Entry, cx: &mut Context<Self>) -> AnyElement {
        let session_id = session.entity_id();
        let working = match &entry {
            Entry::Worker(target) => session.read(cx).composer_job.as_ref().is_some_and(|job| job.error.is_none() && job.selection.target == *target),
            _ => false,
        };
        let label = entry.label();
        let key_entry = entry.clone();
        let mut button = icon_button(entry.id(), entry.icon(), 28.).relative().test_support().role(Role::Button)
            .tab_index(0).aria_label(label.clone())
            .focus_visible(|button| button.bg(color(theme::HOVER)).text_color(color(theme::TEXT)))
            .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(label.clone()).build(window, cx))
            .on_click(cx.listener(move |pane, _, window, cx| pane.run_composer_entry(session_id, entry.clone(), window, cx)))
            .on_key_down(cx.listener(move |pane, event: &gpui_kit::KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    pane.run_composer_entry(session_id, key_entry.clone(), window, cx);
                }
            }));
        if working { button = button.opacity(0.65).child(div().absolute().bottom(px(2.)).right(px(2.)).child(running_mark(8.))); }
        button.into_any_element()
    }

    fn run_composer_entry(&mut self, id: EntityId, entry: Entry, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.active_session().filter(|session| session.entity_id() == id).cloned() else { return; };
        match entry {
            Entry::Native(entry) if crate::plugins::composer_toolbar(&crate::extensions::root()).iter().any(|live| live.id == entry.id) => (entry.run)(self, window, cx),
            Entry::Worker(target) if live(self, session.read(cx), &target, cx) && session.read(cx).composer_job.is_none() => {
                if target.view.surface == Surface::ComposerSource {
                    self.open_composer_picker(&session, target, window, cx);
                } else {
                    self.run_composer_job(session, Selection { target, choice: None }, window, cx);
                }
            }
            _ => {}
        }
    }

    fn run_composer_job(&mut self, session: Entity<Session>, selection: Selection, window: &mut Window, cx: &mut Context<Self>) {
        if !live(self, session.read(cx), &selection.target, cx) { return; }
        let project = project(self, session.read(cx), cx);
        let cancelled = Arc::new(AtomicBool::new(false));
        session.update(cx, |state, cx| {
            state.composer_job = Some(Job { selection: selection.clone(), cancelled: cancelled.clone(), error: None });
            cx.notify();
        });
        let root = crate::extensions::root();
        let expected = cancelled.clone();
        let weak_session = session.downgrade();
        cx.spawn_in(window, async move |owner, cx| {
            let worker_selection = selection.clone();
            let result = cx.background_spawn(async move {
                let Selection { target, choice } = worker_selection;
                match choice {
                    Some(Choice::Task { source, backend, task, from_lookup }) => {
                        if !target.active(&root) || target.composer_task(&root).as_ref() != Some(&source) {
                            return Err("任务来源授权已撤回".into());
                        }
                        let files = tasks::composer_detail(&target, &source, &project, &backend, &task, from_lookup)?;
                        if target.composer_task(&root).as_ref() != Some(&source) {
                            return Err("任务来源授权已撤回".into());
                        }
                        Ok(Some(Effect::Attachments(files)))
                    }
                    choice => {
                        let choice = choice.as_ref().and_then(|choice| match choice { Choice::Worker(value) => Some(value.id.as_str()), _ => None });
                        let method = if choice.is_some() { "composer.select" } else { "composer.run" };
                        let value = target.composer_request(&root, method, choice, cancelled)?;
                        content(value, target.name)
                    }
                }
            }).await;
            let _ = cx.update(|window, cx| {
                let Some(session) = weak_session.upgrade() else { return; };
                if !session.read(cx).composer_job.as_ref().is_some_and(|job| Arc::ptr_eq(&job.cancelled, &expected)) { return; }
                let applied = owner.update(cx, |pane, cx| {
                    if !live(pane, session.read(cx), &selection.target, cx) {
                        session.update(cx, |state, cx| { state.composer_job = None; cx.notify(); });
                        return;
                    }
                    if let Ok(Some(Effect::DraftText(text))) = &result {
                        if pane.active_session().map(Entity::entity_id) != Some(session.entity_id()) || pane.composer.read(cx).is_composing() {
                            session.update(cx, |state, cx| {
                                if let Some(job) = &mut state.composer_job { job.error = Some("请回到原对话并结束输入法组合，再重试".into()); }
                                cx.notify();
                            });
                            return;
                        }
                        pane.composer.update(cx, |input, cx| {
                            let end = input.value().len();
                            let prefix = if end == 0 || input.value().ends_with('\n') { "" } else { "\n" };
                            input.set_selected_range(end..end, cx);
                            input.insert(format!("{prefix}{text}"), window, cx);
                        });
                    }
                    let added = result.as_ref().is_ok_and(Option::is_some);
                    session.update(cx, |state, cx| {
                        match result {
                            Ok(effect) => {
                                state.composer_job = None;
                                if let Some(Effect::Attachments(files)) = effect {
                                    if files.first().is_some_and(|file| file.task_link().is_some()) {
                                        attachments::Attachment::merge_task_draft(&mut state.draft_attachments, files);
                                    } else {
                                        Self::append_draft_attachments(state, files, cx);
                                    }
                                }
                            }
                            Err(error) => if let Some(job) = &mut state.composer_job { job.error = Some(error); },
                        }
                        cx.notify();
                    });
                    if added { window.push_notification("已放进草稿，确认后再发送", cx); }
                });
                if applied.is_err() {
                    session.update(cx, |state, cx| { state.composer_job = None; cx.notify(); });
                }
            });
        }).detach();
    }

    pub(super) fn composer_job_row(&self, session: &Entity<Session>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let job = session.read(cx).composer_job.as_ref()?;
        let error = job.error.clone();
        let dismiss = session.clone();
        let retry = session.clone();
        let selection = job.selection.clone();
        let title = if error.is_some() { format!("{}没成功", selection.target.view.title) } else { selection.target.name.clone() };
        let body = error.clone().unwrap_or_else(|| format!("正在{}…", selection.target.view.title.trim_end_matches('…')));
        Some(v_flex().gap(px(4.)).pb(px(6.))
            .child(v_flex().relative().w(px(196.)).h(px(64.)).px(px(10.)).justify_center().gap(px(3.))
                .rounded(px(10.)).border_1().bg(color(theme::RAISED_2))
                .border_color(if error.is_some() { alpha(theme::RED, 0.5) } else { color(theme::LINE) })
                .child(h_flex().gap(px(6.)).text_size(px(12.))
                    .child(if error.is_some() { Icon::new(Lucide::TriangleAlert).size(px(13.)).text_color(color(theme::RED)).into_any_element() }
                        else { running_mark(12.).into_any_element() })
                    .child(div().flex_1().min_w_0().truncate().child(title))
                    .when(error.is_some(), |row| row.child(Button::new("composer-retry").ghost().text_size(px(11.5)).label("重试")
                        .on_click(cx.listener(move |pane, _, window, cx| pane.run_composer_job(retry.clone(), selection.clone(), window, cx))))))
                .child(div().truncate().text_size(px(11.)).text_color(color(theme::MUTED)).child(body))
                .child(div().absolute().top(px(-8.)).right(px(-6.)).child(Button::new("composer-cancel").ghost()
                    .size(px(22.)).icon(Icon::new(Lucide::X)).accessibility_label("取消插件操作")
                    .on_click(cx.listener(move |pane, _, window, cx| {
                        dismiss.update(cx, |session, cx| { session.composer_job = None; cx.notify(); });
                        pane.focus_input(window, cx);
                    })))))
            .child(div().text_size(px(12.)).text_color(color(if error.is_some() { theme::ORANGE } else { theme::MUTED }))
                .child(if error.is_some() { "插件没放进内容：点「重试」，或移除后再发送" } else { "插件放好内容后才能发送 · 点 × 取消" }))
            .into_any_element())
    }
}
