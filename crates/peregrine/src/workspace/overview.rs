use super::*;
use agent_core::{ApprovalChoice, Tool};
use gpui_kit::TestSupportExt as _;

use crate::widgets::{ghost_button, plain_button, primary_button};

const LEAVE: Duration = Duration::from_millis(200);
const ENTER: Duration = Duration::from_millis(450);
const TOAST_TIME: Duration = Duration::from_secs(5);
const HANDOFF_TOAST_TIME: Duration = Duration::from_millis(2600);
const TOAST_OUT: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lane {
    Waiting,
    Running,
    Done,
}

impl Lane {
    fn color(self) -> theme::Tone {
        match self {
            Self::Waiting => theme::ACCENT,
            Self::Running => theme::BLUE,
            Self::Done => theme::GREEN,
        }
    }

    fn details(self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self {
            Self::Waiting => ("overview-waiting", "等你处理", "", "没有要你处理的事"),
            Self::Running => ("overview-running", "正在干活", "", "现在没有 Agent 在干活"),
            Self::Done => ("overview-done", "做完了", "看过就移走", "做完的对话会出现在这里"),
        }
    }
}

pub(super) struct Overview {
    focus: FocusHandle,
    opened: Option<Instant>,
    cards: HashMap<EntityId, (Lane, Option<Instant>)>,
    leaving: HashMap<EntityId, Instant>,
    toasts: Vec<SessionToast>,
    toast_sequence: u64,
}

impl Overview {
    pub(super) fn new(focus: FocusHandle) -> Self {
        Self { focus, opened: None, cards: HashMap::new(), leaving: HashMap::new(), toasts: Vec::new(), toast_sequence: 0 }
    }

    pub(super) fn is_open(&self) -> bool { self.opened.is_some() }

    pub(super) fn hide(&mut self) {
        self.opened = None;
        self.cards.clear();
    }
}

type Card = (Entity<Session>, Option<Instant>);

struct SessionToast {
    id: u64,
    kind: ToastKind,
    message: String,
    opened: Instant,
    leaving: Option<Instant>,
}

enum ToastKind {
    Alert { target: alerts::Target, icon: Lucide },
    Session { session: Entity<Session>, icon: Lucide, member: Option<String> },
    Handoff,
}

