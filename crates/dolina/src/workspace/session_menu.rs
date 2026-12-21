//! One menu for a conversation, opened from its tab, its sidebar row or the pane's "…" button.

use super::*;
use gpui_kit::TestSupportExt as _;

const MENU_CONTEXT: &str = "DolinaSessionMenu";
actions!(dolina, [SessionMenuPrevious, SessionMenuNext, SessionMenuConfirm, SessionMenuDismiss]);

pub(super) fn key_bindings() -> [KeyBinding; 7] {
    let context = Some(MENU_CONTEXT);
    [
        KeyBinding::new("up", SessionMenuPrevious, context),
        KeyBinding::new("shift-tab", SessionMenuPrevious, context),
        KeyBinding::new("down", SessionMenuNext, context),
        KeyBinding::new("tab", SessionMenuNext, context),
        KeyBinding::new("enter", SessionMenuConfirm, context),
        KeyBinding::new("space", SessionMenuConfirm, context),
        KeyBinding::new("escape", SessionMenuDismiss, context),
    ]
}

const MENU_WIDTH: f32 = 180.;
const DROPDOWN_WIDTH: f32 = 296.;
const MENU_MAX_WIDTH: f32 = 320.;
const MENU_PADDING: f32 = 5.;
const MENU_BORDER: f32 = 1.;
const ROW_HEIGHT: f32 = 24.;
const LABEL_HEIGHT: f32 = 17.;
const NOTE_HEIGHT: f32 = 14.;
const RULE_MARGIN: f32 = 5.;
const RULE_THICKNESS: f32 = 1.;
const WINDOW_MARGIN: f32 = 8.;

const SPLIT_LIMIT_NOTE: &str = "最多并排 3 个窗格";
const ARCHIVE_BLOCKED_NOTE: &str = "先结束运行和处理队列";
const SPLIT_KEYS: &str = if cfg!(target_os = "macos") { "⌘D" } else { "Ctrl+D" };
const CLOSE_KEYS: &str = if cfg!(target_os = "macos") { "⌘W" } else { "Ctrl+W" };

/// A conversation a menu acts on: loaded in memory, or only a saved row in the sidebar.
#[derive(Clone)]
pub(crate) enum MenuConversation {
    Open(Entity<Session>),
    Stored(SessionSummary),
}

pub(crate) use dolina_gpui::menu::{MenuPlace, is_outlined};
use dolina_gpui::menu::set_outlined;

/// Drawn over a right-clicked row or tab, so it does not shift the row's content.
pub(crate) fn outline(radius: f32) -> gpui_kit::Div {
    div().absolute().top_0().left_0().size_full().rounded(px(radius)).border(px(1.5)).border_color(color(theme::ACCENT))
}

pub(crate) type Entry = dolina_gpui::menu::Entry<Workspace>;
pub(crate) type Line = dolina_gpui::menu::Line<Workspace>;

/// Width of a roomy menu that fits its longest label.
fn panel_width(lines: &[Line]) -> f32 {
    let longest = lines.iter().filter_map(|line| match line {
        Line::Item(entry) => Some(entry.label.chars().map(|c| if c.is_ascii() { 7.6 } else { 13.5 }).sum::<f32>()),
        _ => None,
    }).fold(0., f32::max);
    (longest + 14. + 10. + 20. + 12. + 2. + 8.).clamp(220., MENU_MAX_WIDTH)
}

trait LineHeight {
    fn height(&self, full: bool) -> f32;
}

impl LineHeight for Line {
    fn height(&self, full:bool) -> f32 {
        match self {
            Line::Item(entry) if full => if entry.note.is_some() {50.} else {32.},
            Line::Rule if full => 13.,
            Line::Item(entry) if entry.note.is_some() => ROW_HEIGHT + NOTE_HEIGHT,
            Line::Item(_) => ROW_HEIGHT,
            Line::Rule => 2. * RULE_MARGIN + RULE_THICKNESS,
            Line::Heading | Line::Caption(_) => 22.,
        }
    }
}

