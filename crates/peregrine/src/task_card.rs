use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, App, AppContext as _, Entity, FontWeight, InteractiveElement as _, IntoElement, Role,
    KeyDownEvent, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, WeakEntity,
    Window, div, px, relative,
    assets::IconName as Icon,
    base::Disableable as _,
    component::{button::Button, menu::{DropdownMenu as _, PopupMenuItem}},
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

fn activate(session: &Entity<Session>, anchor: usize, command: &str, window: &mut Window, cx: &mut App) {
    session.update(cx, |state, cx| {
        let Some(mut card) = visible(state, anchor).cloned() else { return; };
        let project = state.project().to_owned();
        let Some(target) = tasks::target_for(&project, &card.link) else { return; };
        if state.archived() || state.task_card_busy { return; }
        let displayed = card.clone();
        if card.decision == Decision::Failed { card.decision = Decision::Ask; }
        match (card.decision, command) {
            (Decision::Ask, command) if command.starts_with("operation:") => {
                let Ok(operation) = serde_json::from_value::<Operation>(serde_json::json!(&command["operation:".len()..])) else {return;};
                if operation != card.operation && operation.permitted(&target, &card.link.task) {
                    card.fields.clear();
                    card.operation = operation;
                    let _ = state.set_task_card(card, cx);
                }
            }
            (Decision::Ask, cmd) if cmd.starts_with("build:") && card.operation == Operation::Resolve => {
                let build = &cmd["build:".len()..];
                if card.link.task.resolve.as_ref().is_some_and(|r| r.builds.iter().any(|(id, _)| id == build)) {
                    card.build = build.to_owned();
                    let _ = state.set_task_card(card, cx);
                }
            }
            (Decision::Ask, cmd) if cmd.starts_with("resolution:") && card.operation == Operation::Resolve => {
                let command = &cmd["resolution:".len()..];
                if tasks::resolve_options(&target).is_some_and(|r| !r.choices.iter().any(|(key,_)| key == command)) {return;}
                card.resolution = command.into();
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
                state.task_card_editor = None;
                card.decision = Decision::Skipped;
                let _ = state.set_task_card(card, cx);
            }
            (Decision::Skipped, "reopen") => {
                card.decision = Decision::Ask;
                let _ = state.set_task_card(card, cx);
            }
            (Decision::Ask, "write") => {
                if tasks::offline(&target, &project, &card.link.revision) { return; }
                if tasks::shared(&target.view) && !tasks::config(&target, &project).is_some_and(|cfg| tasks::may_propose(&target, &cfg, &card.link.task.id)) { return; }
                for (key,input) in &state.task_field_editors {
                    card.fields.insert(key.clone(),input.read(cx).value().trim().to_string());
                }
                if let Err(error)=tasks::check_fields(&target,&card.link.task,card.operation,&card.fields,true) {
                    cx.emit(SessionEvent::Notify(error.into()));
                    return;
                }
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
                let confirmation = match tasks::begin_write(id, &project, &target, &displayed, card.clone()) {
                    Ok(confirmation) => confirmation,
                    Err(error) => {
                        cx.emit(SessionEvent::Notify(error.into()));
                        return;
                    }
                };
                card.decision = Decision::Unknown;
                state.task_card = Some(card);
                state.task_card_busy = true;
                state.task_card_editor = None;
                state.refresh_task_card(anchor, cx);
                cx.spawn(async move |session, cx| {
                    let (card, result) = cx.background_spawn(async move { confirmation.commit() }).await;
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

fn dropdown(
    session: &Entity<Session>, anchor: usize, field: &'static str, label: &str,
    current: &str, choices: Vec<(String, String)>,
) -> AnyElement {
    let current = current.to_owned();
    let value = choices.iter().find(|(key, _)| key == &current)
        .map(|(_, label)| label.clone()).unwrap_or_else(|| current.clone());
    let session = session.clone();
    div().id(field).test_support().child(Button::new((field, anchor)).outline().h(px(24.)).px(px(7.)).rounded(px(6.))
        .text_size(px(12.)).accessibility_label(format!("{label} {value}"))
        .disabled(choices.is_empty())
        .child(h_flex().gap(px(8.)).text_color(color(theme::TEXT))
            .child(div().max_w(px(145.)).truncate().child(value))
            .child(Glyph::new(Icon::ChevronDown).size(px(12.)).text_color(color(theme::MUTED))))
        .dropdown_menu(move |mut menu, _, _| {
            for (key, label) in &choices {
                let session = session.clone();
                let cmd = format!("{field}:{key}");
                menu = menu.item(PopupMenuItem::new(label.clone()).checked(key == &current)
                    .on_click(move |_, window, cx| activate(&session, anchor, &cmd, window, cx)));
            }
            menu.min_w(px(144.))
        })).into_any_element()
}

fn operation_picker(
    session: &Entity<Session>, anchor: usize, selected: Operation, choices: Vec<(Operation, String)>,
) -> AnyElement {
    let count = choices.len();
    h_flex().p(px(2.)).gap(px(2.)).rounded(px(8.)).border_1().border_color(color(theme::LINE_SOFT))
        .bg(color(theme::FIELD)).flex_wrap().min_w_0()
        .children(choices.into_iter().enumerate().map(|(index, (op, label))| {
            let active = op == selected;
            let cmd = format!("operation:{}", op.id());
            let pointer = session.clone();
            let keyboard = session.clone();
            let key = cmd.clone();
            h_flex().id(cmd.clone()).test_support().role(Role::RadioButton).aria_label(label.clone())
                .aria_selected(active).tab_index(0).cursor_pointer().flex_none()
                .h(px(22.)).px(px(9.)).rounded(px(6.)).text_size(px(12.))
                .text_color(color(if active { theme::TEXT } else { theme::MUTED }))
                .when(active, |item| item.bg(color(if theme::is_dark() { theme::RAISED_2 } else { theme::RAISED })))
                .when(active && !theme::is_dark(), |item| item.shadow(vec![gpui_kit::BoxShadow {
                    color: theme::shadow(0., 0.1), offset: gpui_kit::point(px(0.), px(1.)),
                    blur_radius: px(2.), spread_radius: px(0.), inset: false,
                }]))
                .hover(|item| item.text_color(color(theme::TEXT)))
                .focus_visible(|item| item.shadow(vec![gpui_kit::BoxShadow {
                    color: color(theme::ACCENT_TEXT), offset: gpui_kit::point(px(0.), px(0.)),
                    blur_radius: px(0.), spread_radius: px(1.), inset: false,
                }]))
                .child(label)
                .on_click(move |_, window, cx| activate(&pointer, anchor, &cmd, window, cx))
                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                    match event.keystroke.key.as_str() {
                        "enter" | "space" => activate(&keyboard, anchor, &key, window, cx),
                        "left" if index > 0 => window.focus_prev(cx),
                        "right" if index + 1 < count => window.focus_next(cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                })
        })).into_any_element()
}

pub(crate) fn render(session: &Entity<Session>, workspace: &WeakEntity<Workspace>, anchor: usize, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let initial=session.read(cx);
    let draft=visible(initial,anchor)?;
    if matches!(draft.decision, Decision::Ask | Decision::Failed) && initial.task_field_editors.is_empty() &&
        let Some(t)=tasks::target_for(initial.project(),&draft.link) &&
        let Some(a)=t.view.task.as_ref().and_then(|s|s.action(draft.operation.id(),draft.link.task.kind,&draft.link.task.status)) &&
        !a.fields.is_empty() {
        let values=draft.fields.clone();
        session.update(cx,|state,cx|{
            for f in &a.fields {
                state.task_field_editors.insert(f.id.clone(),cx.new(|cx|{
                    let mut input=gpui_kit::component::input::InputState::new(window,cx).placeholder(f.placeholder.clone());
                    if let Some(value)=values.get(&f.id) {input.set_value(value.clone(),window,cx);}
                    input
                }));
            }
        });
    }
    let state = session.read(cx);
    let draft = visible(state, anchor)?;
    if matches!(draft.decision, Decision::Ask | Decision::Failed) && draft.operation == Operation::Resolve
        && draft.resolution == "duplicate" && state.task_duplicate_editor.is_none()
        && let Some(target) = tasks::target_for(state.project(), &draft.link) {
        let value = draft.duplicate.clone();
        let label = tasks::resolve_options(&target).map_or("重复的 Bug 编号", |r| &r.duplicate_label).to_owned();
        session.update(cx, |state, cx| {
            state.task_duplicate_editor = Some(cx.new(|cx| {
                let mut input = gpui_kit::component::input::InputState::new(window, cx).placeholder(label);
                input.set_value(value, window, cx);
                input
            }));
        });
    }
    let conversation = session.read(cx);
    let card = visible(conversation, anchor)?;
    let project = conversation.project().to_owned();
    let target = tasks::target_for(&project, &card.link);
    let active = target.is_some() && !conversation.archived();
    let offline = target.as_ref().is_some_and(|target| tasks::offline(target, &project, &card.link.revision));
    let active_edit = active && conversation.task_card_editor.is_some();
    let provider = card.link.provider.clone();
    let config = target.as_ref().and_then(|target| tasks::config(target, &project));
    let options = target.as_ref().and_then(tasks::resolve_options);
    let choices = options.map_or_else(|| vec![("fixed","已解决"),("bydesign","设计如此"),("duplicate","重复 Bug"),("notrepro","无法重现"),("postponed","延期"),("willnotfix","不予解决")],
        |r| r.choices.iter().map(|(key,label)| (key.as_str(),label.as_str())).collect());
    let readonly = target.as_ref().is_some_and(|target| tasks::shared(&target.view)
        && !config.as_ref().is_some_and(|cfg| tasks::may_propose(target, cfg, &card.link.task.id)));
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
    let button = |command: &'static str, title: SharedString, primary| {
        let session = session.clone();
        let small = action(command, None, title, primary).h(px(26.)).rounded(px(7.))
            .text_size(px(12.)).font_weight(FontWeight::MEDIUM);
        trigger(small, move |window, cx| activate(&session, anchor, command, window, cx))
    };
    let mut footer = h_flex().gap(px(8.)).flex_wrap();
    let external = target.as_ref().and_then(|target| tasks::external(target, &project, &card.link.revision, &card.link.task.path));
    if active && !busy && !(offline && decision == Decision::Ask) {
        footer = match decision {
            Decision::Ask | Decision::Failed if active_edit && !readonly => footer.child(button("write", "确认写回".into(), true))
                .child(button("cancel", "取消编辑".into(), false)).child(button("skip", "先不写".into(), false)),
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
            Decision::Failed if !readonly => footer.child(button("write", "重试".into(), true))
                .child(button("edit", "编辑说明".into(), false)).child(button("skip", "先不写".into(), false)),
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
    let spec=target.as_ref().and_then(|t|t.view.task.as_ref());
    let action=spec.and_then(|s|s.action(card.operation.id(),card.link.task.kind,&card.link.task.status));
    let action_label=action.map_or(card.operation.label(),|a|a.label.as_str());
    let operations=spec.map_or_else(||vec![Operation::Comment,Operation::Resolve,Operation::Activate], |s|
        s.operations.iter().filter_map(|a|serde_json::from_value(serde_json::json!(a.id)).ok()).collect());
    let label = match decision {
        Decision::Ask if !active => "任务来源已停用、不可用或连接已改变。只保留当时的文字，写回按钮已收回。".into(),
        Decision::Ask if offline => format!("连不上{provider}，请在待办页刷新连接后再写回。"),
        Decision::Ask if !readonly => format!("{} · 当前{}", card.link.task.label(), card.link.task.status),
        Decision::Ask => format!("{} · 当前{} · 拟{}", card.link.task.label(), card.link.task.status, action_label),
        Decision::Conflict | Decision::Failed => card.feedback.clone(),
        Decision::Skipped => "这次没有写回。之后仍可在原系统处理。".into(),
        Decision::Unknown if busy => "正在向任务来源提交。".into(),
        Decision::Unknown => "未确认远端是否已处理。请先在原系统核对，Peregrine 不会自动重试。".into(),
        Decision::Done => format!("已向{}提交「{}」和说明。", card.link.task.label(), action_label),
    };
    let editor = conversation.task_card_editor.as_ref().filter(|_| active_edit);
    let note = card.note.clone();
    let editing = matches!(decision, Decision::Ask | Decision::Failed) && active && !readonly && !busy;
    let title = format!("写回 {}", card.link.task.label());
    let frame = v_flex().id("plugin-task-card").test_support().w_full().mt(px(3.)).mb(px(22.))
        .rounded(px(12.)).border_1().border_color(color(theme::LINE)).bg(color(if theme::is_dark() { theme::LANE } else { theme::MAIN }))
        .child(h_flex().h(px(38.)).px(px(14.)).gap(px(8.)).border_b_1().border_color(color(theme::LINE_SOFT))
            .child(Glyph::new(if active { Icon::Target } else { Icon::Lock }).size(px(14.)).text_color(color(theme::ACCENT_TEXT)))
            .child(div().text_size(px(12.)).text_color(color(theme::FAINT)).child(provider.clone()))
            .child(div().flex_1().truncate().text_size(px(13.)).font_weight(FontWeight::MEDIUM).child(title))
            .child(div().text_size(px(13.)).text_color(color(theme::TEXT_2)).child(caption)))
        .child(v_flex().px(px(14.)).pt(px(12.)).pb(px(4.)).text_color(color(theme::TEXT_2)).text_size(px(13.))
            .child(div().line_height(relative(1.6)).child(label))
            .when(editing, |body| {
                let choices = operations.into_iter()
                    .filter(|op| target.as_ref().is_some_and(|t| op.permitted(t, &card.link.task)))
                    .map(|op| {
                        let label = spec.and_then(|s| s.action(op.id(), card.link.task.kind, &card.link.task.status))
                            .map_or_else(|| op.label().to_owned(), |a| a.label.clone());
                        (op, label)
                    }).collect();
                body.child(h_flex().mt(px(6.)).mb(px(4.)).gap_x(px(18.)).gap_y(px(4.)).flex_wrap()
                    .text_size(px(12.)).text_color(color(theme::MUTED)).child("写回操作")
                    .child(operation_picker(session, anchor, card.operation, choices)))
            })
            // The operation and footer stay put when the form wraps or grows.
            .child(v_flex().id(("task-write-fields", anchor)).w_full()
                .when(editing, |fields| fields.h(px(156.)).flex_none().overflow_y_scroll())
                .when(editing && card.operation == Operation::Resolve, |body| {
                    let resolutions = choices.into_iter().map(|(id, text)| (id.to_owned(), text.to_owned())).collect();
                    let builds = card.link.task.resolve.as_ref().map(|r| r.builds.clone()).unwrap_or_default();
                    let build_label = options.map_or("解决版本", |r| r.build_label.as_str());
                    body.child(h_flex().flex_none().mt(px(6.)).flex_wrap().gap_x(px(18.)).gap_y(px(4.))
                        .text_size(px(12.)).text_color(color(theme::MUTED))
                        .child(h_flex().gap(px(18.)).child("解决方案")
                            .child(dropdown(session, anchor, "resolution", "解决方案", &card.resolution, resolutions)))
                        .child(h_flex().gap(px(18.)).child(build_label.to_owned())
                            .child(dropdown(session, anchor, "build", build_label, &card.build, builds)))
                        .when(card.resolution == "duplicate", |row| row.when_some(conversation.task_duplicate_editor.as_ref(),
                            |row, input| row.child(div().w(px(152.)).child(gpui_kit::component::input::Input::new(input))))))
                })
                .children(action.into_iter().flat_map(|a| &a.fields).map(|f| {
                    let mut row=v_flex().mt(px(6.)).flex_none().gap(px(4.)).child(f.label.clone());
                    if editing && let Some(input)=conversation.task_field_editors.get(&f.id) {
                        row=row.child(gpui_kit::component::input::Input::new(input));
                        if !f.help.is_empty() {row=row.child(f.help.clone());}
                    } else if let Some(value)=card.fields.get(&f.id) { row=row.child(value.clone()); }
                    row
                }))
                .child(div().mt(px(8.)).mb(px(4.)).flex_none().px(px(12.)).py(px(8.))
                    .rounded_r(px(8.)).bg(color(theme::RAISED)).text_color(color(theme::TEXT_2))
                    .line_height(relative(1.6)).text_size(px(13.))
                    .when_some(editor, |quote, editor| quote.min_h(px(92.)).border_1().border_l_2()
                        .border_color(color(theme::ACCENT))
                        .child(Textarea::new(editor).appearance(false).aria_label("写回说明")))
                    .when(editor.is_none(), |quote| quote.border_l_2().border_color(color(theme::LINE))
                        .child(gpui_kit::component::text::TextView::markdown(("task-note", anchor), note)
                            .selectable(true).style(crate::timeline::prose_style()))))))
        .child(footer.px(px(14.)).pt(px(10.)).pb(px(12.)).child(div().flex_1()).child(div().text_size(px(11.5))
            .text_color(color(theme::FAINT)).child(config.map_or_else(|| provider.clone(), |cfg| format!("{} · 以 {} 身份写入", provider, cfg.account)))));
    Some(if cx.reduce_motion() {
        frame.into_any_element()
    } else {
        frame.with_animation(("task-card-in", anchor),
            Animation::new(std::time::Duration::from_millis(180)).with_easing(|t| theme::ease(t, [0., 0., 0.58, 1.])),
            |card, t| card.opacity(t)).into_any_element()
    })
}

pub(crate) fn card_button(id: impl Into<gpui_kit::ElementId>, icon: Option<Icon>, title: SharedString, primary: bool,
    run: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    trigger(action(id, icon, title, primary), run)
}

fn trigger(button: impl IntoElement + gpui_kit::StatefulInteractiveElement,
    run: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let run = std::rc::Rc::new(run);
    let key = run.clone();
    button
        .on_click(move |_, window, cx| run(window, cx))
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                key(window, cx);
            }
        }).into_any_element()
}