impl Workspace {
    pub(super) fn show_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.plugin_surface.close();
        if self.overview.is_open() { return; }
        self.automation.opened = None;
        self.crew.opened = None;
        self.settings = None;
        self.overview.opened = Some(Instant::now());
        self.overview_cards(cx);
        for (_, entered) in self.overview.cards.values_mut() {
            *entered = None;
        }
        self.close_project_card(cx);
        self.project_menu_open = None;
        if let Some(pane) = self.panes.get(self.focused) {
            pane.update(cx, |pane, _| pane.focused = false);
        }
        window.focus(&self.overview.focus, cx);
        cx.notify();
    }

    pub(super) fn close_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.overview.is_open() { return; }
        self.overview.hide();
        self.read_visible_sessions(cx);
        self.focus_pane(self.focused, true, window, cx);
    }

    fn overview_decide(&mut self, session: Entity<Session>, item_id: u64, choice: ApprovalChoice, window: &mut Window, cx: &mut Context<Self>) {
        let id = session.entity_id();
        if self.overview.leaving.contains_key(&id) { return; }
        let Some(request) = pending_approval(session.read(cx), item_id).map(str::to_owned) else { return; };
        self.overview.leaving.insert(id, Instant::now());
        window.focus(&self.overview.focus, cx);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(LEAVE).await;
            this.update_in(cx, |this, window, cx| {
                this.overview.leaving.remove(&id);
                if pending_approval(session.read(cx), item_id) == Some(request.as_str())
                    && session.update(cx, |session, cx| session.answer_approval(item_id, choice, None, String::new(), cx))
                {
                    let (verdict, icon) = if choice == ApprovalChoice::Deny { ("已拒绝", Lucide::X) } else { ("已允许", Lucide::CircleCheck) };
                    this.notify_session(&session, format!("{verdict}「{}」", session.read(cx).title()), icon, window, cx);
                }
                cx.notify();
            }).ok();
        }).detach();
    }

    fn overview_cards(&mut self, cx: &App) -> [Vec<Card>; 3] {
        let mut lanes = [Vec::new(), Vec::new(), Vec::new()];
        let mut present = HashSet::new();
        for session in &self.open_sessions {
            let state = session.read(cx);
            if state.archived() { continue; }
            let (lane, index) = match state.status() {
                _ if state.failure().is_some() => (Lane::Waiting, 0),
                Status::NeedsApproval if state.pending().is_some() => (Lane::Waiting, 0),
                Status::Running => (Lane::Running, 1),
                Status::Idle if state.unread => (Lane::Done, 2),
                _ => continue,
            };
            let id = session.entity_id();
            present.insert(id);
            let entry = self.overview.cards.entry(id).or_insert_with(|| (lane, Some(Instant::now())));
            if entry.0 != lane {
                *entry = (lane, Some(Instant::now()));
            }
            lanes[index].push((session.clone(), entry.1));
        }
        self.overview.cards.retain(|id, _| present.contains(id));
        lanes[2].sort_by_key(|(session, _)| std::cmp::Reverse(session.read(cx).modified));
        lanes
    }

    pub(super) fn render_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let [waiting, running, done] = self.overview_cards(cx);
        let running_count = running.iter().filter(|(session, _)| session.read(cx).scheduled_order().is_none()).count();
        let summary = summary(waiting.len(), running_count, done.len());
        let narrow = f32::from(window.viewport_size().width) <= 1080.;
        let entered = settings::fade(self.overview.opened, window, cx);
        let rail = self.render_rail(window, cx).into_any_element();
        let lanes = [(Lane::Waiting, waiting), (Lane::Running, running), (Lane::Done, done)]
            .map(|(lane, cards)| self.render_overview_lane(lane, cards, narrow, window, cx));
        qa_resize_root(h_flex())
            .key_context(CONTEXT)
            .relative()
            .size_full()
            .bg(color(theme::MAIN))
            .font_family(cx.theme().font_family.clone())
            .text_color(color(theme::TEXT))
            .on_action(cx.listener(|this, _: &OpenOverview, window, cx| this.show_overview(window, cx)))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| this.open_agent_settings(window, cx)))
            .child(rail)
            .child(
                div().id("overview-page").test_support()
                    .key_context("PeregrineOverview")
                    .track_focus(&self.overview.focus)
                    .tab_index(0).tab_stop(false)
                    .on_action(cx.listener(|this, _: &CloseOverview, window, cx| this.close_overview(window, cx)))
                    .relative().flex_1().size_full().min_w_0().min_h_0().opacity(entered)
                    .child(
                        div().id("overview-scroll").size_full().overflow_y_scroll().child(
                            v_flex().w_full().max_w(px(1120.)).mx_auto().px(px(40.)).pt(px(60.)).pb(px(64.))
                                .child(div().text_size(px(22.)).line_height(px(28.)).font_weight(FontWeight::SEMIBOLD).child("总览"))
                                .child(summary)
                                .child(
                                    h_flex().flex_wrap().gap(px(6.)).mt(px(4.)).text_size(px(13.)).text_color(color(theme::FAINT))
                                        .child("每个对话是一张卡片，跟着进度从左往右挪：等你处理")
                                        .child(chevron(12.)).child("正在干活").child(chevron(12.)).child("做完了"),
                                )
                                .child(div().flex().when(narrow, |board| board.flex_col())
                                    .items_start().gap(px(14.)).mt(px(22.)).children(lanes)),
                        ),
                    )
                    .child(window_drag_area(div().id("overview-drag").absolute().top_0().left_0().w_full().h(px(48.)))),
            )
            .children(self.render_session_toasts(window, cx))
            .into_any_element()
    }

    fn render_overview_lane(&self, lane: Lane, cards: Vec<Card>, narrow: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let (id, title, hint, empty) = lane.details();
        let count = cards.len();
        let waiting = lane == Lane::Waiting && count != 0;
        let body = if count == 0 {
            v_flex().mt(px(4.)).py(px(26.)).px(px(12.)).items_center()
                .rounded(px(12.)).border_1().border_dashed().border_color(color(theme::LINE))
                .text_size(px(12.5)).line_height(px(20.)).text_color(color(theme::FAINT))
                .when(lane == Lane::Waiting, |empty| {
                    empty.child(Icon::new(Lucide::CircleCheck).size(px(16.)).text_color(color(theme::GREEN)).mb(px(6.)))
                })
                .child(empty).into_any_element()
        } else {
            v_flex().gap(px(8.)).mt(px(4.)).children(cards.into_iter().map(|(session, entered)| {
                self.render_overview_card(lane, &session, entered, window, cx)
            })).into_any_element()
        };
        v_flex().id(id).test_support().min_w_0()
            .when(narrow, |lane| lane.w_full())
            .when(!narrow, |lane| lane.flex_1())
            .p(px(8.)).rounded(px(16.)).border_1()
            .border_color(if waiting { alpha(theme::ACCENT, 0.28) } else { color(theme::LINE_SOFT) })
            .bg(if waiting { alpha(theme::ACCENT, 0.05) } else { color(theme::LANE) })
            .child(
                h_flex().h(px(34.)).px(px(8.)).gap(px(8.)).text_size(px(14.)).font_weight(FontWeight::MEDIUM)
                    .child(dot(8., lane.color())).child(title)
                    .child(div().font_weight(FontWeight::NORMAL).text_color(color(theme::FAINT)).child(count.to_string()))
                    .child(div().flex_1())
                    .child(div().text_size(px(12.)).font_weight(FontWeight::NORMAL).text_color(color(theme::FAINT))
                        .child(if lane == Lane::Running { format!("最多同时 {} 个", cx.global::<crate::host::AgentHost>().concurrency().total) } else { hint.to_owned() })),
            )
            .child(body).into_any_element()
    }

    fn render_overview_card(&self, lane: Lane, session: &Entity<Session>, entered: Option<Instant>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let state = session.read(cx);
        let id = session.entity_id();
        let shown = entrance(entered, ENTER, window, cx);
        let leaving = self.overview.leaving.get(&id).filter(|_| lane == Lane::Waiting);
        let fade = leaving.map_or(0., |start| {
            if cx.reduce_motion() { return 1.; }
            window.request_animation_frame();
            (start.elapsed().as_secs_f32() / LEAVE.as_secs_f32()).min(1.)
        });
        let mono = cx.theme().mono_font_family.clone();
        let project = store::owning_project(&self.projects, state.project()).map_or_else(|| "未关联项目".to_string(), Project::name);
        let age = match state.pending() {
            Some(Pending::Approval { item_id, .. } | Pending::Dialog { item_id, .. }) if lane == Lane::Waiting =>
                state.items.iter().find(|item| item.id == item_id).and_then(|item| item.born).map(|born| format!("等了 {}", elapsed_text(born.elapsed()))),
            _ if lane == Lane::Running => state.state().live.as_ref().map(|live| elapsed_text(live.elapsed(agent_core::now_ms()))),
            _ => None,
        };
        let mut card = v_flex().id((lane.details().0, id.as_u64())).relative()
            .left(px(-18. * (1. - shown))).top(px(6. * fade)).mx(px(fade))
            .opacity(shown * (1. - fade)).min_w_0()
            .px(px(14.)).py(px(12.)).rounded(px(12.)).border_1().border_color(color(theme::LINE_SOFT)).bg(color(theme::RAISED))
            .child(
                h_flex().gap(px(6.)).text_size(px(12.)).text_color(color(theme::MUTED)).whitespace_nowrap()
                    .child(agents::mark(state.agent.setup(), 16.)).child(state.descriptor().label)
                    .child(div().text_color(color(theme::FAINT)).child("·"))
                    .child(div().min_w_0().overflow_hidden().text_ellipsis().child(project))
                    .when(state.automation_id().is_some(), |row| row.child(h_flex().gap(px(4.)).px(px(6.)).h(px(18.))
                        .flex_none().rounded(px(5.)).border_1().border_color(color(theme::LINE)).text_size(px(11.))
                        .child(Icon::new(Lucide::Clock).size(px(11.))).child("自动化")))
                    .child(div().flex_1())
                    .children(age.map(|age| div().flex_none().text_color(color(theme::FAINT)).child(age))),
            )
            .child(div().mt(px(7.)).text_size(px(14.)).line_height(px(20.3)).font_weight(FontWeight::MEDIUM).child(state.title()));

        if lane == Lane::Waiting && let Some((row, title, detail)) = state.failure() {
            let automation = state.automation_id();
            let session = session.clone();
            return card.child(div().mt(px(8.)).text_size(px(12.5)).text_color(color(theme::ACCENT_TEXT)).child(title))
                .child(div().mt(px(5.)).text_size(px(12.5)).text_color(color(theme::MUTED)).child(detail.to_owned()))
                .child(h_flex().mt(px(10.)).gap(px(6.)).flex_wrap().child(button(plain_button("overview-open-failure", if automation.is_some() { "打开对话" } else { "查看详情" }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_session(session.clone(), window, cx);
                        session.update(cx, |state, cx| state.jump_to_message(row, cx));
                    })).test_support())
                    .when_some(automation, |actions, id| actions.child(button(ghost_button("overview-automation-history", "运行记录"))
                        .on_click(cx.listener(move |this, _, window, cx| this.automation_history(id, window, cx))))))
                .into_any_element();
        }
        if lane != Lane::Waiting {
            let target = session.clone();
            card = button(card)
                .hover(|style| style.border_color(color(theme::BORDER_HOVER)))
                .on_click(cx.listener(move |this, _, window, cx| this.open_session(target.clone(), window, cx)));
        }
        match lane {
            Lane::Waiting => match state.pending() {
                Some(Pending::Approval { item_id, tool }) => {
                    let (title, target, detail, actions) = approval(tool);
                    let decide = actions.into_iter().map(|(choice, label)| {
                        let session = session.clone();
                        let action = if choice == ApprovalChoice::Allow {
                            primary_button("overview-allow", label)
                        } else {
                            plain_button("overview-deny", label)
                        };
                        let action = action.h(px(28.)).px(px(12.)).text_size(px(12.5));
                        if leaving.is_some() { action } else {
                            button(action).on_click(cx.listener(move |this, _, window, cx| {
                                this.overview_decide(session.clone(), item_id, choice, window, cx);
                            }))
                        }
                        .test_support()
                    }).collect::<Vec<_>>();
                    let session = session.clone();
                    card.child(wait_label(title))
                        .child(div().mt(px(5.)).px(px(10.)).py(px(7.)).rounded(px(8.)).border_1()
                            .border_color(color(theme::LINE_SOFT)).bg(color(theme::FIELD)).font_family(mono)
                            .text_size(px(12.5)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(target))
                        .when(!detail.is_empty(), |card| card.child(div().mt(px(6.)).text_size(px(12.))
                            .line_height(px(18.)).text_color(color(theme::MUTED)).child(detail)))
                        .child(h_flex().mt(px(12.)).gap(px(6.)).flex_wrap().children(decide).child(div().flex_1())
                            .child(button(ghost_button("overview-open", "打开对话").h(px(28.)).px(px(12.)).text_size(px(12.5)))
                                .on_click(cx.listener(move |this, _, window, cx| this.open_session(session.clone(), window, cx))).test_support()))
                }
                Some(Pending::Dialog { question, .. }) => {
                    let title = question.title.clone();
                    let session = session.clone();
                    card.child(wait_label("它在问你".into()))
                        .child(div().mt(px(5.)).text_size(px(13.5)).line_height(px(20.)).child(title))
                        .child(h_flex().mt(px(12.)).child(button(primary_button("overview-answer", "去回答").h(px(28.)).px(px(12.)).text_size(px(12.5)))
                            .on_click(cx.listener(move |this, _, window, cx| this.open_session(session.clone(), window, cx))).test_support()))
                }
                None => card,
            },
            Lane::Running => card.child(h_flex().mt(px(9.)).gap(px(8.)).text_color(color(theme::MUTED))
                .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis()
                    .font_family(mono).text_size(px(12.)).whitespace_nowrap()
                    .child(crate::widgets::running_label("overview-activity-sweep", activity(state))))),
            Lane::Done => {
                let start = state.items.iter().rposition(|item| matches!(item.kind, ItemKind::User { .. })).unwrap_or(0);
                let turn = &state.items[start..];
                let reply = turn.iter().rev().find_map(|item| match &item.kind {
                    ItemKind::Assistant { text, .. } if !text.trim().is_empty() =>
                        Some(text.replace('`', "").split_whitespace().collect::<Vec<_>>().join(" ")),
                    _ => None,
                });
                let (added, removed) = timeline::line_counts(turn);
                card.children(reply.map(|reply| div().mt(px(7.)).text_size(px(12.5)).line_height(px(19.4))
                        .max_h(px(39.)).overflow_hidden().line_clamp(2).text_color(color(theme::MUTED)).child(reply)))
                    .child(h_flex().mt(px(9.)).gap(px(8.)).text_size(px(12.)).text_color(color(theme::FAINT)).whitespace_nowrap()
                        .child(h_flex().gap(px(5.)).text_color(color(theme::BLUE)).child(dot(6., theme::BLUE)).child("没看"))
                        .when(added + removed > 0, |foot| foot.child(timeline::line_counts_inline(added, removed, cx)))
                        .children(state.modified.map(session_time)).child(div().flex_1())
                        .child(h_flex().gap(px(3.)).text_color(color(theme::MUTED)).child("查看").child(chevron(12.))))
            }
        }.test_support().into_any_element()
    }
}