pub(super) struct SessionMenu {
    lines: Rc<[Line]>,
    /// One per line; only enabled items track theirs.
    rows: Rc<[FocusHandle]>,
    focus: FocusHandle,
    /// Focus before the menu opened, given back when it closes.
    restore: Option<FocusHandle>,
    position: Point<Pixels>,
    /// Opened above its anchor because it did not fit below.
    above: bool,
    full: bool,
    align_end: bool,
    /// Layout width of a roomy menu.
    width: f32,
    height: f32,
    /// Counts menus opened, so each one plays its entrance and a stale outside click cannot close a newer one.
    generation: usize,
    label: &'static str,
}

pub(crate) fn copy_path(file: Option<&Path>, window: &mut Window, cx: &mut App) {
    match file.filter(|path| path.is_file()) {
        Some(file) => {
            cx.write_to_clipboard(ClipboardItem::new_string(file.display().to_string()));
            window.push_notification("已复制会话文件路径", cx);
        }
        None => window.push_notification("会话文件不存在或尚未生成", cx),
    }
}

impl Workspace {
    pub(super) fn plugin_menu(
        cx: &Context<Self>, lifetime: dolina_plugin_sdk::Lifetime,
    ) -> dolina_gpui::menu::Menu {
        dolina_gpui::menu::Menu::new(cx, lifetime, Self::open_menu_lines)
    }

    /// Opens the menu for `conversation`. `outlined` is the right-clicked row or tab; the "…" button passes none.
    pub(crate) fn open_session_menu(
        &mut self, conversation: MenuConversation, outlined: Option<ElementId>, place: MenuPlace,
        window: &mut Window, cx: &mut Context<Self>,
    ) {
        use crate::plugins::declarative::MenuLocation;
        let location = if matches!(place, MenuPlace::Below(_)) { MenuLocation::Toolbar } else { MenuLocation::Session };
        let lines = self.session_menu_lines(conversation, location, cx);
        self.open_menu_lines(lines, "会话操作", outlined, place, window, cx);
    }

    pub(crate) fn open_message_plugin_menu(&mut self, id: EntityId, message: u64, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        use crate::plugins::declarative::{self, MenuLocation};
        let place = MenuLocation::Message;
        let rows = self.plugin_menu_rows(place, None, cx);
        let mut lines = vec![Line::Heading];
        if let Some(session) = self.open_sessions.iter().find(|session| session.entity_id() == id).cloned()
            && let Some(card) = session.read(cx).manual_task_card(message)
            && crate::task_sources::target_for(session.read(cx).project(), &card.link).is_some() {
            lines.push(Line::Item(Entry::new(format!("写回{}…", card.link.provider), Lucide::Target, move |_, _, cx| {
                session.update(cx, |session, cx| {
                    if let Some(card) = session.manual_task_card(message) {
                        session.task_card_editor = None;
                        session.task_duplicate_editor = None;
                        session.set_task_card(card, cx);
                    }
                });
            })));
        }
        lines.extend(rows.into_iter().filter(|(session_id, _)| *session_id == id).map(|(_, row)| {
            let note = declarative::menu_subtitle(&row);
            let target = row.target;
            Line::Item(Entry::new(row.title, Lucide::WandSparkles,
                move |workspace, window, cx| workspace.run_plugin_menu(place, &target, id, window, cx)).note(Some(note)))
        }));
        if lines.len() > 1 {
            self.open_menu_lines(lines, "消息的插件动作", None, MenuPlace::Pointer(at), window, cx);
        }
    }

