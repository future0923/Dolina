use super::*;
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogEntrance,
    input::{Enter, Input, InputState},
};

impl Workspace {

    pub(super) fn archive_sidebar_row(&self, cx: &Context<Self>) -> AnyElement {
        let count = self.projects.iter().flat_map(|project| &project.sessions).filter(|session| session.archived()).count();
        h_flex().id("show-archive").test_support().h(px(32.)).px(px(10.)).gap(px(10.)).rounded(px(8.))
            .role(Role::Button).aria_label("已归档").tab_index(0)
            .cursor_pointer().hover(|style| style.bg(color(theme::HOVER)))
            .focus_visible(|style| style.bg(color(theme::MENU_HOVER)))
            .text_color(color(theme::MUTED)).text_size(px(13.))
            .child(Icon::new(Lucide::Archive).size(px(16.))).child(div().flex_1().child("已归档"))
            .when(count > 0, |row| row.child(count.to_string()))
            .on_click(cx.listener(|this, _, window, cx| this.show_archived(window, cx)))
            .into_any_element()
    }

    fn apply_catalog(&mut self, record: agent_core::ConversationMeta, cx: &mut Context<Self>) {
        for session in &self.open_sessions {
            session.update(cx, |session, cx| session.update_catalog_record(record.clone(), cx));
        }
        for project in &mut self.projects {
            if let Some(row) = project.sessions.iter_mut().find(|row| row.id() == Some(record.id)) {
                *row = SessionSummary::from_record(record.clone());
            }
        }
        cx.notify();
    }

