use gpui_kit::{
    AnyElement, App, AppContext as _, Entity, FontWeight, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, WeakEntity,
    Window, div, px, relative,
    assets::IconName as Icon,
    component::{Icon as Glyph, h_flex, v_flex, input::{Textarea, TextareaState}},
    prelude::FluentBuilder as _,
};

use crate::{
    extensions::settings::{action, show_page_permissions},
    session::{Session, SessionEvent},
    task_sources::{self as tasks, Card, Decision, Operation},
    theme::{self, color},
    workspace::Workspace,
};

fn visible(session: &Session, anchor: usize) -> Option<&Card> {
    let card = session.task_card.as_ref().filter(|card| card.anchor == anchor)?;
    let agent_core::ItemKind::Assistant { text, streaming: false } = &session.items.get(anchor)?.kind else { return None; };
    (tasks::answer_digest(text) == card.answer_digest).then_some(card)
}

fn activate(session: &Entity<Session>, anchor: usize, command: &'static str, window: &mut Window, cx: &mut App) {
    session.update(cx, |state, cx| {
        let Some(mut card) = visible(state, anchor).cloned() else { return; };
        let project = state.project().to_owned();
        let Some(target) = tasks::target_for(&project, &card.link) else { return; };
        if state.archived() || state.task_card_busy { return; }
        if card.decision == Decision::Failed { card.decision = Decision::Ask; }
        match (card.decision, command) {
            (Decision::Ask, "comment" | "resolve" | "activate") => {
                let operation = match command { "resolve" => Operation::Resolve, "activate" => Operation::Activate, _ => Operation::Comment };
                if operation != card.operation && operation.allowed(&card.link.task.status) {
                    card.operation = operation;
                    let _ = state.set_task_card(card, cx);
                }
            }
            (Decision::Ask, "fixed" | "bydesign" | "duplicate" | "notrepro" | "postponed" | "willnotfix") => {
                card.resolution = command.into();
                if command == "duplicate" && state.task_duplicate_editor.is_none() {
                    state.task_duplicate_editor = Some(cx.new(|cx| {
                        let mut input = gpui_kit::component::input::InputState::new(window, cx).placeholder("重复的 Bug 编号");
                        input.set_value(card.duplicate.clone(), window, cx);
                        input
                    }));
                }
                let _ = state.set_task_card(card, cx);
            }
            (Decision::Ask, "edit") => {
                state.task_card_editor = Some(cx.new(|cx| {
                    let mut editor = TextareaState::new(window, cx).auto_grow(4, 8).submit_on_enter(false);
                    editor.set_value(card.note.clone(), window, cx);
                    editor.focus(window, cx);
                    editor
                }));
                state.refresh_task_card(anchor, cx);
            }
            (Decision::Ask, "cancel") => {
                state.task_card_editor = None;
                state.refresh_task_card(anchor, cx);
            }
            (Decision::Ask, "skip") => {
                card.decision = Decision::Skipped;
                let _ = state.set_task_card(card, cx);
            }
            (Decision::Skipped, "reopen") => {
                card.decision = Decision::Ask;
                let _ = state.set_task_card(card, cx);
            }
            (Decision::Ask, "write") => {
                if tasks::offline(&target, &project, &card.link.revision) { return; }
                if tasks::shared(&target.view) && !tasks::config(&target, &project).is_some_and(|cfg| tasks::can_write_bug(&cfg, &card.link.task.id)) { return; }
                if card.operation == Operation::Resolve && card.resolution == "duplicate" {
                    if let Some(input) = &state.task_duplicate_editor { card.duplicate = input.read(cx).value().trim().into(); }
                    if card.duplicate.parse::<u32>().ok().is_none_or(|id| id == 0) || card.duplicate == card.link.task.id {
                        cx.emit(SessionEvent::Notify("请输入另一个有效的 Bug 编号".into()));
                        return;
                    }
                }
                if let Some(editor) = &state.task_card_editor {
                    card.note = editor.read(cx).value().trim().to_owned();
                }
                if card.note.trim().is_empty() || card.note.len() > 4096 {
                    cx.emit(SessionEvent::Notify("说明不能为空，也不能超过 4096 字节".into()));
                    return;
                }
                let Some(id) = state.conversation_id() else { return; };
                card.decision = Decision::Unknown;
                if !tasks::begin_write(id, &card) {
                    cx.emit(SessionEvent::Notify("写回已处理，或无法保存写回记录".into()));
                    return;
                }
                state.task_card = Some(card.clone());
                state.task_card_busy = true;
                state.task_card_editor = None;
                state.refresh_task_card(anchor, cx);
                cx.spawn(async move |session, cx| {
                    let (card, result) = cx.background_spawn(async move {
                        let mut card = card;
                        let result = tasks::write(&project, &card).and_then(|()| {
                            card.decision = Decision::Done;
                            tasks::save_card(id, &card)
                        });
                        if let Err(error) = &result {
                            card.decision = if error.starts_with("未提交") { Decision::Failed } else if error.starts_with("记录已变更") { Decision::Conflict } else { Decision::Unknown };
                            card.feedback = error.clone();
                            let _ = tasks::save_card(id, &card);
                        }
                        (card, result)
                    }).await;
                    let _ = session.update(cx, |state, cx| {
                        if state.conversation_id() != Some(id) { return; }
                        state.task_card_busy = false;
                        state.task_card = Some(card);
                        if result.is_ok() {
                            cx.emit(SessionEvent::Notify("已写回任务来源".into()));
                        } else {
                            cx.emit(SessionEvent::Notify(result.unwrap_err().into()));
                        }
                        state.refresh_task_card(anchor, cx);
                    });
                }).detach();
            }
            _ => {}
        }
    });
}

