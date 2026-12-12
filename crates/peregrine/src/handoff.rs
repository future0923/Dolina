use std::time::{Duration, Instant};

use agent_core::ItemKind;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::StyledExt as _;
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, WindowExt as _, h_flex, v_flex,
    scroll::ScrollableElement as _,
    button::{Button, ButtonVariants as _}, dialog::DialogEntrance,
    input::{IndentInline, InputEvent, OutdentInline, Position, Textarea, TextareaState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, BoxShadow, Context, Entity, Focusable as _, HighlightStyle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Role, StatefulInteractiveElement as _, Styled as _, StyledText,
    ScrollHandle, Subscription, Window, div, point, px, relative,
};

use crate::{
    agents::{self, AgentKind}, host::AgentHost, plugins::worker::points::{self, Offer}, session::{Session, Status},
    theme::{self, color}, workspace::Workspace,
};

/// Lets Enter reach the focused button, link or agent row instead of the dialog's own Confirm.
pub const DIALOG_CONTEXT: &str = "PeregrineHandoffDialog";

pub fn open(source: Entity<Session>, window: &mut Window, cx: &mut App) {
    let state = source.read(cx);
    let cwd = state.cwd.clone();
    let goal = state.items.iter().find_map(|item| match &item.kind {
        ItemKind::User { text } if !text.is_empty() => Some(text.as_str()),
        _ => None,
    });
    let reply = state.items.iter().rev().find_map(|item| match &item.kind {
        ItemKind::Assistant { text, .. } if !text.is_empty() => Some(text.as_str()),
        _ => None,
    });
    let goal = clip(&one_line(goal.unwrap_or(state.title().as_ref())), 48);
    let reply = clip(&one_line(&reply.unwrap_or("还没有回复").replace('`', "")), 64);
    let paths = "正在读取 Git 改动…";
    let draft = format!("目标：{goal}\n进展：{reply}\n改动：{paths}\n补充：");
    let opened = Instant::now();
    let external = points::handoff_targets(&crate::extensions::root(), &state.cwd);
    let view = cx.new(|cx| HandoffDialog::new(source, draft.clone(), external, opened, window, cx));
    let changes = cx.background_spawn(async move { crate::git::changes(&cwd) });
    view.update(cx, |_, cx| cx.spawn_in(window, async move |view, cx| {
        let paths = match changes.await {
            Ok(changes) if changes.files.is_empty() => "还没有改文件".into(),
            Ok(changes) => {
                let head = changes.files.iter().take(2).map(|file| file.path.as_str()).collect::<Vec<_>>().join("、");
                if changes.files.len() <= 2 { head } else { format!("{head} 等 {} 个文件", changes.files.len()) }
            }
            Err(_) => "未能读取 Git 改动".into(),
        };
        view.update_in(cx, |view, window, cx| {
            if view.note.read(cx).value() == draft.as_str() {
                let focused = view.note.focus_handle(cx).is_focused(window);
                view.note.update(cx, |input, cx| {
                    input.set_value(format!("目标：{goal}\n进展：{reply}\n改动：{paths}\n补充："), window, cx);
                    if focused { caret_to_end(input, window, cx); }
                });
            }
        }).ok()
    }).detach());
    let input = view.read(cx).note.clone();
    window.open_dialog(cx, move |dialog, window, cx| {
        let (scale, travel) = pop(opened, window, cx);
        let unit = |value| px(value * scale);
        dialog.centered().width(unit(560.)).entrance(DialogEntrance::Fade).relative().top(px(travel))
            .close_button(false).on_ok(|_, _, _| false).p(unit(18.)).rounded(unit(16.)).border_color(color(theme::MENU_BORDER))
            .bg(color(theme::DIALOG)).shadow(vec![BoxShadow { color: theme::shadow(0.5, 0.16), offset: point(px(0.), unit(24.)),
                blur_radius: unit(60.), spread_radius: px(0.), inset: false }])
            // The standard child slot scrolls the whole view. Only our middle section should scroll.
            .content({
                let view = view.clone();
                move |content, _, _| content.min_h_0().child(view.clone())
            })
    });
    input.update(cx, |input, cx| caret_to_end(input, window, cx));
}

/// Puts the caret after the trailing "补充：" so typing adds to the note, matching the prototype.
fn caret_to_end(input: &mut TextareaState, window: &mut Window, cx: &mut Context<TextareaState>) {
    let value = input.value();
    let row = value.matches('\n').count() as u32;
    let column = value.rsplit('\n').next().unwrap_or_default().encode_utf16().count() as u32;
    input.set_cursor_position(Position::new(row, column), window, cx);
}

