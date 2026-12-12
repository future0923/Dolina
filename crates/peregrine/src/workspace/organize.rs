use super::*;
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    dialog::DialogEntrance,
    input::{Enter, Input, InputState},
};

impl Workspace {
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

    pub(crate) fn rename_conversation(&mut self, id: agent_core::ConversationId, title: String, window: &mut Window, cx: &mut Context<Self>) {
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
        let state = session.read(cx);
        let Some(id) = state.conversation_id() else { return; };
        if state.archived() || self.pending_archives.contains_key(&id) { return; }
        if !state.can_archive() {
            window.push_notification("请先结束运行并处理队列", cx);
            return;
        }

        if state.loading {
            // A saved row must restore its queue before we can archive it, and the hooks need its history.
            let ready = cx.observe_in(&session, window, move |workspace, session, window, cx| {
                if session.read(cx).loading { return; }
                workspace.pending_archives.remove(&id);
                workspace.archive_conversation(session, window, cx);
            });
            self.pending_archives.insert(id, (session, ready));
            return;
        }

        let record = match store::conversation_store().set_archived_at(id, Some(agent_core::now_ms())) {
            Ok(record) => record,
            Err(error) => {
                window.push_notification(format!("未能归档：{error}"), cx);
                return;
            }
        };
        // The saved session may not be tracked by the workspace yet.
        session.update(cx, |state, cx| {
            state.update_catalog_record(record.clone(), cx);
            state.run_turn_hooks(crate::plugins::Moment::Archive, cx);
        });
        self.apply_catalog(record, cx);
        self.remember_summary(&session, cx);
        if let Some(index) = self.pane_of(&session, cx) {
            self.close_tab(self.panes[index].entity_id(), &session, window, cx);
        }
        window.push_notification("已归档", cx);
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