fn button(element: gpui_kit::Stateful<gpui_kit::Div>) -> gpui_kit::Stateful<gpui_kit::Div> {
    element.role(Role::Button).tab_index(0).cursor_pointer()
        .focus_visible(|style| style.border_color(color(theme::ACCENT_TEXT)))
}

fn dot(size: f32, tone: theme::Tone) -> gpui_kit::Div {
    div().size(px(size)).flex_none().rounded_full().bg(color(tone))
}

fn chevron(size: f32) -> Icon {
    Icon::new(Lucide::ChevronRight).size(px(size))
}

fn wait_label(title: String) -> gpui_kit::Div {
    div().mt(px(10.)).text_size(px(12.5)).text_color(color(theme::ACCENT_TEXT)).child(title)
}

fn summary(waiting: usize, running: usize, done: usize) -> gpui_kit::Div {
    let line = h_flex().flex_wrap().mt(px(22.)).text_size(px(18.)).line_height(px(28.8)).text_color(color(theme::TEXT_2));
    let counts = [(waiting, " 件事", "等你处理", theme::ACCENT_TEXT), (running, " 个对话", "正在干活", theme::BLUE),
        (done, " 个", "做完了还没看", theme::GREEN)];
    if counts.iter().all(|(count, ..)| *count == 0) {
        return line.child("现在很安静：没有等你的事，也没有 Agent 在干活。");
    }
    line.child("现在有 ").children(counts.into_iter().filter(|(count, ..)| *count > 0).enumerate().map(|(index, (count, unit, label, tone))| {
        h_flex().when(index != 0, |part| part.child("，"))
            .child(div().text_color(color(tone)).font_weight(FontWeight::SEMIBOLD).child(format!("{count}{unit}")))
            .child(label)
    })).child("。")
}