    pub(crate) fn open_menu_lines(&mut self, lines: Vec<Line>, label: &'static str, outlined: Option<ElementId>, place: MenuPlace,
        window: &mut Window, cx: &mut Context<Self>,
    ) {
        let lines: Rc<[Line]> = lines.into();
        let align_end = matches!(place, MenuPlace::DropdownEnd(_) | MenuPlace::PanelEnd(_));
        let panel = matches!(place, MenuPlace::Panel(_) | MenuPlace::PanelEnd(_));
        let full = panel || matches!(place, MenuPlace::Dropdown(_) | MenuPlace::DropdownEnd(_));
        let width = if panel { panel_width(&lines) } else if full { DROPDOWN_WIDTH } else { MENU_WIDTH };
        let padding=if full {6.}else{MENU_PADDING};
        let height = 2. * (padding + MENU_BORDER) + lines.iter().map(|l|l.height(full)).sum::<f32>();
        let (anchor_top, anchor_bottom, anchor_left, gap) = match place {
            MenuPlace::Pointer(at) | MenuPlace::Panel(at) => (at.y, at.y, at.x, px(2.)),
            MenuPlace::DropdownEnd(bounds) | MenuPlace::PanelEnd(bounds) => (bounds.top(), bounds.bottom(), bounds.right() - px(width), px(6.)),
            MenuPlace::Below(bounds) | MenuPlace::Dropdown(bounds) => (bounds.top(), bounds.bottom(), bounds.left(), px(6.)),
        };
        let viewport = window.viewport_size();
        let above = anchor_bottom + gap + px(height + WINDOW_MARGIN) > viewport.height;
        let top = (if above { anchor_top - px(height) - gap } else { anchor_bottom + gap })
            .max(px(WINDOW_MARGIN));
        let left = anchor_left.min(viewport.width - px(width + WINDOW_MARGIN)).max(px(WINDOW_MARGIN));

        let restore = self.session_menu.take().map_or_else(|| window.focused(cx), |menu| menu.restore);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        self.session_menus_opened += 1;
        self.session_menu = Some(SessionMenu {
            rows: lines.iter().map(|_| cx.focus_handle()).collect(),
            lines,
            focus,
            restore,
            position: point(left, top),
            full,
            align_end,
            width,
            above,
            height,
            generation: self.session_menus_opened,
            label,
        });
        set_outlined(outlined, cx);
        cx.refresh_windows();
    }