pub(crate) fn render(session: &Entity<Session>, workspace: &WeakEntity<Workspace>, anchor: usize, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let conversation = session.read(cx);
    let card = visible(conversation, anchor)?;
    let project = conversation.project().to_owned();
    let target = tasks::target_for(&project, &card.link);
    let active = target.is_some() && !conversation.archived();
    let offline = target.as_ref().is_some_and(|target| tasks::offline(target, &project, &card.link.revision));
    let active_edit = active && conversation.task_card_editor.is_some();
    let provider = card.link.provider.clone();
    let config = target.as_ref().and_then(|target| tasks::config(target, &project));
    let readonly = target.as_ref().is_some_and(|target| tasks::shared(&target.view)) && !config.as_ref().is_some_and(|cfg| tasks::can_write_bug(cfg, &card.link.task.id));
    let decision = card.decision;
    let busy = conversation.task_card_busy;
    let caption = if busy { "正在写回…" } else { match decision {
        Decision::Ask if !active => "插件不可用",
        Decision::Ask if readonly => "当前连接只读",
        Decision::Ask => "等待确认",
        Decision::Conflict => "记录已变更",
        Decision::Failed => "写回失败",
        Decision::Skipped => "没有写回",
        Decision::Unknown => "结果待核对",
        Decision::Done => "已写回",
    }};
    let button = |command, title, primary| {
        let session = session.clone();
        card_button(command, None, title, primary, move |window, cx| activate(&session, anchor, command, window, cx))
    };
    let mut footer = h_flex().gap(px(8.)).flex_wrap();
    let external = target.as_ref().and_then(|target| tasks::external(target, &project, &card.link.revision, &card.link.task.path));
    if active && !busy && !(offline && decision == Decision::Ask) {
        footer = match decision {
            Decision::Ask if active_edit => footer.child(button("write", "确认写回".into(), true)).child(button("cancel", "取消".into(), false)),
            Decision::Ask if readonly => {
                let workspace = workspace.clone();
                let target = target.clone().unwrap();
                footer.child(card_button("connection", Some(Icon::Settings), "连接设置".into(), false, move |window, cx| {
                    let _ = workspace.update(cx, |workspace, cx| workspace.open_task_connection(target.clone(), window, cx));
                })).child(button("skip", "先不写".into(), false))
            }
            Decision::Ask => footer.child(button("write", "确认写回".into(), true))
                .child(button("edit", "编辑说明".into(), false)).child(button("skip", "先不写".into(), false)),
            Decision::Skipped => footer.child(button("reopen", "改为写回…".into(), false)),
            Decision::Failed if !readonly => footer.child(button("write", "重试".into(), true)).child(button("skip", "先不写".into(), false)),
            Decision::Failed | Decision::Conflict | Decision::Done | Decision::Unknown => footer.when_some(external, |footer, url| footer
                .child(card_button("external", Some(Icon::ExternalLink), format!("在{provider}打开").into(), false, move |_, cx| cx.open_url(&url)))),
        };
    } else if !busy && target.is_none() {
        let workspace = workspace.clone();
        let plugin = card.link.plugin.clone();
        footer = footer.child(card_button("manage", Some(Icon::Settings), "管理插件".into(), false, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| show_page_permissions(workspace, &plugin, window, cx));
        }));
    }
    let label = if active_edit {
        "改好说明后写回，按回车只换行。".to_owned()
    } else { match decision {
        Decision::Ask if !active => "任务来源已停用、不可用或连接已改变。只保留当时的文字，写回按钮已收回。".into(),
        Decision::Ask if offline => format!("连不上{provider}，请在待办页刷新连接后再写回。"),
        Decision::Ask if !readonly => format!("{} · 当前{}", card.link.task.label(), card.link.task.status),
        Decision::Ask => format!("{} · 当前{} · 拟{}", card.link.task.label(), card.link.task.status, card.operation.label()),
        Decision::Conflict | Decision::Failed => card.feedback.clone(),
        Decision::Skipped => "这次没有写回。之后仍可在原系统处理。".into(),
        Decision::Unknown if busy => "正在向任务来源提交。".into(),
        Decision::Unknown => "未确认远端是否已处理。请先在原系统核对，Peregrine 不会自动重试。".into(),
        Decision::Done => format!("已向{}提交「{}」和说明。", card.link.task.label(), card.operation.label()),
    }};
    let editor = conversation.task_card_editor.as_ref().filter(|_| active_edit);
    let note = card.note.clone();
    let editing = decision == Decision::Ask && active && !readonly && !busy;
    let title = format!("写回 {}", card.link.task.label());
    let _ = window;
    Some(v_flex().id("plugin-task-card").test_support().w_full().mt(px(3.)).mb(px(22.))
        .rounded(px(12.)).border_1().border_color(color(theme::LINE)).bg(color(theme::LANE))
        .child(h_flex().h(px(38.)).px(px(14.)).gap(px(8.)).border_b_1().border_color(color(theme::LINE_SOFT))
            .child(Glyph::new(if active { Icon::Target } else { Icon::Lock }).size(px(14.)).text_color(color(theme::ACCENT_TEXT)))
            .child(div().text_size(px(12.)).text_color(color(theme::FAINT)).child(provider.clone()))
            .child(div().flex_1().truncate().text_size(px(13.)).font_weight(FontWeight::MEDIUM).child(title))
            .child(div().text_size(px(11.5)).text_color(color(if decision == Decision::Done { theme::GREEN } else { theme::MUTED })).child(caption)))
        .child(v_flex().px(px(14.)).pt(px(12.)).gap(px(8.)).text_color(color(theme::TEXT_2)).text_size(px(13.))
            .child(div().line_height(relative(1.55)).child(label))
            .when(editing, |body| body.child(h_flex().gap(px(6.)).flex_wrap().child("写回操作").children(
                [("comment", Operation::Comment), ("resolve", Operation::Resolve), ("activate", Operation::Activate)].into_iter()
                    .filter(|(_, op)| op.allowed(&card.link.task.status))
                    .map(|(key, op)| {
                        let session = session.clone();
                        let icon = if op == card.operation { Icon::CircleCheck } else { Icon::Circle };
                        card_button(key, Some(icon), op.label().into(), false,
                            move |window, cx| activate(&session, anchor, key, window, cx))
                    }))))
            .child(v_flex().id(("task-write-fields", anchor)).gap(px(8.)).w_full()
                .when(editing, |fields| fields.h(px(156.)).flex_none().overflow_y_scroll())
                .when(editing && card.operation == Operation::Resolve, |body| body.child(h_flex().gap(px(6.)).flex_wrap()
                .children([("fixed","已解决"),("bydesign","设计如此"),("duplicate","重复 Bug"),("notrepro","无法重现"),("postponed","延期"),("willnotfix","不予解决")].into_iter()
                .map(|(key, label)| button(key, label.into(), card.resolution == key))))
                .when(card.resolution == "duplicate", |body| body.when_some(conversation.task_duplicate_editor.as_ref(), |body, input| body.child(gpui_kit::component::input::Input::new(input))))
                .child(h_flex().gap(px(6.)).flex_wrap().child("解决版本").children(card.link.task.resolve.iter().flat_map(|resolve| &resolve.builds).map(|(key, label)| {
                    let session = session.clone();
                    let build = key.clone();
                    card_button(format!("task-build-{key}"), None, label.clone().into(), card.build == *key, move |_, cx| {
                        session.update(cx, |state, cx| {
                            if !state.task_card_busy && let Some(mut card) = visible(state, anchor).cloned().filter(|card| card.decision == Decision::Ask) {
                                card.build = build.clone();
                                state.set_task_card(card, cx);
                            }
                        });
                    })
                }))))
                .when_some(editor, |body, editor| body.child(Textarea::new(editor).aria_label("写回说明")))
                .when(editor.is_none() && (decision != Decision::Done || !active), |body| body.child(div()
                .p(px(10.)).rounded(px(8.)).bg(color(theme::RAISED)).line_height(relative(1.55))
                .child(gpui_kit::component::text::TextView::markdown(("task-note", anchor), note).selectable(true).style(crate::timeline::prose_style()))))))
        .child(footer.px(px(14.)).py(px(12.)).child(div().flex_1()).child(div().text_size(px(11.5))
            .text_color(color(theme::FAINT)).child(config.map_or_else(|| provider.clone(), |cfg| format!("{} · 以 {} 身份写入", provider, cfg.account)))))
        .into_any_element())
}

pub(crate) fn card_button(id: impl Into<gpui_kit::ElementId>, icon: Option<Icon>, title: SharedString, primary: bool,
    run: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let run = std::rc::Rc::new(run);
    let key = run.clone();
    action(id, icon, title, primary)
        .on_click(move |_, window, cx| run(window, cx))
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                key(window, cx);
            }
        }).into_any_element()
}