fn pending_approval(session: &Session, id: u64) -> Option<&str> {
    match session.pending() {
        Some(Pending::Approval { item_id, tool }) if item_id == id => tool.approval_request.as_deref(),
        _ => None,
    }
}

fn activity(session: &Session) -> String {
    if session.scheduled_order().is_some() { return "排队中 · 等待并发名额".into(); }
    session.activity().unwrap_or_else(|| {
        if session.items.last().is_some_and(|item| matches!(item.kind, ItemKind::Assistant { streaming: true, .. })) {
            "正在回复…".into()
        } else {
            "思考中…".into()
        }
    })
}

fn approval(tool: &Tool) -> (String, String, String, Vec<(ApprovalChoice, &'static str)>) {
    let (title, target, detail) = if let Some(prompt) = &tool.approval_prompt {
        (prompt.title.clone(), prompt.target.clone(), prompt.detail.clone())
    } else {
        ("它想运行一条命令".into(), command_of(tool), tool.input.get("reason").and_then(|reason| reason.as_str()).unwrap_or_default().into())
    };
    let actions = [(ApprovalChoice::Allow, "允许"), (ApprovalChoice::Deny, "不允许")].into_iter()
        .filter_map(|(choice, label)| match &tool.approval_prompt {
            Some(prompt) if !prompt.choices.contains(&choice) => None,
            Some(prompt) if choice == ApprovalChoice::Allow && prompt.allow_for_turn => Some((choice, "仅本轮允许")),
            Some(prompt) if choice == ApprovalChoice::Deny && prompt.denial_stops_turn => Some((choice, "拒绝并停止本轮")),
            _ => Some((choice, label)),
        }).collect();
    (title, target, detail, actions)
}

impl Workspace {
    pub(super) fn notify_session(&mut self, session: &Entity<Session>, message: String, icon: Lucide, window: &mut Window, cx: &mut Context<Self>) {
        self.push_session_toast(ToastKind::Session { session: session.clone(), icon, member: None }, message, window, cx);
    }

    pub(super) fn notify_group_reply(&mut self, session: &Entity<Session>, member: String, message: String, window: &mut Window, cx: &mut Context<Self>) {
        self.push_session_toast(ToastKind::Session { session: session.clone(), icon: Lucide::MessageCircle, member: Some(member) }, message, window, cx);
    }

    pub(super) fn notify_handoff(&mut self, target: AgentKind, stage: usize, window: &mut Window, cx: &mut Context<Self>) {
        let message = format!("已交给 {}，从第 {stage} 段开始", target.descriptor().label);
        self.push_session_toast(ToastKind::Handoff, message, window, cx);
    }

    pub(super) fn alert_toast(&mut self, key: crate::notifications::Key, target: alerts::Target, message: String, window: &mut Window, cx: &mut Context<Self>) {
        use crate::notifications::Key;
        let icon = match key {
            Key::Approval => Lucide::Shield,
            Key::Question => Lucide::MessageCircle,
            Key::Failure => Lucide::CircleAlert,
            _ => Lucide::CircleCheck,
        };
        self.push_session_toast(ToastKind::Alert { target, icon }, message, window, cx);
    }

    pub(super) fn clear_request_toast(&mut self, id: EntityId, cx: &mut Context<Self>) {
        self.overview.toasts.retain(|toast| !matches!(&toast.kind,
            ToastKind::Alert { target: alerts::Target::Chat { live: Some(live), .. }, icon: Lucide::Shield | Lucide::MessageCircle }
            if live.entity_id() == id));
        cx.notify();
    }

    fn push_session_toast(&mut self, kind: ToastKind, message: String, window: &mut Window, cx: &mut Context<Self>) {
        self.overview.toast_sequence += 1;
        let id = self.overview.toast_sequence;
        let duration = match kind { ToastKind::Session { .. } | ToastKind::Alert { .. } => TOAST_TIME, ToastKind::Handoff => HANDOFF_TOAST_TIME };
        self.overview.toasts.push(SessionToast { id, kind, message, opened: Instant::now(), leaving: None });
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(duration).await;
            this.update_in(cx, |this, window, cx| this.dismiss_session_toast(id, window, cx)).ok();
        }).detach();
        cx.notify();
    }

    fn dismiss_session_toast(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(toast) = self.overview.toasts.iter_mut().find(|toast| toast.id == id && toast.leaving.is_none()) else { return; };
        toast.leaving = Some(Instant::now());
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(TOAST_OUT).await;
            this.update_in(cx, |this, _, cx| {
                this.overview.toasts.retain(|toast| toast.id != id);
                cx.notify();
            }).ok();
        }).detach();
        cx.notify();
    }

    pub(super) fn render_session_toasts(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.overview.toasts.is_empty() { return None; }
        let max_width = window.viewport_size().width * 0.9;
        let toasts = self.overview.toasts.iter().map(|toast| {
            let elapsed = (toast.opened.elapsed().as_secs_f32() / 0.30).min(1.);
            if elapsed < 1. && !cx.reduce_motion() { window.request_animation_frame(); }
            let enter = if cx.reduce_motion() { 1. } else { crate::timeline::ease(elapsed, [0.2, 0.8, 0.2, 1.]) };
            let exit = toast.leaving.map_or(0., |leaving| {
                if cx.reduce_motion() { return 1.; }
                window.request_animation_frame();
                let elapsed = (leaving.elapsed().as_secs_f32() / TOAST_OUT.as_secs_f32()).min(1.);
                crate::timeline::ease(elapsed, [0.25, 0.1, 0.25, 1.])
            });
            let id = toast.id;
            let (id_name, icon, line_height) = match &toast.kind {
                ToastKind::Session { icon, .. } | ToastKind::Alert { icon, .. } => ("session-toast", Icon::new(*icon), 18.),
                ToastKind::Handoff => ("handoff-toast", Icon::default().path(crate::assets::HANDOFF_TOAST), 18.5),
            };
            let scale = 0.97 + 0.03 * enter;
            let unit = |value| px(value * scale);
            let item = h_flex().id(id_name)
                .relative().top(px(-10. * (1. - enter) - 6. * exit)).opacity(enter * (1. - exit))
                .max_w(max_width).occlude()
                .gap(unit(10.)).px(unit(14.)).py(unit(9.)).rounded(unit(11.)).border_1()
                .border_color(color(theme::Tone::new(0x38383e, 0xdcdce2)))
                .bg(color(theme::Tone::new(0x2a2a2e, 0xffffff)))
                .shadow(vec![BoxShadow { color: theme::shadow(0.4, 0.12), offset: point(px(0.), px(12.)),
                    blur_radius: px(30.), spread_radius: px(0.), inset: false }])
                .text_size(unit(13.)).line_height(unit(line_height)).text_color(color(theme::TEXT_2))
                .child(div().flex_none().child(icon.size(unit(14.)).text_color(color(theme::GREEN))))
                .child(div().min_w_0().text_ellipsis().overflow_hidden().whitespace_nowrap().child(toast.message.clone()));
            div().id(("session-toast-host", id)).child(if let ToastKind::Session { session, member, .. } = &toast.kind && toast.leaving.is_none() {
                let session = session.clone();
                let member = member.clone();
                let workspace = cx.entity().downgrade();
                crate::pane::group_view::on_press(button(item).aria_label(toast.message.clone())
                    .hover(|style| style.border_color(color(theme::BORDER_HOVER))), move |window, cx| {
                    workspace.update(cx, |this, cx| {
                        this.dismiss_session_toast(id, window, cx);
                        this.open_session(session.clone(), window, cx);
                        if let Some(member) = &member {
                            this.panes[this.focused].update(cx, |pane, cx| {
                                pane.open_member(&session, member.clone(), None, true, window, cx);
                            });
                        }
                    }).ok();
                })
            } else if let ToastKind::Alert { target, .. } = &toast.kind && toast.leaving.is_none() {
                let target = target.clone();
                let workspace = cx.entity().downgrade();
                crate::pane::group_view::on_press(button(item).aria_label(toast.message.clone())
                    .hover(|style| style.border_color(color(theme::BORDER_HOVER))), move |window, cx| {
                    workspace.update(cx, |this, cx| {
                        this.dismiss_session_toast(id, window, cx);
                        this.open_alert(target.clone(), window, cx);
                    }).ok();
                })
            } else { item }.test_support())
        });
        Some(v_flex().absolute().w_full().top(px(62.)).left_0().items_center().gap(px(8.)).children(toasts).into_any_element())
    }
}