    pub(super) fn close_session_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.session_menu.take() else { return; };
        if menu.focus.contains_focused(window, cx) && let Some(restore) = menu.restore {
            restore.focus(window, cx);
        }
        set_outlined(None, cx);
        cx.refresh_windows();
    }

    /// Closes the menu and hands focus back first, so a dialog the item opens keeps the focus.
    fn pick_session_menu_row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let run = match self.session_menu.as_ref().and_then(|menu| menu.lines.get(index)) {
            Some(Line::Item(entry)) if entry.enabled => entry.run.clone(),
            _ => return,
        };
        self.close_session_menu(window, cx);
        run(self, window, cx);
    }

    /// Moves focus through the enabled items, wrapping at either end.
    fn step_session_menu(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = &self.session_menu else { return; };
        let enabled: Vec<usize> = menu.lines.iter().enumerate()
            .filter(|(_, line)| matches!(line, Line::Item(entry) if entry.enabled))
            .map(|(index, _)| index).collect();
        if enabled.is_empty() { return; }
        let next = enabled.iter().position(|&index| menu.rows[index].is_focused(window)).map_or_else(
            || if step > 0 { 0 } else { enabled.len() - 1 },
            |current| (current as isize + step).rem_euclid(enabled.len() as isize) as usize,
        );
        menu.rows[enabled[next]].focus(window, cx);
        cx.notify();
    }

    /// Enter and Space act only on an item the user moved to.
    fn confirm_session_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.session_menu.as_ref().and_then(|menu| menu.rows.iter().position(|row| row.is_focused(window)));
        if let Some(index) = focused {
            self.pick_session_menu_row(index, window, cx);
        }
    }

    fn session_menu_lines(&self, conversation: MenuConversation, location: crate::plugins::declarative::MenuLocation, cx: &App) -> Vec<Line> {
        let can_split = self.can_split();
        let split_note = (!can_split).then_some(SPLIT_LIMIT_NOTE);
        let live = match &conversation {
            MenuConversation::Open(session) => Some(session.clone()),
            MenuConversation::Stored(_) => None,
        };
        let pane = live.as_ref().and_then(|session| self.pane_of(session, cx)).map(|index| self.panes[index].clone());
        let focused = live.is_some() && self.focused_session(cx) == live;
        let mut lines = Vec::new();

        if let (Some(session), Some(pane)) = (live, pane) {
            let pane_id = pane.entity_id();
            let has_other_tabs = pane.read(cx).tabs.len() > 1;
            let (right, left, moving, closing, keeping) = (session.clone(), session.clone(), session.clone(), session.clone(), session);
            lines.push(Line::Item(Entry::new("向右拆分", Lucide::Columns2,
                move |workspace, window, cx| workspace.split(pane_id, right.clone(), Side::Right, window, cx))
                .enabled(can_split).note(split_note).shortcut(focused.then_some(SPLIT_KEYS))));
            lines.push(Line::Item(Entry::new("向左拆分", Lucide::Columns2,
                move |workspace, window, cx| workspace.split(pane_id, left.clone(), Side::Left, window, cx))
                .enabled(can_split).note(split_note)));
            if self.panes.len() > 1 {
                lines.push(Line::Item(Entry::new("移到另一个窗格", Lucide::ChevronRight,
                    move |workspace, window, cx| workspace.move_to_other_pane(pane_id, moving.clone(), window, cx))));
            }
            lines.push(Line::Rule);
            lines.push(Line::Item(Entry::new("关闭标签", Lucide::X,
                move |workspace, window, cx| workspace.close_tab(pane_id, &closing, window, cx))
                .shortcut(focused.then_some(CLOSE_KEYS))));
            lines.push(Line::Item(Entry::new("关闭其他标签", Lucide::X,
                move |workspace, window, cx| workspace.close_other_tabs(pane_id, &keeping, window, cx))
                .enabled(has_other_tabs)));
        } else {
            let (opening, beside) = (conversation.clone(), conversation.clone());
            lines.push(Line::Item(Entry::new("打开", Lucide::MessageCircle, move |workspace, window, cx| match &opening {
                MenuConversation::Open(session) => workspace.open_session(session.clone(), window, cx),
                MenuConversation::Stored(summary) => workspace.open_stored(summary, window, cx),
            })));
            lines.push(Line::Item(Entry::new("在右侧窗格打开", Lucide::Columns2,
                move |workspace, window, cx| workspace.open_beside(beside.clone(), window, cx))
                .enabled(can_split).note(split_note)));
        }

        let (id, title, file, can_archive, archive_blocked) = match &conversation {
            MenuConversation::Open(session) => {
                let state = session.read(cx);
                let unfinished = state.conversation_id().is_some() && !state.archived() && !state.can_archive();
                (state.conversation_id(), state.title().to_string(), state.file(), state.can_archive(), unfinished)
            }
            MenuConversation::Stored(summary) => (summary.id(), summary.title.clone(), summary.path().map(Path::to_path_buf),
                summary.id().is_some() && !summary.archived(), false),
        };
        let codex = match &conversation {
            MenuConversation::Open(session) if session.read(cx).agent == AgentKind::Codex =>
                session.read(cx).fork_source(),
            MenuConversation::Stored(summary) if summary.agent() == "codex" => summary.resume.clone(),
            _ => None,
        };
        let file = file.filter(|path| path.is_file());
        let has_file = file.is_some();
        lines.push(Line::Rule);
        lines.push(Line::Item(Entry::new("重命名", Lucide::Pencil, move |workspace, window, cx| {
            if let Some(id) = id { workspace.rename_conversation(id, title.clone(), window, cx); }
        }).enabled(id.is_some())));
        lines.push(Line::Item(Entry::new("复制会话文件路径", Lucide::Copy,
            move |_, window, cx| copy_path(file.as_deref(), window, cx)).enabled(has_file)));
        if matches!(location, crate::plugins::declarative::MenuLocation::Session)
            && let Some(reference) = codex
        {
            let target = conversation.clone();
            lines.push(Line::Item(Entry::new("在 Codex 中显示", Lucide::ExternalLink,
                move |_, window, cx| {
                    let title = match &target {
                        MenuConversation::Open(session) => {
                            let state = session.read(cx);
                            if state.status() != Status::Idle || state.fork_source().as_ref() != Some(&reference) {
                                window.push_notification("请在这轮结束后重新打开菜单", cx);
                                return;
                            }
                            state.title().to_string()
                        }
                        MenuConversation::Stored(summary) => summary.title.clone(),
                    };
                    let Some(binary) = cx.global::<AgentHost>().get(AgentKind::Codex).binary.clone() else {
                        window.push_notification("没有找到可用的 Codex", cx);
                        return;
                    };
                    let source = reference.clone();
                    cx.spawn_in(window, async move |this, cx| {
                        let result = cx.background_spawn(async move {
                            agent_codex::show_in_codex(&binary, &source, &title)
                        }).await;
                        this.update_in(cx, |_, window, cx| match result {
                            Ok(id) => cx.open_url(&format!("codex://threads/{id}")),
                            Err(e) => window.push_notification(format!("无法在 Codex 中显示：{e}"), cx),
                        }).ok();
                    }).detach();
                }).enabled(!archive_blocked)));
        }
        if focused {
            let actions = self.plugin_menu_rows(location, None, cx);
            if !actions.is_empty() {
                lines.extend([Line::Rule, Line::Heading]);
                lines.extend(actions.into_iter().map(|(id, row)| {
                    let note = crate::plugins::declarative::menu_subtitle(&row);
                    let target = row.target;
                    Line::Item(Entry::new(row.title, Lucide::WandSparkles,
                        move |workspace, window, cx| workspace.run_plugin_menu(location, &target, id, window, cx))
                        .note(Some(note)))
                }));
            }
        }
        lines.push(Line::Rule);
        lines.push(Line::Item(Entry::new("归档", Lucide::Archive,
            move |workspace, window, cx| workspace.archive_from_menu(conversation.clone(), window, cx))
            .enabled(can_archive).note(archive_blocked.then_some(ARCHIVE_BLOCKED_NOTE))));
        lines
    }

    pub(super) fn render_session_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.session_menu.as_ref()?;
        let generation = menu.generation;
        let (lines, rows) = (menu.lines.clone(), menu.rows.clone());
        let (above, height, full, align_end, width) = (menu.above, menu.height, menu.full, menu.align_end, menu.width);
        let owner = cx.entity().downgrade();
        let panel = v_flex().id(("session-menu", generation)).test_support().role(Role::Menu).aria_label(menu.label)
            .key_context(MENU_CONTEXT).track_focus(&menu.focus).occlude()
            .on_action(cx.listener(|this, _: &SessionMenuPrevious, window, cx| this.step_session_menu(-1, window, cx)))
            .on_action(cx.listener(|this, _: &SessionMenuNext, window, cx| this.step_session_menu(1, window, cx)))
            .on_action(cx.listener(|this, _: &SessionMenuConfirm, window, cx| this.confirm_session_menu(window, cx)))
            .on_action(cx.listener(|this, _: &SessionMenuDismiss, window, cx| this.close_session_menu(window, cx)))
            .on_mouse_down_out(cx.listener(move |this, _, window, cx| {
                if this.session_menu.as_ref().is_some_and(|menu| menu.generation == generation) {
                    this.close_session_menu(window, cx);
                }
            }))
            .bg(color(theme::MENU)).border_color(color(theme::MENU_BORDER))
            .with_animation(("session-menu-in", generation),
                Animation::new(Duration::from_millis(160)).with_easing(|t| crate::timeline::ease(t, [0.2, 0.8, 0.2, 1.])),
                move |panel, t| {
                    // Scale the layout and hit targets together. A menu above its anchor scales from the bottom edge.
                    let scale = 0.96 + 0.04 * t;
                    let scaled = |length| px(length * scale);
                    let lift = if above { height * (1. - scale) + 4. * scale * (1. - t) } else { -4. * scale * (1. - t) };
                    panel.relative().top(px(lift)).opacity(t)
                        .min_w(scaled(if full {220.}else{MENU_WIDTH})).max_w(scaled(MENU_MAX_WIDTH))
                        .when(full,|v|v.w(scaled(width)))
                        .when(align_end, |v| v.left(px(width * (1. - scale))))
                        .p(scaled(if full {6.}else{MENU_PADDING})).border(scaled(MENU_BORDER)).rounded(scaled(12.))
                        .shadow(vec![BoxShadow { color: theme::shadow(0.45, 0.12), offset: point(px(0.), scaled(18.)),
                            blur_radius: scaled(40.), spread_radius: px(0.), inset: false }])
                        .children(lines.iter().enumerate().map(|(index, line)| match line {
                            Line::Rule => div().mx(scaled(if full{4.}else{11.})).my(scaled(if full{6.}else{RULE_MARGIN})).h(scaled(RULE_THICKNESS))
                                .flex_none().bg(color(theme::MENU_RULE)).into_any_element(),
                            Line::Heading | Line::Caption(_) => div().h(scaled(22.)).px(scaled(12.)).pt(scaled(3.))
                                .text_size(scaled(11.5)).text_color(color(theme::FAINT)).child(if let Line::Caption(text) = line { text.clone() } else { "插件动作".into() }).into_any_element(),
                            Line::Item(entry) => render_row(index, entry, &rows[index], scaled, &owner, full),
                        }))
                });
        Some(gpui_kit::deferred(gpui_kit::anchored().position(menu.position)
            .snap_to_window_with_margin(px(WINDOW_MARGIN)).child(panel)).with_priority(1).into_any_element())
    }

    /// Opens a conversation that has no tab in a new pane to the right of the focused one.
    fn open_beside(&mut self, conversation: MenuConversation, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.menu_session(conversation, window, cx) else { return; };
        self.leave_pages();
        let pane = self.panes[self.focused.min(self.panes.len() - 1)].entity_id();
        self.split(pane, session, Side::Right, window, cx);
        self.read_visible_sessions(cx);
    }

    /// A saved row is read in first: archiving waits for its history, so the archive hooks see its messages.
    fn archive_from_menu(&mut self, conversation: MenuConversation, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(session) = self.menu_session(conversation, window, cx) {
            self.archive_conversation(session, window, cx);
        }
    }

    fn menu_session(&mut self, conversation: MenuConversation, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<Session>> {
        match conversation {
            MenuConversation::Open(session) => Some(session),
            MenuConversation::Stored(summary) => self.stored_session(&summary, window, cx),
        }
    }
}