    pub(crate) fn rename_conversation(&mut self, session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = session.read(cx).conversation_id() else { return; };
        let title = session.read(cx).title();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(title));
        let owner = cx.entity().downgrade();
        let save = Rc::new(move |input: &Entity<InputState>, window: &mut Window, cx: &mut App| {
            match store::conversation_store().rename(id, &input.read(cx).value()) {
                Ok(record) => {
                    let _ = owner.update(cx, |workspace, cx| workspace.apply_catalog(record, cx));
                    window.close_dialog(cx);
                }
                Err(error) => window.push_notification(format!("未能保存名称：{error}"), cx),
            }
        });
        let view_input = input.clone();
        let save_focus = cx.focus_handle();
        let cancel_focus = cx.focus_handle();
        window.open_dialog(cx, move |dialog, window, _| {
            let submit = save.clone();
            let on_enter = save.clone();
            let button_input = view_input.clone();
            let enter_input = view_input.clone();
            let enter_save = save_focus.clone();
            let enter_cancel = cancel_focus.clone();
            let focus_input = view_input.clone();
            dialog_frame(dialog, window)
                .on_ok(move |_, window, cx| {
                    if enter_save.is_focused(window) || focus_input.read(cx).focus_handle(cx).is_focused(window) {
                        submit(&focus_input, window, cx);
                    } else if enter_cancel.is_focused(window) {
                        window.close_dialog(cx);
                    }
                    false
                })
                .child(v_flex().id("rename-conversation-dialog").test_support()
                .on_action(move |_: &Enter, window, cx| { cx.stop_propagation(); on_enter(&enter_input, window, cx); })
                .child(dialog_title(Lucide::Pencil, "重命名会话"))
                .child(dialog_note("只修改 Peregrine 里的显示名称，不改变会话文件或历史。"))
                .child(div().mt(px(16.)).mb(px(6.)).text_size(px(12.5)).text_color(color(theme::MUTED)).child("会话名称"))
                .child(Input::new(&view_input).aria_label("会话名称").appearance(false).h(px(39.)).px(px(12.))
                    .rounded(px(8.)).border_1().border_color(color(theme::LINE)).bg(color(theme::RAISED)))
                .child(footer().child(cancel("取消", &cancel_focus))
                    .child(catalog_button("save-conversation-name").primary().track_focus(&save_focus).label("保存")
                        .on_click({
                            let save = save.clone();
                            move |_, window, cx| save(&button_input, window, cx)
                        }))))
        });
        input.update(cx, |input, cx| { input.focus(window, cx); input.set_selected_range(0..input.value().len(), cx); });
    }

    pub(crate) fn archive_conversation(&mut self, session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        if !session.read(cx).can_archive() { return; }
        let id = session.read(cx).conversation_id().unwrap();
        let title = session.read(cx).title();
        let focus = cx.focus_handle();
        let panel_focus = focus.clone();
        let owner = cx.entity().downgrade();
        let confirm_focus = cx.focus_handle();
        let cancel_focus = cx.focus_handle();
        let archive = Rc::new(move |window: &mut Window, cx: &mut App| {
            if !session.read(cx).can_archive() {
                window.push_notification("请先结束运行并处理队列", cx);
                return;
            }
            match store::conversation_store().set_archived_at(id, Some(agent_core::now_ms())) {
                Ok(record) => {
                    window.close_dialog(cx);
                    let _ = owner.update(cx, |workspace, cx| {
                        workspace.apply_catalog(record, cx);
                        workspace.remember_summary(&session, cx);
                        let panes: Vec<_> = workspace.panes.iter().map(Entity::entity_id).collect();
                        for pane in panes { workspace.close_tab(pane, &session, window, cx); }
                    });
                    window.push_notification("已归档，可在侧栏「已归档」里恢复", cx);
                }
                Err(error) => window.push_notification(format!("未能归档：{error}"), cx),
            }
        });
        window.open_dialog(cx, move |dialog, window, _| {
            let confirm = archive.clone();
            let click = archive.clone();
            let enter_confirm = confirm_focus.clone();
            let enter_cancel = cancel_focus.clone();
            dialog_frame(dialog, window)
                .on_ok(move |_, window, cx| {
                    if enter_confirm.is_focused(window) { confirm(window, cx); }
                    if enter_cancel.is_focused(window) { window.close_dialog(cx); }
                    false
                })
                .child(v_flex().id("archive-conversation-dialog").test_support().track_focus(&panel_focus)
                .child(dialog_title(Lucide::Archive, "归档会话"))
                .child(dialog_note(format!("「{title}」会从侧栏和总览移走。历史和文件会保留，可在「已归档」里找回。")))
                .child(footer().child(cancel("取消", &cancel_focus))
                    .child(catalog_button("confirm-archive").primary().track_focus(&confirm_focus).label("归档")
                        .on_click(move |_, window, cx| click(window, cx)))))
        });
        focus.focus(window, cx);
    }

    fn show_archived(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let catalog = store::conversation_store();
        let records = match catalog.list() {
            Ok(index) => index.conversations.into_iter().filter(|record| record.archived_at().is_some()).collect::<Vec<_>>(),
            Err(error) => { window.push_notification(format!("无法读取归档：{error}"), cx); return; }
        };
        let records = cx.new(|_| records);
        let focus = cx.focus_handle();
        let panel_focus = focus.clone();
        let owner = cx.entity().downgrade();
        let close_focus = cx.focus_handle();
        let restore = {
            let (records, focus, owner) = (records.clone(), panel_focus.clone(), owner.clone());
            Rc::new(move |id, window: &mut Window, cx: &mut App| {
                match catalog.set_archived_at(id, None) {
                    Ok(record) => {
                        let _ = owner.update(cx, |workspace, cx| workspace.apply_catalog(record, cx));
                        records.update(cx, |records, cx| { records.retain(|row| row.id != id); cx.notify(); });
                        focus.focus(window, cx);
                        window.refresh();
                    }
                    Err(error) => window.push_notification(format!("未能恢复：{error}"), cx),
                }
            })
        };
        window.open_dialog(cx, move |dialog, window, cx| {
            let mut rows = Vec::new();
            let mut row_focus = Vec::new();
            for record in records.read(cx).clone() {
                let id = record.id;
                let focus = window.use_keyed_state(SharedString::from(format!("archive-restore-focus-{id}")), cx, |_, cx| cx.focus_handle())
                    .read(cx).clone();
                row_focus.push((id, focus.clone()));
                let click = restore.clone();
                let project = owner.upgrade().map(|workspace| workspace.read(cx).project_title(&record.project))
                    .unwrap_or_else(|| store::project_name(&record.project).into());
                rows.push(h_flex().gap(px(12.)).py(px(10.)).border_b_1().border_color(color(theme::LINE_SOFT))
                    .when_some(AgentKind::from_id(&record.agent), |row, agent| row.child(agents::mark(agent.setup(), 16.)))
                    .child(v_flex().flex_1().min_w_0().gap(px(4.)).child(div().truncate().text_size(px(14.)).child(record.display_title().to_owned()))
                        .child(div().truncate().text_size(px(12.)).text_color(color(theme::MUTED)).child(project)))
                    .child(catalog_button(id.to_string()).small().h(px(26.)).px(px(10.)).text_size(px(12.5))
                        .track_focus(&focus).label("恢复到列表").on_click(move |_, window, cx| click(id, window, cx))));
            }
            let enter = restore.clone();
            let enter_close = close_focus.clone();
            dialog_frame(dialog, window)
                .on_ok(move |_, window, cx| {
                    if let Some((id, _)) = row_focus.iter().find(|(_, focus)| focus.is_focused(window)) {
                        enter(*id, window, cx);
                    } else if enter_close.is_focused(window) {
                        window.close_dialog(cx);
                    }
                    false
                })
                .child(v_flex().id("archived-conversations").test_support().track_focus(&panel_focus)
                .child(dialog_title(Lucide::Archive, "已归档"))
                .child(dialog_note("历史和本地文件仍然保留。恢复后出现在原来的项目。"))
                .child(v_flex().id("archive-list").mt(px(12.)).max_h(window.viewport_size().height * 0.44).overflow_y_scroll()
                    .when(rows.is_empty(), |list| list.child(dialog_note("没有已归档的会话"))).children(rows))
                .child(footer().child(catalog_button("close-catalog-dialog").track_focus(&close_focus).label("关闭")
                    .on_click(|_, window, cx| window.close_dialog(cx)))))
        });
        focus.focus(window, cx);
    }
}