/// Each note row is one line; replies often end with or contain line breaks.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip(text: &str, max: usize) -> String {
    let mut chars = text.chars();
    let mut result = chars.by_ref().take(max).collect::<String>();
    if chars.next().is_some() { result.push('…'); }
    result
}

fn pop(opened: Instant, window: &Window, cx: &App) -> (f32, f32) {
    let t = if cx.reduce_motion() { 1. } else { (opened.elapsed().as_secs_f32() / Duration::from_millis(220).as_secs_f32()).min(1.) };
    if t < 1. { window.request_animation_frame(); }
    let eased = crate::timeline::ease(t, [0.2, 0.8, 0.2, 1.]);
    let scale = 0.96 + 0.04 * eased;
    (scale, 6. * scale * (1. - eased))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Agent(AgentKind),
    /// A plugin's `handoffTargets` entry: only the note leaves, the conversation stays.
    External(usize),
}

struct HandoffDialog {
    source: Entity<Session>,
    note: Entity<TextareaState>,
    scroll: ScrollHandle,
    opened: Instant,
    target: Option<Target>,
    external: Vec<Offer>,
    sending: bool,
    error: String,
    _input: Subscription,
    _source: Subscription,
}

impl HandoffDialog {
    fn new(source: Entity<Session>, draft: String, external: Vec<Offer>, opened: Instant, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let note = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx);
            input.set_value(draft, window, cx);
            input
        });
        let subscription = cx.subscribe_in(&note, window, |this, _, event, window, cx| match event {
            InputEvent::PressEnter { secondary: true, .. } => this.confirm(window, cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        });
        let from = source.read(cx).agent;
        let target = AgentKind::BUILTIN.into_iter().find(|agent| *agent != from && *agent != AgentKind::Gemini && cx.global::<AgentHost>().usable(*agent))
            .map(Target::Agent);
        let observe = cx.observe(&source, |_, _, cx| cx.notify());
        Self { source, note, scroll: ScrollHandle::new(), opened, target, external, sending: false, error: String::new(),
            _input: subscription, _source: observe }
    }

    fn pick(&mut self, target: Target, cx: &mut Context<Self>) {
        if self.sending { return; }
        self.target = Some(target);
        self.error.clear();
        cx.notify();
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.target else { return; };
        if self.sending { return; }
        let note = self.note.read(cx).value().trim().to_owned();
        if note.is_empty() { return; }
        let target = match target {
            Target::Agent(agent) => agent,
            Target::External(index) => return self.send(index, note, window, cx),
        };
        match self.source.update(cx, |source, cx| source.request_handoff(target, note, cx)) {
            Ok(()) => window.close_dialog(cx),
            Err(error) => { self.error = error; cx.notify(); }
        }
    }

    fn send(&mut self, index: usize, note: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(offer) = self.external.get(index).cloned() else { return; };
        let source = self.source.read(cx);
        let (project, title) = (source.cwd.clone(), source.title().to_string());
        self.sending = true;
        self.error.clear();
        cx.notify();
        let task = cx.background_spawn({
            let point = offer.point.clone();
            async move { points::send_handoff(&crate::extensions::root(), &project, &point, &title, &note) }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(sent) => {
                    window.close_dialog(cx);
                    let link = sent.url.map(|url| format!(" · {url}")).unwrap_or_default();
                    window.push_notification(format!("已发到「{}」：{}{link}", offer.plugin_name, sent.message), cx);
                }
                Err(error) => { this.sending = false; this.error = error; cx.notify(); }
            }).ok()
        }).detach();
    }
}

