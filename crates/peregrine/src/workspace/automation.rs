use super::*;
use crate::automation::{self as tasks, Journal, Plan, Repeat, Run, RunStatus};
use crate::model_settings::menu::{self, Entry, Highlight, Item};
use crate::widgets::{plain_button, primary_button};
use agent_core::{ConversationId, ConversationMeta, now_ms};
use chrono::{NaiveTime, Timelike as _};
use gpui_kit::TestSupportExt as _;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    dialog::{Dialog, DialogEntrance},
    input::{Input, InputState, Textarea, TextareaState},
};

const EDITOR_CONTEXT: &str = "PeregrineAutomationEditor";
const EDITOR_INPUT_CONTEXT: &str = "PeregrineAutomationEditor > Input";
const HISTORY_CONTEXT: &str = "PeregrineAutomationHistory";
const TIME_CONTEXT: &str = "PeregrineAutomationTime";
actions!(peregrine, [AutomationNextField, AutomationPreviousField, AutomationSave,
    TimePrevious, TimeNext, TimeHour, TimeMinute, TimeAccept]);

pub(super) fn key_bindings() -> [KeyBinding; 16] {
    let save = if cfg!(target_os = "macos") { "cmd-enter" } else { "ctrl-enter" };
    [
        KeyBinding::new("tab", AutomationNextField, Some(EDITOR_CONTEXT)),
        KeyBinding::new("shift-tab", AutomationPreviousField, Some(EDITOR_CONTEXT)),
        KeyBinding::new("tab", AutomationNextField, Some(EDITOR_INPUT_CONTEXT)),
        KeyBinding::new("shift-tab", AutomationPreviousField, Some(EDITOR_INPUT_CONTEXT)),
        KeyBinding::new("tab", AutomationNextField, Some(HISTORY_CONTEXT)),
        KeyBinding::new("shift-tab", AutomationPreviousField, Some(HISTORY_CONTEXT)),
        KeyBinding::new(save, AutomationSave, Some(EDITOR_CONTEXT)),
        KeyBinding::new(save, AutomationSave, Some(EDITOR_INPUT_CONTEXT)),
        KeyBinding::new("up", TimePrevious, Some(TIME_CONTEXT)),
        KeyBinding::new("down", TimeNext, Some(TIME_CONTEXT)),
        KeyBinding::new("left", TimeHour, Some(TIME_CONTEXT)),
        KeyBinding::new("right", TimeMinute, Some(TIME_CONTEXT)),
        KeyBinding::new("shift-tab", TimeHour, Some(TIME_CONTEXT)),
        KeyBinding::new("tab", TimeMinute, Some(TIME_CONTEXT)),
        KeyBinding::new("enter", TimeAccept, Some(TIME_CONTEXT)),
        KeyBinding::new("space", TimeAccept, Some(TIME_CONTEXT)),
    ]
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum Filter { #[default] All, Enabled, Paused }

impl Filter {
    fn accepts(self, plan: &Plan) -> bool {
        match self { Self::All => true, Self::Enabled => plan.enabled, Self::Paused => !plan.enabled }
    }
}

pub(super) struct Automation {
    pub(super) opened: Option<Instant>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    filter: Filter,
    journal: Option<Journal>,
    previous_tick: Option<Instant>,
    folder: Option<PathBuf>,
    _lease: Option<std::fs::File>,
}

impl Automation {
    pub(super) fn owns_data(&self) -> bool { self._lease.is_some() }
    pub(super) fn busy(&self) -> bool { self.journal.as_ref().is_some_and(|journal| journal.runs.iter().any(|run| run.status == RunStatus::Running)) }
    pub(super) fn new(focus: FocusHandle, on_disk: bool, window: &mut Window, cx: &mut App) -> Self {
        let folder = on_disk.then(crate::host::data_dir);
        let (journal, lease) = if let Some(dir) = &folder {
            match tasks::lease(dir).and_then(|lease| Ok((Journal::load(dir)?, lease))) {
                Ok((journal, lease)) => (Some(journal), Some(lease)),
                Err(error) => {
                    window.push_notification(format!("无法启用自动化：{error}"), cx);
                    (None, None)
                }
            }
        } else { (Some(Journal::default()), None) };
        Self { opened: None, focus, scroll: ScrollHandle::new(), filter: Filter::All, journal, previous_tick: None, folder, _lease: lease }
    }
}

impl Workspace {
    pub(super) fn start_automation_timer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                if this.update_in(cx, |this, window, cx| this.automation_tick(window, cx)).is_err() { break; }
                cx.background_executor().timer(tasks::POLL).await;
            }
        }).detach();
    }

    pub(super) fn show_automation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings = None;
        self.overview.hide();
        self.close_project_card(cx);
        self.project_menu_open = None;
        self.automation.opened = Some(Instant::now());
        self.automation.scroll.set_offset(point(px(0.), px(0.)));
        window.focus(&self.automation.focus, cx);
        cx.notify();
    }

    pub(super) fn close_automation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.automation.opened.take().is_some() {
            self.read_visible_sessions(cx);
            self.focus_pane(self.focused, true, window, cx);
            cx.notify();
        }
    }

    fn auto_save(&mut self, next: Journal, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(folder) = &self.automation.folder && let Err(error) = next.save(folder) {
            window.push_notification(format!("无法保存自动化：{error}"), cx);
            return false;
        }
        self.automation.journal = Some(next);
        cx.notify();
        true
    }

    fn automation_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tick = Instant::now();
        let previous = self.automation.previous_tick.replace(tick);
        let now = now_ms();
        let Some(mut next) = self.automation.journal.clone() else { return; };
        let mut restore = Vec::new();
        if previous.is_none() {
            for run in &mut next.runs {
                if run.status == RunStatus::Running {
                    run.status = RunStatus::Failed;
                    run.detail = "Peregrine 在运行结束前退出；未自动重试。".into();
                }
                if run.status == RunStatus::Failed && !run.handled { restore.extend(run.chat); }
            }
        }
        let live = previous.is_some_and(|last| {
            let monotonic = tick.duration_since(last).as_millis() as u64;
            monotonic <= 10_000 && now.saturating_sub(next.checked) <= monotonic.saturating_add(750)
        });
        let due = next.due(now, live);
        let mut pending = Vec::new();
        for (plan, at, on_time) in due {
            if on_time && !next.running(plan.id) && !pending.iter().any(|(id, _)| *id == plan.id) {
                pending.push((plan.id, at));
            } else {
                next.runs.push(Run { task: plan.id, at, manual: false, status: RunStatus::Skipped, chat: None, handled: false,
                    detail: if on_time { "上一次运行尚未结束；不补跑。" } else { "到点时应用未运行、电脑休眠或调度不可用；不补跑。" }.into() });
            }
        }
        if previous.is_none() || !pending.is_empty() || next.runs.len() != self.automation.journal.as_ref().unwrap().runs.len() {
            if !self.auto_save(next, window, cx) {
                if previous.is_none() { self.automation.previous_tick = None; }
                return;
            }
        }
        for chat in restore { self.track_automation_chat(chat, false, window, cx); }
        for (job, at) in pending {
            if !self.start_automation(job, at, false, window, cx) { return; }
        }
        if let Some(journal) = self.automation.journal.as_mut() {
            journal.checked = now;
        }
        if self.automation.opened.is_some() { cx.notify(); }
    }

    fn track_automation_chat(&mut self, id: ConversationId, unread: bool, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<Session>> {
        if let Some(existing) = self.open_sessions.iter().find(|session| session.read(cx).conversation_id() == Some(id)) {
            return Some(existing.clone());
        }
        let meta = store::conversation_store().load(id).ok()?;
        if meta.archived_at().is_some() { return None; }
        let agent = AgentKind::from_id(&meta.agent)?;
        let summary = SessionSummary::from_record(meta);
        let session = cx.new(|cx| {
            let mut state = Session::open(&summary, agent, Vec::new(), cx);
            state.unread = unread;
            state
        });
        self.track(&session, window, cx);
        self.remember_summary(&session, cx);
        Some(session)
    }

    fn start_automation(&mut self, id: u64, at: u64, manual: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(mut journal) = self.automation.journal.clone() else { return false; };
        let Some(plan) = journal.plans.iter().find(|plan| plan.id == id).cloned() else { return false; };
        if journal.running(id) || (!manual && !plan.enabled) { return false; }
        let Some(agent @ (AgentKind::Pi | AgentKind::Codex)) = AgentKind::from_id(&plan.agent) else { return false; };
        let mut chat = ConversationMeta::new(plan.name.clone(), self.project_key(&plan.project), plan.project.clone(), plan.agent.clone(), now_ms());
        chat.automation = Some(id);
        journal.runs.push(Run { task: id, at, manual, status: RunStatus::Running, detail: String::new(), chat: Some(chat.id), handled: false });
        if !self.auto_save(journal, window, cx) { return false; }
        let chat_id = chat.id;
        if let Err(error) = store::conversation_store().create(&chat) {
            self.finish_automation(chat_id, Err(format!("无法创建运行对话：{error}")), window, cx);
            return true;
        }
        let host = cx.global::<AgentHost>();
        let runtime = host.get(agent);
        let execution = runtime.binary.clone().filter(|_| host.usable(agent));
        let model = runtime.default_model.clone();
        let error = if !self.project_dirs().contains(&plan.project) || !plan.project.is_dir() { Some("项目目录不可用。请编辑计划并重新选择项目。".to_owned()) }
            else if execution.is_none() { Some(format!("{} 未就绪。请在「设置 → 智能体」检查启用状态和账号。", agent.descriptor().label)) }
            else { None };
        if let Some(error) = error {
            self.finish_automation(chat_id, Err(error), window, cx);
        } else if let Some(program) = execution {
            cx.spawn_in(window, async move |owner, cx| {
                let executor = cx.background_executor().clone();
                let result = cx.background_spawn(tasks::execute(tasks::Execution { agent, program, plan, chat: chat_id, model }, executor)).await;
                owner.update_in(cx, |this, window, cx| this.finish_automation(chat_id, result, window, cx)).ok();
            }).detach();
        }
        true
    }

    fn finish_automation(&mut self, chat: ConversationId, result: Result<String, String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut next) = self.automation.journal.clone() else { return; };
        let Some(run) = next.runs.iter_mut().find(|run| run.chat == Some(chat)) else { return; };
        let succeeded = result.is_ok();
        run.status = if succeeded { RunStatus::Complete } else { RunStatus::Failed };
        run.detail = result.unwrap_or_else(|reason| reason);
        let title = next.plans.iter().find(|plan| plan.id == run.task).map_or("自动化", |plan| plan.name.as_str()).to_owned();
        let exists = store::conversation_store().load(chat).is_ok();
        if !exists { run.chat = None; }
        if !self.auto_save(next.clone(), window, cx) {
            self.automation.journal = Some(next);
            cx.notify();
        }
        let session = exists.then(|| self.track_automation_chat(chat, succeeded, window, cx)).flatten();
        let (state, glyph) = if succeeded { ("运行完成", Lucide::CircleCheck) } else { ("运行失败", Lucide::CircleAlert) };
        if let Some(session) = session { self.notify_session(&session, format!("「{title}」{state} · 打开对话"), glyph, window, cx); }
        else { window.push_notification(format!("「{title}」{state}；详见运行记录"), cx); }
    }

    pub(super) fn ack_automation(&mut self, chat: ConversationId, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut next) = self.automation.journal.clone() else { return; };
        if let Some(run) = next.runs.iter_mut().find(|run| run.chat == Some(chat)) {
            run.handled = true;
            if self.auto_save(next, window, cx) {
                session.update(cx, |session, cx| session.acknowledge_automation(cx));
            }
        }
    }

    pub(super) fn automation_alert(&self, cx: &App) -> bool {
        self.automation.journal.as_ref().is_some_and(|journal| journal.runs.iter().any(|run|
            run.status == RunStatus::Failed && !run.handled && run.chat.is_none_or(|chat|
                !self.open_sessions.iter().any(|session| session.read(cx).conversation_id() == Some(chat) && session.read(cx).archived())
                && !self.projects.iter().flat_map(|project| &project.sessions).any(|summary| summary.id() == Some(chat) && summary.archived()))))
    }

    fn set_auto_enabled(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut next) = self.automation.journal.clone() else { return; };
        let Some(plan) = next.plans.iter_mut().find(|plan| plan.id == id) else { return; };
        plan.enabled = !plan.enabled;
        plan.since = now_ms();
        if plan.enabled && (!self.project_dirs().contains(&plan.project) || !plan.project.is_dir()) {
            window.push_notification("无法启用：请先在「编辑任务」里选择可用项目", cx);
            return;
        }
        let turned_on = plan.enabled;
        if self.auto_save(next, window, cx) {
            window.push_notification(if turned_on { "已启用计划" } else { "已暂停计划；已有记录保留" }, cx);
        }
    }

    fn open_automation_chat(&mut self, id: ConversationId, window: &mut Window, cx: &mut Context<Self>) {
        match store::conversation_store().load(id) {
            Ok(meta) => self.open_stored(&SessionSummary::from_record(meta), window, cx),
            Err(error) => window.push_notification(format!("无法打开运行对话：{error}"), cx),
        }
    }

    pub(super) fn render_automation(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let narrow = window.viewport_size().width <= px(640.);
        let compact = window.viewport_size().width <= px(900.);
        let rail = self.render_rail(window, cx).into_any_element();
        let enter = settings::fade(self.automation.opened, window, cx);
        let mut content = v_flex().w_full().max_w(px(1000.)).mx_auto()
            .px(px(if narrow { 14. } else if compact { 24. } else { 40. }))
            .pt(px(if compact { 48. } else { 60. })).pb(px(if narrow { 28. } else if compact { 40. } else { 64. })).opacity(enter)
            .child(h_flex().flex_wrap().justify_between().gap(px(16.)).child(
                v_flex().gap(px(6.)).child(page_title("自动化"))
                    .child(muted("把要反复做的事设成计划，运行结果都留在这里。").text_size(px(13.5)).line_height(px(21.))))
                .child(primary_button("auto-new", "").gap(px(0.)).child(Icon::new(Lucide::Plus).size(px(14.)).mr(px(6.))).child("新建自动化")
                    .test_support().role(Role::Button).tab_index(0)
                    .aria_label("新建自动化").on_click(cx.listener(|this, _, window, cx| this.edit_automation(None, window, cx)))))
            .child(policy("在本机按时运行 · 只读", "Peregrine 打开且电脑唤醒时才会执行；错过的记为「已跳过」，不补跑。每次运行新建独立对话，不会往已有对话发消息。").mt(px(24.)));
        if let Some(journal) = &self.automation.journal {
            let filters = [(Filter::All, "全部"), (Filter::Enabled, "已启用"), (Filter::Paused, "已暂停")];
            let tabs = h_flex().mt(px(26.)).mb(px(10.)).gap(px(6.)).children(filters.into_iter().enumerate().map(|(index, (filter, label))| {
                let selected = self.automation.filter == filter;
                let count = journal.plans.iter().filter(|plan| filter.accepts(plan)).count();
                h_flex().id(("auto-filter", index)).tab_index(0).role(Role::Button).aria_label(label)
                    .gap(px(7.)).px(px(10.)).h(px(30.)).border_1().rounded(px(7.))
                    .border_color(alpha(theme::ACCENT, if selected { 0.25 } else { 0. }))
                    .bg(alpha(theme::ACCENT, if selected { 0.10 } else { 0. }))
                    .text_color(color(if selected { theme::ACCENT_TEXT } else { theme::MUTED })).text_size(px(12.5))
                    .hover(|style| style.bg(color(theme::RAISED))).cursor_pointer().child(label)
                    .child(div().px(px(6.)).rounded(px(5.)).bg(color(theme::RAISED_2)).text_size(px(11.5))
                        .line_height(px(16.)).text_color(color(theme::MUTED)).child(count.to_string()))
                    .on_click(cx.listener(move |this, _, _, cx| { this.automation.filter = filter; cx.notify(); }))
            }));
            let rows = journal.plans.iter().filter(|plan| self.automation.filter.accepts(plan))
                .enumerate().map(|(index, plan)| self.render_auto_row(plan, journal, index, narrow, window, cx)).collect::<Vec<_>>();
            let list = v_flex().rounded(px(14.)).bg(color(theme::LANE)).border_1().border_color(color(theme::LINE_SOFT));
            let list = if rows.is_empty() {
                let empty = journal.plans.is_empty();
                list.child(v_flex().items_center().gap(px(9.)).py(px(40.)).px(px(16.)).text_center()
                    .child(clock_tile(40.)).child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD)
                        .child(if empty { "还没有自动化" } else { "该状态下没有任务" }))
                    .child(muted(if empty { "选择项目、Agent 与运行时间，创建第一个定时任务。" } else { "切回「全部」查看其他任务。" }))
                    .when(empty, |body| body.child(plain_button("auto-new-empty", "新建自动化").tab_index(0).role(Role::Button)
                        .on_click(cx.listener(|this, _, window, cx| this.edit_automation(None, window, cx))))))
            } else {
                list.when(!narrow, |list| list.child(h_flex().px(px(16.)).py(px(12.)).gap(px(16.))
                    .rounded_t(px(13.)).bg(color(theme::RAISED)).text_size(px(12.)).line_height(px(16.)).text_color(color(theme::FAINT))
                    .child(div().flex_1().child("任务")).child(div().w(plan_column(window.viewport_size().width)).child("计划"))
                    .child(div().flex_none().w(px(62.)))))
                    .children(rows)
            };
            content = content.child(tabs).child(list);
        } else {
            content = content.child(policy("自动化配置无法读取", "为保护已有计划，未启动调度，也不会覆盖已有记录。").mt(px(24.)));
        }
        qa_resize_root(h_flex()).key_context(CONTEXT).size_full().relative().bg(color(theme::MAIN)).text_color(color(theme::TEXT))
            .on_action(cx.listener(|this, _: &OpenOverview, window, cx| this.show_overview(window, cx)))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| this.open_agent_settings(window, cx)))
            .child(rail).child(div().id("automation-page").test_support().track_focus(&self.automation.focus)
                .flex_1().h_full().min_w_0().overflow_y_scroll().track_scroll(&self.automation.scroll).child(content))
            .children(self.render_session_toasts(window, cx)).into_any_element()
    }

    fn render_auto_row(&self, plan: &Plan, journal: &Journal, index: usize, narrow: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let id = plan.id;
        let running = journal.running(id);
        let issue = journal.runs.iter().any(|run| run.task == id && run.status == RunStatus::Failed && !run.handled);
        let agent = AgentKind::from_id(&plan.agent);
        let identity = h_flex().flex_1().min_w_0().gap(px(8.)).child(clock_tile(34.)).child(v_flex().min_w_0().gap(px(5.))
            .child(h_flex().min_w_0().flex_wrap().gap(px(8.))
                .child(div().id(("auto-history", id)).test_support().role(Role::Button).aria_label(plan.name.clone()).tab_index(0).min_w_0()
                    .cursor_pointer().hover(|style| style.text_color(color(theme::ACCENT_TEXT)))
                    .text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(plan.name.clone())
                    .on_click(cx.listener(move |this, _, window, cx| this.automation_history(id, window, cx))))
                .child(plan_badge(plan.enabled))
                .when(issue, |name| name.child(pill("上次失败", theme::RED))))
            .child(h_flex().flex_wrap().gap(px(6.)).text_color(color(theme::MUTED)).text_size(px(12.))
                .child(Icon::new(Lucide::Folder).size(px(12.)).text_color(color(theme::FAINT))).child(self.project_title(&plan.project))
                .child("·").children(agent.map(|agent| agents::mark(agent.setup(), 16.)))
                .child(agent.map_or("不可用", |agent| agent.descriptor().label)).child("·").child("只读")));
        let times = v_flex().gap(px(4.)).text_size(px(13.)).text_color(color(theme::TEXT_2)).child(plan.schedule())
            .child(div().text_size(px(12.)).text_color(color(if plan.enabled && !running { theme::MUTED } else { theme::FAINT }))
                .child(if running { crate::widgets::running_label(("automation-sweep", id), "正在运行…") }
                    else { div().child(if plan.enabled { plan.next_label(now_ms()) } else { "已暂停 · 不会运行".into() }).into_any_element() }));
        let label = if running { "正在运行…" } else { "立即运行" };
        let buttons = h_flex().flex_none().w(px(62.)).gap(px(4.)).justify_end()
            .child(h_flex().id(("auto-run", id)).test_support().tab_index(0).role(Role::Button)
                .aria_label(format!("{label} {}", plan.name)).size(px(28.)).justify_center().rounded(px(7.))
                .text_color(color(theme::MUTED)).focus_visible(|style| style.bg(color(theme::HOVER)))
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(label).build(window, cx))
                .when(running, |button| button.child(running_mark(14.)))
                .when(!running, |button| button.cursor_pointer().hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT)))
                    .child(Icon::new(Lucide::Play).size(px(14.))).on_click(cx.listener(move |this, _, window, cx| {
                        this.start_automation(id, now_ms(), true, window, cx);
                    }))))
            .child(self.auto_row_menu(plan, running, window, cx));
        let row = v_flex().id(("automation-row", id)).test_support().px(px(if narrow { 12. } else { 16. })).py(px(12.))
            .when(index > 0 || !narrow, |row| row.border_t_1().border_color(color(theme::LINE_SOFT)));
        if narrow {
            row.gap(px(8.)).child(h_flex().gap(px(12.)).child(identity).child(buttons))
                .child(times.pl(px(42.))).into_any_element()
        } else {
            row.min_h(px(88.)).justify_center().child(h_flex().gap(px(16.)).child(identity)
                .child(times.flex_none().w(plan_column(window.viewport_size().width))).child(buttons)).into_any_element()
        }
    }

    fn auto_row_menu(&self, plan: &Plan, running: bool, window: &mut Window, cx: &mut Context<Self>) -> Popover {
        let id = plan.id;
        let owner = cx.entity().downgrade();
        let entry = |label, glyph, action: fn(&mut Workspace, u64, &mut Window, &mut Context<Workspace>)| {
            let owner = owner.clone();
            Entry::Item(Item::new(label, glyph, move |window, cx| {
                owner.update(cx, |this, cx| action(this, id, window, cx)).ok();
            }))
        };
        let delete = if running { Entry::Item(Item::disabled("删除计划…", Lucide::Trash, "等待当前运行结束")) }
        else {
            let owner = owner.clone();
            Entry::Item(Item::new("删除计划…", Lucide::Trash, move |window, cx| {
                owner.update(cx, |this, cx| this.delete_automation(id, window, cx)).ok();
            }).danger())
        };
        let focus = window.use_keyed_state(("auto-menu-focus", id), cx, |_, cx| cx.focus_handle()).read(cx).clone();
        let highlight = window.use_keyed_state(("auto-menu-hi", id), cx, |_, _| Highlight::tabbable()).read(cx).clone();
        menu::action_menu(("auto-menu", id), &focus, &highlight, move |open| {
            icon_button(("auto-more", id), Lucide::Ellipsis, 28.).test_support().role(Role::Button).tab_index(0)
                .aria_label("更多操作").aria_expanded(open).into_any_element()
        }, vec![
            entry("编辑任务…", Lucide::Pencil, |this, id, window, cx| this.edit_automation(Some(id), window, cx)),
            entry(if plan.enabled { "暂停计划" } else { "启用计划" }, if plan.enabled { Lucide::Pause } else { Lucide::Play }, Workspace::set_auto_enabled),
            entry("查看运行记录", Lucide::Clock, Workspace::automation_history), Entry::Sep, delete,
        ])
    }

    fn edit_automation(&mut self, id: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(journal) = &self.automation.journal else { return; };
        let existing = id.and_then(|id| journal.plans.iter().find(|plan| plan.id == id)).cloned();
        let projects: Vec<_> = self.project_choices().into_iter().filter(|(_, path)| path.is_dir()).collect();
        if projects.is_empty() {
            window.push_notification("请先从对话侧栏打开一个项目文件夹", cx);
            return;
        }
        let selection = Rc::new(FormSelection {
            project: Cell::new(existing.as_ref().and_then(|plan| projects.iter().position(|(_, path)| path == &plan.project))),
            agent: Cell::new(if existing.as_ref().is_some_and(|plan| plan.agent == "codex") { 1 } else { 0 }),
            repeat: Cell::new(existing.as_ref().and_then(|plan| Repeat::ALL.iter().position(|repeat| *repeat == plan.repeat)).unwrap_or(1)),
            weekday: Cell::new(existing.as_ref().map_or(0, |plan| plan.weekday.min(6) as usize)),
        });
        if existing.is_none() { selection.project.set(Some(0)); }
        let name = cx.new(|cx| InputState::new(window, cx)
            .default_value(existing.as_ref().map_or("", |plan| plan.name.as_str()).to_owned())
            .placeholder("例如：晨间改动摘要"));
        let prompt = cx.new(|cx| TextareaState::new(window, cx).placeholder("告诉 Agent 每次要检查什么、结果怎么写。"));
        prompt.update(cx, |prompt, cx| prompt.set_value(existing.as_ref().map_or("", |plan| plan.prompt.as_str()).to_owned(), window, cx));
        let time = cx.new(|cx| InputState::new(window, cx).placeholder("09:30").default_value(
            existing.as_ref().map_or_else(|| "09:30".into(), |plan| plan.time.format("%H:%M").to_string())));
        let project_names = projects.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>();
        let owner = cx.entity().downgrade();
        let form = Rc::new(AutoForm { name: name.clone(), prompt, time, selection });
        let save = Rc::new(move |form: &AutoForm, window: &mut Window, cx: &mut App| {
            let name = form.name.read(cx).value();
            let prompt = form.prompt.read(cx).value();
            let time = form.time.read(cx).value();
            let Some((_, project)) = form.selection.project.get().and_then(|index| projects.get(index)) else { return; };
            if name.trim().is_empty() || prompt.trim().is_empty() || name.chars().count() > 80 || prompt.chars().count() > 8000 {
                window.push_notification("请输入任务名称（最多 80 字）和任务说明（最多 8000 字）", cx);
                return;
            }
            let Ok(time) = chrono::NaiveTime::parse_from_str(&time, "%H:%M") else {
                window.push_notification("时间请使用 24 小时格式，例如 09:30", cx);
                return;
            };
            let _ = owner.update(cx, |this, cx| {
                let Some(mut next) = this.automation.journal.clone() else { return; };
                let previous = id.and_then(|id| next.plans.iter().position(|plan| plan.id == id));
                if id.is_some() && previous.is_none() { return; }
                if previous.is_none() { next.sequence += 1; }
                let repeat = Repeat::ALL[form.selection.repeat.get()];
                let weekday = form.selection.weekday.get() as u8;
                let since = previous.and_then(|index| {
                    let old = &next.plans[index];
                    (old.time == time && old.repeat == repeat && old.weekday == weekday).then_some(old.since)
                }).unwrap_or_else(now_ms);
                let plan = Plan { id: id.unwrap_or(next.sequence), name: name.trim().to_owned(),
                    project: project.clone(), agent: ["pi", "codex"][form.selection.agent.get()].to_owned(),
                    repeat, weekday, time, prompt: prompt.trim().to_owned(),
                    enabled: previous.is_some_and(|index| next.plans[index].enabled), since };
                if let Some(index) = previous { next.plans[index] = plan; }
                else { next.plans.insert(0, plan); }
                if this.auto_save(next, window, cx) {
                    if id.is_none() { this.automation.filter = Filter::All; }
                    window.close_dialog(cx);
                    window.push_notification(if id.is_some() { "已保存修改" } else { "已保存为暂停，可从任务菜单启用" }, cx);
                }
            });
        });
        let save_focus = cx.focus_handle().tab_index(0);
        let cancel_focus = cx.focus_handle().tab_index(0);
        let menu_focus: [FocusHandle; 4] = std::array::from_fn(|_| cx.focus_handle());
        let select_focus: [FocusHandle; 4] = std::array::from_fn(|_| cx.focus_handle().tab_index(0));
        let highlight: [Highlight; 4] = std::array::from_fn(|_| Highlight::tabbable());
        let scroll = ScrollHandle::new();
        let clock = TimePicker::new(cx);
        window.open_dialog(cx, move |dialog, window, cx| {
            let can_save = !form.name.read(cx).value().trim().is_empty() && !form.prompt.read(cx).value().trim().is_empty()
                && !form.time.read(cx).value().trim().is_empty() && form.selection.project.get().is_some();
            let ok_button = save.clone();
            let ok_form = form.clone();
            let shortcut = save.clone();
            let shortcut_form = form.clone();
            let enter_save = save_focus.clone();
            let enter_cancel = cancel_focus.clone();
            let controls = |key, label, labels: Vec<String>, selected, set: Rc<dyn Fn(usize)>| {
                field(label).child(choice(key, labels, selected, set, &select_focus[key], &menu_focus[key], &highlight[key]))
            };
            let selections = form.selection.clone();
            let project = controls(0, "项目", project_names.clone(), selections.project.get(), Rc::new(move |index| selections.project.set(Some(index))));
            let selections = form.selection.clone();
            let agent = controls(1, "Agent", vec!["pi".into(), "Codex".into()], Some(selections.agent.get()), Rc::new(move |index| selections.agent.set(index)));
            let selections = form.selection.clone();
            let repeat = controls(2, "重复", Repeat::ALL.map(|repeat| repeat.label().to_owned()).to_vec(),
                Some(selections.repeat.get()), Rc::new(move |index| selections.repeat.set(index)));
            let selections = form.selection.clone();
            let weekly = Repeat::ALL[selections.repeat.get()] == Repeat::Weekly;
            let day = controls(3, "星期", tasks::DAY_NAMES.map(str::to_owned).to_vec(), Some(selections.weekday.get()),
                Rc::new(move |index| selections.weekday.set(index)));
            let stacked = window.viewport_size().width <= px(430.);
            let time = field("时间 · 本机时区").child(auto_input(&form.time, "时间 · 本机时区", window, cx)
                .pr(px(8.)).child(clock.render(&form.time)));
            let pair = |first, second| if stacked { v_flex().child(first).child(second) }
                else { h_flex().items_start().gap(px(10.)).child(first).child(second) };
            let click_form = form.clone();
            let click_save = save.clone();
            let tab_scroll = scroll.clone();
            let mut tab_order = vec![(form.name.read(cx).focus_handle(cx), 2),
                (select_focus[0].clone(), 3), (select_focus[1].clone(), 3),
                (select_focus[2].clone(), 4), (form.time.read(cx).focus_handle(cx), 4), (clock.trigger.clone(), 4)];
            if weekly { tab_order.push((select_focus[3].clone(), 5)); }
            let after_schedule = if weekly { 6 } else { 5 };
            tab_order.push((form.prompt.read(cx).focus_handle(cx), after_schedule));
            tab_order.push((cancel_focus.clone(), after_schedule + 2));
            if can_save { tab_order.push((save_focus.clone(), after_schedule + 2)); }
            let navigate = Rc::new(move |backwards, window: &mut Window, cx: &mut App| {
                let current = tab_order.iter().position(|(focus, _)| focus.is_focused(window));
                let (target, index) = &tab_order[next_tab(current, tab_order.len(), backwards)];
                cx.stop_propagation();
                window.focus(target, cx);
                tab_scroll.scroll_to_item(*index);
                window.refresh();
            });
            let backwards = navigate.clone();
            let prompt_focused = form.prompt.read(cx).focus_handle(cx).is_focused(window);
            dialog_base(dialog, window).on_ok(move |_, window, cx| {
                if enter_save.is_focused(window) && can_save { ok_button(&ok_form, window, cx); }
                else if enter_cancel.is_focused(window) { window.close_dialog(cx); }
                false
            }).child(dialog_body(window).id("automation-editor").test_support().key_context(EDITOR_CONTEXT).track_scroll(&scroll)
                .on_action(move |_: &AutomationNextField, window, cx| navigate(false, window, cx))
                .on_action(move |_: &AutomationPreviousField, window, cx| backwards(true, window, cx))
                .on_action(move |_: &AutomationSave, window, cx| {
                    cx.stop_propagation();
                    if can_save { shortcut(&shortcut_form, window, cx); }
                })
                .child(dialog_title(if id.is_some() { Lucide::Pencil } else { Lucide::Clock }, if id.is_some() { "编辑自动化" } else { "新建自动化" }))
                .child(muted("设定什么时候运行、用哪个 Agent，以及要它做什么。").mt(px(8.)).text_size(px(13.)).line_height(px(18.)))
                .child(field("任务名称").child(auto_input(&form.name, "任务名称", window, cx)))
                .child(pair(project, agent)).child(pair(repeat, time))
                .when(weekly, |body| body.child(if stacked { day } else { day.w(relative(0.5)).flex_none().pr(px(5.)) }))
                .child(field("任务说明").child(div().id("automation-prompt").test_support()
                    .child(Textarea::new(&form.prompt).aria_label("任务说明").appearance(false).h(px(96.))
                        .text_size(px(13.5)).rounded(px(10.)).border_1()
                        .border_color(color(if prompt_focused { theme::BORDER_HOVER } else { theme::LINE }))
                        .bg(color(theme::DIALOG_FIELD)))))
                .child(policy("", "仅以只读权限运行。需要额外权限时，本次运行停止并留下原因，不会自动授权。").mt(px(15.)))
                .child(dialog_footer().child(close_button("取消", &cancel_focus))
                    .child(div().id("automation-save-target").test_support()
                        .child(dialog_button("save-automation").primary().track_focus(&save_focus).disabled(!can_save)
                        .label(if id.is_some() { "保存修改 ⌘↵" } else { "保存为暂停 ⌘↵" })
                        .on_click(move |_, window, cx| click_save(&click_form, window, cx))))))
        });
        name.update(cx, |name, cx| name.focus(window, cx));
    }

    pub(super) fn automation_history(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = self.automation.journal.as_ref().and_then(|journal| journal.plans.iter().find(|plan| plan.id == id)).cloned() else { return; };
        let project = self.project_title(&plan.project);
        let focus = cx.focus_handle();
        let body_focus = focus.clone();
        let close_focus = cx.focus_handle().tab_index(0);
        let owner = cx.entity().downgrade();
        let links = Rc::new(std::cell::RefCell::new(HashMap::<ConversationId, FocusHandle>::new()));
        let scroll = ScrollHandle::new();
        window.open_dialog(cx, move |dialog, window, cx| {
            let mut runs = owner.upgrade().and_then(|owner| owner.read(cx).automation.journal.as_ref()
                .map(|journal| journal.runs.iter().filter(|run| run.task == id).cloned().collect::<Vec<_>>())).unwrap_or_default();
            runs.sort_by_key(|run| std::cmp::Reverse(run.at));
            let empty = runs.is_empty();
            let tab_scroll = scroll.clone();
            let mut tab_order = Vec::new();
            let rows = runs.into_iter().enumerate().map(|(index, run)| {
                let tint = match run.status { RunStatus::Complete => theme::GREEN, RunStatus::Failed => theme::RED,
                    RunStatus::Running => theme::BLUE, RunStatus::Skipped => theme::FAINT };
                let owner = owner.clone();
                let time = format!("{}{}", tasks::format_time(run.at), if run.manual { " · 手动" } else { "" });
                let mut row = v_flex().py(px(12.)).px(px(14.)).gap(px(5.)).border_1().border_color(color(theme::LINE)).rounded(px(10.))
                    .when(index > 0, |row| row.mt(px(7.)));
                row = row.child(h_flex().mt(px(5.)).gap(px(8.)).flex_wrap().child(pill(run.status.label(), tint)).child(muted(time)).child(div().flex_1())
                    .when_some(run.chat.filter(|_| run.status != RunStatus::Running), |row, chat| {
                        let focus = links.borrow_mut().entry(chat).or_insert_with(|| cx.focus_handle().tab_index(0)).clone();
                        tab_order.push((focus.clone(), Some(index + 3)));
                        row.child(h_flex().id(SharedString::from(format!("automation-open-chat-{chat}"))).track_focus(&focus).tab_index(0)
                            .role(Role::Button).aria_label("打开对话").text_color(color(theme::ACCENT_TEXT))
                            .gap(px(3.)).text_size(px(12.)).h(px(24.)).px(px(6.)).rounded(px(6.)).cursor_pointer()
                            .hover(|style| style.bg(color(theme::RAISED)))
                            .focus_visible(|style| style.border_1().border_color(color(theme::ACCENT)))
                            .child("打开对话").child(Icon::new(Lucide::ChevronRight).size(px(11.)))
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                owner.update(cx, |this, cx| this.open_automation_chat(chat, window, cx)).ok();
                            }))
                    }));
                if !run.detail.is_empty() { row = row.child(muted(run.detail)); }
                row
            }).collect::<Vec<_>>();
            tab_order.push((close_focus.clone(), None));
            let navigate = Rc::new(move |backwards, window: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                let current = tab_order.iter().position(|(focus, _)| focus.is_focused(window));
                let next = next_tab(current, tab_order.len(), backwards);
                let (focus, row) = &tab_order[next];
                window.focus(focus, cx);
                if let Some(row) = row { tab_scroll.scroll_to_item(*row); }
                else { tab_scroll.scroll_to_bottom(); }
                window.refresh();
            });
            let backwards = navigate.clone();
            let enter_close = close_focus.clone();
            let enter_links = links.clone();
            let enter_owner = owner.clone();
            dialog_base(dialog, window).on_ok(move |_, window, cx| {
                if enter_close.is_focused(window) { window.close_dialog(cx); }
                else {
                    let chat = enter_links.borrow().iter().find_map(|(chat, focus)| focus.is_focused(window).then_some(*chat));
                    if let Some(chat) = chat {
                        window.close_dialog(cx);
                        enter_owner.update(cx, |this, cx| this.open_automation_chat(chat, window, cx)).ok();
                    }
                }
                false
            }).child(dialog_body(window).id("automation-history").test_support().key_context(HISTORY_CONTEXT)
                .track_focus(&body_focus).track_scroll(&scroll)
                .on_action(move |_: &AutomationNextField, window, cx| navigate(false, window, cx))
                .on_action(move |_: &AutomationPreviousField, window, cx| backwards(true, window, cx))
                .child(dialog_title(Lucide::Clock, plan.name.clone()))
                .child(h_flex().flex_wrap().mt(px(8.)).gap(px(8.)).child(plan_badge(plan.enabled))
                    .child(muted(format!("{project} · {} · {}", AgentKind::from_id(&plan.agent).map_or("—", |agent| agent.descriptor().label), plan.schedule()))))
                .child(muted("运行记录").mt(px(28.)).mb(px(8.)))
                .children(rows).when(empty, |body| body.child(
                    muted("还没运行过。可以回到列表点「立即运行」。").p(px(12.)).rounded(px(10.)).border_1().border_color(color(theme::LINE))))
                .child(dialog_footer().child(close_button("关闭", &close_focus))))
        });
        window.focus(&focus, cx);
    }

    fn delete_automation(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = self.automation.journal.as_ref().and_then(|journal| journal.plans.iter().find(|plan| plan.id == id)) else { return; };
        let detail = format!("「{}」不再定时运行。已有运行对话不删除。", plan.name);
        let focus = cx.focus_handle();
        let panel = focus.clone();
        let cancel = cx.focus_handle().tab_index(0);
        let confirm = cx.focus_handle().tab_index(0);
        let owner = cx.entity().downgrade();
        let remove = Rc::new(move |window: &mut Window, cx: &mut App| {
            owner.update(cx, |this, cx| {
                let Some(mut next) = this.automation.journal.clone() else { return; };
                if next.running(id) { return; }
                next.plans.retain(|plan| plan.id != id);
                if this.auto_save(next, window, cx) { window.close_dialog(cx); }
            }).ok();
        });
        window.open_dialog(cx, move |dialog, window, _| {
            let enter_remove = remove.clone();
            let click_remove = remove.clone();
            let enter_confirm = confirm.clone();
            let enter_cancel = cancel.clone();
            dialog_base(dialog, window).on_ok(move |_, window, cx| {
                if enter_confirm.is_focused(window) { enter_remove(window, cx); }
                else if enter_cancel.is_focused(window) { window.close_dialog(cx); }
                false
            }).child(dialog_body(window).id("delete-automation").track_focus(&panel)
                .child(dialog_title(Lucide::Trash, "删除计划？"))
                .child(muted(detail.clone()).mt(px(8.)))
                .child(dialog_footer().child(close_button("取消", &cancel))
                    .child(dialog_button("confirm-delete-automation").danger().track_focus(&confirm).label("删除计划")
                        .on_click(move |_, window, cx| { click_remove(window, cx); }))))
        });
        window.focus(&focus, cx);
    }
}