fn render_row(
    index: usize, entry: &Entry, focus: &FocusHandle, scaled: impl Fn(f32) -> Pixels, owner: &WeakEntity<Workspace>,full:bool,
) -> AnyElement {
    let owner = owner.clone();
    let danger = entry.danger;
    let note_height=if full{18.}else{NOTE_HEIGHT};
    let text = v_flex().flex_1().min_w_0().whitespace_nowrap()
        .child(div().h(scaled(LABEL_HEIGHT)).line_height(scaled(LABEL_HEIGHT)).truncate().child(entry.label.clone()))
        .when_some(entry.note.clone(), |text, note| text.child(div().h(scaled(note_height)).when(!full,|el|el.truncate())
            .text_size(scaled(if full{12.}else{11.})).line_height(scaled(note_height)).text_color(color(theme::FAINT)).child(note)));
    h_flex().id(("session-menu-item", index)).test_support().role(Role::MenuItem).aria_label(entry.label.clone())
        .when_some(entry.note.clone(), |row, note| row.aria_description(note))
        .when_some(entry.shortcut, |row, keys| row.aria_keyshortcuts(keys))
        .flex_none().h(scaled(if full{32.}else{ROW_HEIGHT} + entry.note.as_ref().map_or(0., |_| note_height)))
        .px(scaled(if full{10.}else{12.})).when(full,|el|el.pr(scaled(3.))).gap(scaled(if full{10.}else{7.})).rounded(scaled(if full{8.}else{6.}))
        .text_size(scaled(if full{13.5}else{13.}))
        .text_color(color(if entry.danger { theme::RED } else if full { theme::TEXT_2 } else { theme::TEXT }))
        .child(Icon::new(entry.icon).size(scaled(14.)).text_color(color(if entry.danger { theme::RED } else if full { theme::MUTED } else { theme::TEXT_2 })))
        .child(text)
        .when_some(entry.shortcut, |row, keys| row.child(div().flex_none().pl(scaled(16.))
            .text_size(scaled(12.)).line_height(scaled(LABEL_HEIGHT)).text_color(color(theme::FAINT)).child(keys)))
        .map(|row| if entry.enabled {
            row.track_focus(focus).cursor_pointer()
                .hover(move |row| { let row = row.bg(color(theme::MENU_HOVER)); if danger { row } else { row.text_color(color(theme::TEXT)) } })
                .focus(move |row| { let row = row.bg(color(theme::MENU_HOVER)); if danger { row } else { row.text_color(color(theme::TEXT)) } })
                .on_click(move |_, window, cx| {
                    let _ = owner.update(cx, |workspace, cx| workspace.pick_session_menu_row(index, window, cx));
                })
        } else {
            row.opacity(0.45)
        })
        .into_any_element()
}