fn dialog_frame(dialog: gpui_kit::component::dialog::Dialog, window: &Window) -> gpui_kit::component::dialog::Dialog {
    dialog.centered().width((window.viewport_size().width - px(32.)).min(px(480.)))
        .entrance(DialogEntrance::Fade).close_button(false).on_ok(|_, _, _| false)
        .rounded(px(16.)).p(px(18.)).bg(color(theme::DIALOG))
}

fn dialog_title(icon: Lucide, title: &'static str) -> gpui_kit::Div {
    h_flex().gap(px(8.)).text_size(px(15.)).line_height(px(20.)).font_weight(FontWeight::SEMIBOLD)
        .child(Icon::new(icon).size(px(16.))).child(title)
}

fn dialog_note(note: impl Into<SharedString>) -> gpui_kit::Div {
    div().mt(px(8.)).text_size(px(13.)).line_height(relative(1.6)).text_color(color(theme::MUTED)).child(note.into())
}

fn footer() -> gpui_kit::Div { h_flex().mt(px(18.)).gap(px(8.)).justify_end() }

fn catalog_button(id: impl Into<ElementId>) -> Button {
    Button::new(id).h(px(32.)).px(px(14.)).rounded(px(9.)).text_size(px(13.5))
}

fn cancel(label: &'static str, focus: &FocusHandle) -> Button {
    catalog_button("close-catalog-dialog").ghost().track_focus(focus).label(label)
        .on_click(|_, window, cx| window.close_dialog(cx))
}