struct AutoForm {
    name: Entity<InputState>,
    prompt: Entity<TextareaState>,
    time: Entity<InputState>,
    selection: Rc<FormSelection>,
}

struct FormSelection {
    project: Cell<Option<usize>>,
    agent: Cell<usize>,
    repeat: Cell<usize>,
    weekday: Cell<usize>,
}

fn field(label: &'static str) -> gpui_kit::Div {
    v_flex().flex_1().min_w_0().mt(px(16.)).gap(px(6.)).child(muted(label).line_height(px(18.)))
}
fn auto_input(input: &Entity<InputState>, label: &'static str, window: &Window, cx: &App) -> gpui_kit::Div {
    let focused = input.read(cx).focus_handle(cx).is_focused(window);
    h_flex().min_w_0().h(px(36.)).px(px(2.)).rounded(px(10.)).border_1()
        .border_color(color(if focused { theme::BORDER_HOVER } else { theme::LINE })).bg(color(theme::DIALOG_FIELD))
        .child(Input::new(input).aria_label(label).appearance(false).flex_1().min_w_0().text_size(px(13.5)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TimeColumn { Hour, Minute }

impl TimeColumn {
    fn count(self) -> u32 { if self == Self::Hour { 24 } else { 60 } }
    fn get(self, time: NaiveTime) -> u32 { if self == Self::Hour { time.hour() } else { time.minute() } }
    fn set(self, time: NaiveTime, value: u32) -> NaiveTime {
        if self == Self::Hour { time.with_hour(value) } else { time.with_minute(value) }.unwrap_or(time)
    }
}

#[derive(Clone)]
struct TimePicker {
    trigger: FocusHandle,
    focus: FocusHandle,
    cursor: Rc<Cell<Option<(TimeColumn, u32)>>>,
    hours: ScrollHandle,
    minutes: ScrollHandle,
}

impl TimePicker {
    fn new(cx: &mut App) -> Self {
        Self { trigger: cx.focus_handle().tab_index(0), focus: cx.focus_handle(),
            cursor: Rc::new(Cell::new(None)), hours: ScrollHandle::new(), minutes: ScrollHandle::new() }
    }

    fn scroll(&self, column: TimeColumn) -> &ScrollHandle {
        if column == TimeColumn::Hour { &self.hours } else { &self.minutes }
    }

    fn current(input: &Entity<InputState>, cx: &App) -> NaiveTime {
        NaiveTime::parse_from_str(&input.read(cx).value(), "%H:%M")
            .unwrap_or_else(|_| NaiveTime::from_hms_opt(9, 30, 0).unwrap())
    }

    fn select(input: &Entity<InputState>, column: TimeColumn, value: u32, window: &mut Window, cx: &mut App) {
        let value = column.set(Self::current(input, cx), value).format("%H:%M").to_string();
        input.update(cx, |input, cx| input.set_value(value, window, cx));
    }

    fn move_to(&self, column: TimeColumn, value: u32, window: &mut Window) {
        self.cursor.set(Some((column, value)));
        self.scroll(column).scroll_to_item(value as usize);
        window.refresh();
    }

    fn step(&self, time: NaiveTime, change: i32, window: &mut Window) {
        let (column, value) = self.cursor.get().unwrap_or((TimeColumn::Hour, time.hour()));
        self.move_to(column, (value as i32 + change).rem_euclid(column.count() as i32) as u32, window);
    }

    fn render(&self, input: &Entity<InputState>) -> Popover {
        let trigger_focus = self.trigger.clone();
        let popup_focus = self.focus.clone();
        let opened = self.clone();
        let start_value = input.clone();
        let picker = self.clone();
        let input = input.clone();
        Popover::new("automation-clock").anchor(Anchor::TopRight).offset(px(4.)).appearance(false).track_focus(&popup_focus)
            .trigger(Trigger::new(move |open| {
                icon_button("automation-clock-entry", Lucide::Clock, 22.).test_support().track_focus(&trigger_focus)
                    .tab_index(0).aria_label("选择运行时间").aria_expanded(open).role(Role::Button)
                    .text_color(color(theme::TEXT)).focus_visible(|style| style.border_1().border_color(color(theme::ACCENT)))
                    .into_any_element()
            }))
            .on_open_change(move |open, _, cx| {
                opened.cursor.set(None);
                if *open {
                    let start = Self::current(&start_value, cx);
                    opened.hours.scroll_to_top_of_item(start.hour().saturating_sub(2) as usize);
                    opened.minutes.scroll_to_top_of_item(start.minute().saturating_sub(2) as usize);
                }
            })
            .content(move |_, _, cx| {
                let time = Self::current(&input, cx);
                let column = |column, label| picker.render_column(column, label, time, &input);
                let up = picker.clone();
                let down = picker.clone();
                let left = picker.clone();
                let right = picker.clone();
                let accept = picker.clone();
                let accept_input = input.clone();
                let popup = cx.entity();
                h_flex().id("automation-time-picker").test_support().key_context(TIME_CONTEXT).track_focus(&picker.focus)
                    .gap(px(5.)).p(px(4.)).rounded(px(8.)).border_1().border_color(color(theme::LINE)).bg(color(theme::DIALOG))
                    .child(column(TimeColumn::Hour, "小时")).child(column(TimeColumn::Minute, "分钟"))
                    .on_action(move |_: &TimePrevious, window, cx| { cx.stop_propagation(); up.step(time, -1, window); })
                    .on_action(move |_: &TimeNext, window, cx| { cx.stop_propagation(); down.step(time, 1, window); })
                    .on_action(move |_: &TimeHour, window, cx| { cx.stop_propagation(); left.move_to(TimeColumn::Hour, time.hour(), window); })
                    .on_action(move |_: &TimeMinute, window, cx| { cx.stop_propagation(); right.move_to(TimeColumn::Minute, time.minute(), window); })
                    .on_action(move |_: &TimeAccept, window, cx| {
                        cx.stop_propagation();
                        let Some((column, value)) = accept.cursor.get() else { return; };
                        Self::select(&accept_input, column, value, window, cx);
                        if column == TimeColumn::Hour { accept.move_to(TimeColumn::Minute, time.minute(), window); }
                        else { popup.update(cx, |state, cx| state.dismiss(window, cx)); }
                    })
            })
    }

    fn render_column(&self, column: TimeColumn, label: &'static str, time: NaiveTime, input: &Entity<InputState>) -> AnyElement {
        v_flex().gap(px(3.)).child(div().text_center().text_size(px(11.)).text_color(color(theme::MUTED)).child(label))
            .child(v_flex().id(label).w(px(48.)).h(px(144.)).overflow_y_scroll().track_scroll(self.scroll(column))
                .children((0..column.count()).map(|value| {
                    let selected = column.get(time) == value;
                    let active = self.cursor.get() == Some((column, value));
                    let input = input.clone();
                    let picker = self.clone();
                    h_flex().id((label, value)).test_support().h(px(24.)).flex_none().justify_center()
                        .role(Role::Button).aria_label(format!("{value:02} {label}")).rounded(px(4.))
                        .border_1().border_color(if active { color(theme::ACCENT) } else { gpui_kit::transparent_black() })
                        .text_size(px(13.)).cursor_pointer()
                        .when(selected, |row| row.bg(alpha(theme::ACCENT, 0.14)).text_color(color(theme::ACCENT_TEXT)))
                        .hover(|style| style.bg(color(theme::HOVER))).child(format!("{value:02}"))
                        .on_click(move |_, window, cx| {
                            Self::select(&input, column, value, window, cx);
                            window.focus(&picker.focus, cx);
                            window.refresh();
                        })
                }))).into_any_element()
    }
}
fn next_tab(current: Option<usize>, count: usize, backwards: bool) -> usize {
    match current {
        Some(index) if backwards => (index + count - 1) % count,
        Some(index) => (index + 1) % count,
        None if backwards => count - 1,
        None => 0,
    }
}
fn choice(key: usize, labels: Vec<String>, selected: Option<usize>, set: Rc<dyn Fn(usize)>, trigger: &FocusHandle, focus: &FocusHandle, highlight: &Highlight) -> Popover {
    let title = selected.and_then(|index| labels.get(index)).cloned().unwrap_or_else(|| "请选择…".into());
    let entries = labels.into_iter().enumerate().map(|(index, label)| {
        let select = set.clone();
        Entry::Item(Item::choice(label, selected == Some(index), move |window, _| { select(index); window.refresh(); }))
    }).collect();
    let trigger = trigger.clone();
    menu::action_menu(("auto-choice", key), focus, highlight, move |open| {
        h_flex().id(("auto-choice-trigger", key)).track_focus(&trigger).w_full().min_w_0().tab_index(0).role(Role::Button).aria_label(title.clone())
            .aria_expanded(open).h(px(36.)).px(px(12.)).gap(px(6.)).justify_between().rounded(px(10.)).border_1()
            .border_color(color(theme::LINE)).bg(color(theme::DIALOG_FIELD)).text_size(px(13.)).cursor_pointer()
            .child(div().min_w_0().truncate().child(title)).child(Icon::new(Lucide::ChevronDown).size(px(14.)).text_color(color(theme::MUTED)))
            .into_any_element()
    }, entries)
}
fn dialog_base(dialog: Dialog, window: &Window) -> Dialog {
    dialog.centered().width((window.viewport_size().width - px(32.)).min(px(528.))).entrance(DialogEntrance::Fade)
        .close_button(false).rounded(px(16.)).p(px(18.)).bg(color(theme::DIALOG))
}
fn dialog_body(window: &Window) -> gpui_kit::Stateful<gpui_kit::Div> {
    v_flex().id("automation-dialog-content").min_w_0().max_h((window.viewport_size().height - px(68.)).max(px(140.))).overflow_y_scroll()
}
fn dialog_title(glyph: Lucide, title: impl Into<SharedString>) -> gpui_kit::Div {
    h_flex().gap(px(8.)).text_size(px(15.)).font_weight(FontWeight::SEMIBOLD)
        .child(Icon::new(glyph).size(px(16.))).child(title.into())
}
fn dialog_footer() -> gpui_kit::Div {
    h_flex().mt(px(18.)).gap(px(8.)).justify_end().flex_wrap()
}
fn dialog_button(id: &'static str) -> Button {
    Button::new(id).h(px(32.)).px(px(14.)).rounded(px(9.)).text_size(px(13.5))
}
fn close_button(label: &'static str, focus: &FocusHandle) -> Button {
    dialog_button("close-automation-dialog").outline().track_focus(focus).label(label)
        .on_click(|_, window, cx| window.close_dialog(cx))
}

fn page_title(label: &'static str) -> gpui_kit::Div {
    div().text_size(px(22.)).line_height(px(31.)).font_weight(FontWeight::SEMIBOLD).child(label)
}
fn plan_column(viewport: Pixels) -> Pixels {
    let gutter = if viewport <= px(900.) { 24. } else { 40. };
    let span = f32::from((viewport - px(RAIL_WIDTH)).min(px(1000.))) - 2. * gutter - 2. - 2. * 16. - 2. * 16. - 62.;
    px((span * 0.43 / 1.43).max(150.))
}
fn muted(label: impl Into<SharedString>) -> gpui_kit::Div {
    div().text_size(px(12.5)).line_height(relative(1.6)).text_color(color(theme::MUTED)).child(label.into())
}
fn clock_tile(size: f32) -> gpui_kit::Div {
    h_flex().size(px(size)).flex_none().justify_center().rounded(px(9.))
        .bg(alpha(theme::ACCENT, 0.11)).text_color(color(theme::ACCENT_TEXT)).child(Icon::new(Lucide::Clock).size(px(15.)))
}
fn pill(label: &'static str, tint: theme::Tone) -> gpui_kit::Div {
    h_flex().h(px(20.)).px(px(8.)).gap(px(5.)).rounded_full().flex_none()
        .bg(alpha(tint, 0.12)).text_color(color(tint)).text_size(px(11.5))
        .child(div().size(px(5.)).rounded_full().bg(color(tint))).child(label)
}
fn plan_badge(enabled: bool) -> gpui_kit::Div {
    if enabled { pill("已启用", theme::GREEN) } else { pill("已暂停", theme::FAINT) }
}
fn policy(title: &'static str, detail: &'static str) -> gpui_kit::Div {
    h_flex().items_start().gap(px(10.)).px(px(14.)).py(px(13.)).rounded(px(12.)).bg(color(theme::LANE))
        .border_1().border_color(color(theme::LINE_SOFT))
        .child(Icon::new(Lucide::Shield).size(px(14.)).flex_none().mt(px(3.)).text_color(color(theme::ACCENT_TEXT)))
        .child(v_flex().min_w_0().when(!title.is_empty(), |body| body.child(div().text_size(px(12.5))
            .line_height(px(20.)).text_color(color(theme::TEXT_2)).font_weight(FontWeight::MEDIUM).child(title)))
            .child(muted(detail)))
}