#[cfg(all(test, feature = "ui-test"))]
#[gpui_kit::test]
fn codex_history_action_only_in_context_menu(cx: &mut gpui_kit::TestAppContext) {
    use crate::plugins::declarative::MenuLocation;
    use crate::workspace::ui_tests::{fixture_window, palette_host};
    use gpui_kit::test::TestWindowExt as _;
    palette_host(cx);
    let dir = tempfile::tempdir().unwrap();
    let (mut window, workspace) = fixture_window(cx, dir.path());
    let mut record = agent_core::ConversationMeta::new("Fixture".into(), dir.path().into(),
        dir.path().into(), "codex".into(), 1);
    record.resume = Some(agent_core::NativeResume::Provider {
        id: "1ec2c6dc-ab31-4c06-9758-7eb201e61ce8".into(), path: None,
    });
    let saved = MenuConversation::Stored(SessionSummary::from_record(record));
    let action = |line: &Line| matches!(line, Line::Item(e) if e.label.as_ref() == "在 Codex 中显示");
    for (width, height) in [(1440., 900.), (900., 560.)] {
        window.simulate_resize(gpui_kit::size(px(width), px(height)));
        window.update(|w, cx| {
            w.render_frame(cx);
            workspace.update(cx, |ws, cx| {
                let draft = MenuConversation::Open(ws.focused_session(cx).unwrap());
                assert!(!ws.session_menu_lines(draft, MenuLocation::Session, cx).iter().any(action));
                assert!(!ws.session_menu_lines(saved.clone(), MenuLocation::Toolbar, cx).iter().any(action));
                ws.open_session_menu(saved.clone(), None,
                    MenuPlace::Pointer(point(px(width - 10.), px(height - 10.))), w, cx);
            });
        });
        window.run_until_parked();
        window.executor().advance_clock(Duration::from_millis(180));
        window.update(|w, cx| {
            w.render_frame(cx);
            let menu = workspace.read(cx).session_menu.as_ref().unwrap();
            let index = menu.lines.iter().position(action).unwrap();
            let bounds = w.find(("session-menu-item", index)).bounds();
            assert!(bounds.right() <= px(width) && bounds.bottom() <= px(height));
            w.press("enter", cx);
            assert!(workspace.read(cx).session_menu.is_some());
            w.press("escape", cx);
            assert!(workspace.read(cx).session_menu.is_none());
        });
    }
}