impl Render for HandoffDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (scale, _) = pop(self.opened, window, cx);
        let px = |value| gpui_kit::px(value * scale);
        let source = self.source.read(cx);
        let from = source.agent;
        let busy = source.status();
        let host = cx.global::<AgentHost>();
        let choices = AgentKind::BUILTIN.into_iter().filter(|agent| *agent != from && *agent != AgentKind::Gemini && host.usable(*agent))
            .map(|agent| {
                let runtime = host.get(agent);
                let model = runtime.default_model.as_ref().map(|model|
                    if model.name.is_empty() { model.id.as_str() } else { model.name.as_str() }).unwrap_or("默认模型");
                (agent, format!("{}{} · 用 {model}", runtime.version.as_ref().map(|version| format!("{version} · ")).unwrap_or_default(), runtime.status.label()))
            }).collect::<Vec<_>>();
        let unavailable = AgentKind::BUILTIN.into_iter().filter(|agent| *agent != from && *agent != AgentKind::Gemini && !host.usable(*agent))
            .map(AgentKind::setup)
            .chain(host.candidates.iter().filter(|(setup, binary)| setup.install.is_some() && binary.is_none()).map(|(setup, _)| *setup))
            .collect::<Vec<_>>();
        let external = match self.target { Some(Target::External(index)) => self.external.get(index), _ => None };
        let agent_target = match self.target { Some(Target::Agent(agent)) => Some(agent), _ => None };
        let hint = if let Some(offer) = external {
            Some(div().text_color(color(theme::FAINT))
                .child(format!("只把上面的交接说明发给插件「{}」。这个对话不停止、不换 Agent，未处理的审批也保留。", offer.plugin_name)))
        } else { agent_target.map(|target| {
            let Some(mode) = source.handoff_mode(target) else {
                return div().text_color(color(theme::ACCENT_TEXT)).child("找不到不扩大权限的模式，不能交接。");
            };
            let next = target.descriptor().mode(mode).map_or("默认", |entry| entry.label);
            let current = source.descriptor().mode(source.mode()).map_or("默认", |entry| entry.label);
            if mode == source.mode() {
                let before = format!("权限沿用：{}「", from.descriptor().label);
                let middle = format!("」→ {}「", target.descriptor().label);
                let current_at = before.len();
                let next_at = current_at + current.len() + middle.len();
                let ink = HighlightStyle { color: Some(color(theme::TEXT_2)), ..HighlightStyle::default() };
                div().text_color(color(theme::FAINT)).child(StyledText::new(format!("{before}{current}{middle}{next}」"))
                    .with_highlights([(current_at..current_at + current.len(), ink), (next_at..next_at + next.len(), ink)]))
            } else {
                div().text_color(color(theme::ACCENT_TEXT))
                    .child(format!("权限收紧：{current} → {next}。接手后按新权限运行，不沿用旧审批。"))
            }
        }) };
        let can_confirm = (external.is_some() && !self.sending
            || choices.iter().any(|(agent, _)| Some(*agent) == agent_target && source.handoff_mode(*agent).is_some()))
            && !self.note.read(cx).value().trim().is_empty();
        let pending = source.pending().map(|pending| match pending {
            crate::session::Pending::Approval { tool, .. } => ("审批", crate::timeline::command_of(tool).to_owned()),
            crate::session::Pending::Dialog { .. } => ("提问", String::new()),
        });
        let empty = choices.is_empty();
        let selected_background = theme::Tone::new(0x1d1a14, 0xfdf6e6);
        let focus_border = color(theme::BORDER_HOVER);
        let choices = choices.into_iter().map(|(agent, details)| {
            let selected = agent_target == Some(agent);
            h_flex().id(("handoff-agent", agent.index())).role(Role::RadioButton).aria_selected(selected)
                .aria_label(agent.descriptor().label).aria_description(details.clone()).tab_index(0)
                .w_full().min_h(px(58.)).px(px(12.)).py(px(10.)).gap(px(12.)).rounded(px(11.)).border_1()
                .bg(color(if selected { selected_background } else { theme::DIALOG_FIELD }))
                .border_color(if selected { theme::alpha(theme::ACCENT, 0.6) } else { color(theme::LINE) })
                .hover(move |style| if selected { style } else { style.border_color(focus_border) })
                .focus_visible(|style| style.border_color(color(theme::TEXT_2)))
                .child(agents::mark(agent.setup(), 22.).size(px(22.)).rounded(px(6.)).text_size(px(12.)))
                .child(v_flex().flex_1().min_w_0().gap(px(2.)).items_start()
                    .child(div().text_size(px(14.)).line_height(px(18.5)).child(agent.descriptor().label))
                    .child(div().text_size(px(12.)).line_height(px(16.)).text_color(color(theme::MUTED)).child(details)))
                .child(h_flex().size(px(16.)).flex_none().rounded_full().justify_center()
                    .when(selected, |radio| radio.bg(color(theme::ACCENT))
                        .child(div().size(px(6.)).rounded_full().bg(color(selected_background))))
                    .when(!selected, |radio| radio.border_1().border_color(color(theme::Tone::new(0x55555c, 0xb1b1ba)))))
                .on_click(cx.listener(move |this, _, _, cx| this.pick(Target::Agent(agent), cx)))
                .on_key_down(cx.listener(move |this, event: &gpui_kit::KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") && !event.keystroke.modifiers.platform && !event.keystroke.modifiers.control {
                        cx.stop_propagation();
                        this.pick(Target::Agent(agent), cx);
                    }
                }))
        }).collect::<Vec<_>>();
        let outside = self.external.iter().enumerate().map(|(index, offer)| {
            let selected = external.is_some_and(|picked| std::ptr::eq(picked, offer));
            let details = if offer.detail.is_empty() { format!("来自插件「{}」", offer.plugin_name) }
                else { format!("来自插件「{}」 · {}", offer.plugin_name, offer.detail) };
            h_flex().id(("handoff-external", index)).test_support().role(Role::RadioButton).aria_selected(selected)
                .aria_label(offer.title.clone()).aria_description(details.clone()).tab_index(0)
                .w_full().min_h(px(58.)).px(px(12.)).py(px(10.)).gap(px(12.)).rounded(px(11.)).border_1()
                .bg(color(if selected { selected_background } else { theme::DIALOG_FIELD }))
                .border_color(if selected { theme::alpha(theme::ACCENT, 0.6) } else { color(theme::LINE) })
                .hover(move |style| if selected { style } else { style.border_color(focus_border) })
                .focus_visible(|style| style.border_color(color(theme::TEXT_2)))
                .child(h_flex().size(px(32.)).flex_none().justify_center().rounded(px(9.))
                    .bg(theme::alpha(theme::ACCENT, 0.12)).text_color(color(theme::ACCENT_TEXT))
                    .child(Icon::new(Lucide::Grid2x2).size(px(16.))))
                .child(v_flex().flex_1().min_w_0().gap(px(2.)).items_start()
                    .child(div().text_size(px(14.)).line_height(px(18.5)).child(offer.title.clone()))
                    .child(div().text_size(px(12.)).line_height(px(16.)).text_color(color(theme::MUTED)).child(details)))
                .child(h_flex().size(px(16.)).flex_none().rounded_full().justify_center()
                    .when(selected, |radio| radio.bg(color(theme::ACCENT))
                        .child(div().size(px(6.)).rounded_full().bg(color(selected_background))))
                    .when(!selected, |radio| radio.border_1().border_color(color(theme::Tone::new(0x55555c, 0xb1b1ba)))))
                .on_click(cx.listener(move |this, _, _, cx| this.pick(Target::External(index), cx)))
                .on_key_down(cx.listener(move |this, event: &gpui_kit::KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") && !event.keystroke.modifiers.platform && !event.keystroke.modifiers.control {
                        cx.stop_propagation();
                        this.pick(Target::External(index), cx);
                    }
                }))
        }).collect::<Vec<_>>();
        let has_outside = !outside.is_empty();
        let body = v_flex().flex_none()
            .child(div().mt(px(8.)).text_size(px(13.)).text_color(color(theme::MUTED)).line_height(relative(1.5))
                .child(format!("现在由 {} 运行。接手的 Agent 先读交接说明，再看目录、Git 状态和测试，接着做。上面的记录都保留。", from.descriptor().label)))
            .when(busy != Status::Idle && external.is_none(), |body| body.child(h_flex().id("handoff-warning").test_support().mt(px(14.)).gap(px(8.)).py(px(9.)).px(px(12.)).rounded(px(10.))
                .border_1().border_color(theme::alpha(theme::ACCENT, 0.22)).bg(theme::alpha(theme::ACCENT, 0.08))
                .text_size(px(13.)).line_height(px(18.5)).text_color(color(theme::ACCENT_TEXT))
                .child(Icon::new(Lucide::Shield).size(px(14.)).flex_none())
                .child(v_flex().min_w_0().gap(px(4.)).child(pending.as_ref().map_or_else(
                    || format!("{} 正在运行，交接会先停止这次运行。", from.descriptor().label),
                    |(kind, _)| format!("有 1 项{kind}未处理：交接会取消它，不会代你同意或回答。")))
                    .when_some(pending.filter(|(_, command)| !command.is_empty()),
                        |text, (_, command)| text.child(div().font_family(cx.theme().mono_font_family.clone()).text_size(px(12.)).child(command))))))
            .child(div().mt(px(16.)).mb(px(6.)).text_size(px(12.5)).text_color(color(theme::MUTED)).child("接手的 Agent"))
            .child(v_flex().gap(px(6.)).children(choices)
                .when(empty, |body| body.child(div().px(px(2.)).pt(px(2.)).text_size(px(12.)).text_color(color(theme::FAINT)).child("没有其他能用的 Agent。")))
                .when(!unavailable.is_empty(), |body| body.child(h_flex().gap(px(6.)).px(px(2.)).pt(px(2.)).flex_wrap()
                    .text_size(px(12.)).text_color(color(theme::FAINT))
                    .children(unavailable.iter().map(|setup| div().opacity(0.7).child(
                        agents::mark(*setup, 14.).size(px(14.)).rounded(px(4.)).text_size(px(9.)))))
                    .child(format!("{} 未安装或已停用", unavailable.iter().map(|setup| setup.name).collect::<Vec<_>>().join("、")))
                    .child(div().id("handoff-manage").role(Role::Link).tab_index(0).underline().cursor_pointer()
                        .text_color(color(theme::MUTED)).focus_visible(|style| style.text_color(color(theme::TEXT))
                        ).on_click(|_, window, cx| open_settings(window, cx))
                        .on_key_down(|event, window, cx| if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            cx.stop_propagation();
                            open_settings(window, cx);
                        }).child("管理智能体"))))
                .when(has_outside, |body| body.child(div().id("handoff-outside").px(px(2.)).pt(px(8.))
                    .text_size(px(12.)).text_color(color(theme::FAINT)).child("交给外部")).children(outside)))
            .child(h_flex().mt(px(16.)).mb(px(6.)).gap(px(6.)).text_size(px(12.5)).text_color(color(theme::MUTED))
                .child("交接说明").child(div().text_color(color(theme::FAINT)).child("按可见的对话自动生成，可以改")))
            .child(div().id("handoff-note-field")
                // Like the prototype's plain textarea: Tab leaves the note so the buttons stay reachable.
                .capture_action(|_: &IndentInline, window, cx| { cx.stop_propagation(); window.focus_next(cx); })
                .capture_action(|_: &OutdentInline, window, cx| { cx.stop_propagation(); window.focus_prev(cx); })
                .h(px(132.)).rounded(px(10.)).border_1()
                .border_color(if self.note.focus_handle(cx).is_focused(window) { focus_border } else { color(theme::LINE) }).bg(color(theme::DIALOG_FIELD))
                .child(Textarea::new(&self.note).aria_label("交接说明").h(relative(1.)).appearance(false)
                    .px(px(4.)).py(px(2.)).text_size(px(13.)).line_height(relative(1.6))))
            .children(hint.map(|hint| hint.mt(px(6.)).text_size(px(12.))))
            .when(!self.error.is_empty(), |body| body.child(div().text_size(px(12.)).text_color(color(theme::RED)).child(self.error.clone())));
        v_flex().id("handoff-dialog").key_context(DIALOG_CONTEXT).flex_1().min_h_0()
            .on_key_down(cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                if event.keystroke.key == "enter" && (event.keystroke.modifiers.platform || event.keystroke.modifiers.control) {
                    cx.stop_propagation();
                    this.confirm(window, cx);
                }
            }))
            .child(h_flex().id("handoff-title").test_support().flex_none().gap(px(8.)).text_size(px(15.)).line_height(px(20.)).font_semibold()
                .child(Icon::new(Lucide::ArrowRightLeft).size(px(16.))).child("交给其他 Agent"))
            .child(div().id("handoff-body").min_h_0().mx(px(-18.))
                .overflow_y_scroll().track_scroll(&self.scroll).vertical_scrollbar(&self.scroll).test_support()
                .child(body.px(px(18.))))
            .child(h_flex().flex_none().justify_end().mt(px(18.)).gap(px(8.))
                .child(Button::new("cancel-handoff").ghost().h(px(32.)).px(px(14.)).rounded(px(9.)).label("取消").on_click(|_, window, cx| window.close_dialog(cx)))
                .child(Button::new("confirm-handoff").primary().h(px(32.)).px(px(14.)).rounded(px(9.)).disabled(!can_confirm)
                    .child(h_flex().gap(px(8.)).child(match external {
                        Some(_) if self.sending => "正在发送…".to_owned(),
                        Some(offer) => format!("发送到「{}」", offer.plugin_name),
                        None => "交接".to_owned(),
                    }).when(!self.sending, |label| label.child(div().text_size(px(11.)).opacity(0.6).child("⌘⏎"))))
                    .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx)))))
    }
}

fn open_settings(window: &mut Window, cx: &mut App) {
    window.close_dialog(cx);
    Workspace::with_global(window, cx, |workspace, window, cx| workspace.open_agent_settings(window, cx));
}
