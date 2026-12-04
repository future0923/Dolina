//! One pane: a strip of tabs, the conversation of the active tab, and the
//! composer. While the agent waits on the user, a panel with the choices
//! takes the composer's place.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState, MoveDown, MoveUp, Textarea, TextareaState};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::message_scroller::MessageScroller;
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::{ActiveTheme as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, BoxShadow, Bounds, ClipboardItem, Context, DragMoveEvent, Entity, EntityId, FocusHandle,
    Focusable as _, FontWeight, Hsla, PathBuilder, ScrollHandle, StyleRefinement, canvas, fill, linear_color_stop, linear_gradient, point, size, InteractiveElement as _, IntoElement, KeyBinding, MouseButton, ParentElement as _, Render, SharedString,
    Role, StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, actions, div, px, relative,
};
use pi_rpc::{Model, ThinkingLevel, UiAnswer};

use crate::assets::MARK;
use crate::host::{ApprovalMode, PiHost};
use crate::review::ReviewPanel;
use crate::session::{ApprovalChoice, DialogAnswer, ItemKind, Pending, Session, Status, ToolState};
use crate::store;
use crate::theme::{self, alpha, color};
use crate::timeline::{self, format_duration};
use crate::widgets::{Trigger, entrance, ghost_button, icon_button, plain_button, primary_button, spinner, switch, window_drag_area};
use crate::workspace::{CloseTab, Workspace};

const PANE_CONTEXT: &str = "Pane";
const DOCK_CONTEXT: &str = "PeregrineDock";
const TAB_MENU_CONTEXT: &str = "PeregrineTabMenu";
pub const TAB_BAR_HEIGHT: f32 = 52.;
const COMPACT_WIDTH: f32 = 360.;
const COMPOSER_WIDTH: f32 = 760.;
const EMPTY_PLACEHOLDER: &str = "描述任务，@ 引用文件，/ 调用命令";
/// pi keeps this many tokens free and compacts when the context reaches it.
const RESERVE_TOKENS: u64 = 16_384;

actions!(peregrine_pane, [StopRun, DockUp, DockDown, DockConfirm, DockPick1, DockPick2, DockPick3, TabMenuUp, TabMenuDown, TabMenuConfirm]);

pub fn key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("escape", StopRun, Some(PANE_CONTEXT)),
        KeyBinding::new("up", DockUp, Some(DOCK_CONTEXT)),
        KeyBinding::new("down", DockDown, Some(DOCK_CONTEXT)),
        KeyBinding::new("enter", DockConfirm, Some(DOCK_CONTEXT)),
        KeyBinding::new("1", DockPick1, Some(DOCK_CONTEXT)),
        KeyBinding::new("2", DockPick2, Some(DOCK_CONTEXT)),
        KeyBinding::new("3", DockPick3, Some(DOCK_CONTEXT)),
        KeyBinding::new("up", TabMenuUp, Some(TAB_MENU_CONTEXT)),
        KeyBinding::new("down", TabMenuDown, Some(TAB_MENU_CONTEXT)),
        KeyBinding::new("enter", TabMenuConfirm, Some(TAB_MENU_CONTEXT)),
        KeyBinding::new("space", TabMenuConfirm, Some(TAB_MENU_CONTEXT)),
    ]
}

/// Where a dragged tab lands inside a pane's body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropZone {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// The payload of a tab being dragged, also drawn under the pointer.
#[derive(Clone)]
pub struct DraggedTab {
    pub session: Entity<Session>,
    pub from: EntityId,
    title: SharedString,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .h(px(32.))
            .px(px(11.))
            .rounded(px(9.))
            .bg(color(theme::RAISED_2))
            .border_1()
            .border_color(alpha(theme::ACCENT, 0.5))
            .text_size(px(13.5))
            .text_color(color(theme::TEXT))
            .opacity(0.9)
            .child(self.title.clone())
    }
}

/// Selection state of the panel that replaces the composer.
#[derive(Default)]
struct Dock {
    item_id: Option<u64>,
    selected: usize,
    /// The "tell it to do something else" field is open.
    saying: bool,
    original_command: String,
    /// When the panel appeared, for its entrance.
    shown: Option<Instant>,
}

pub struct Pane {
    workspace: WeakEntity<Workspace>,
    review: Entity<ReviewPanel>,
    pub tabs: Vec<Entity<Session>>,
    pub active: usize,
    /// When each tab was added to this pane, for its entrance.
    tab_added: HashMap<EntityId, Instant>,
    composer: Entity<TextareaState>,
    /// What the composer's placeholder currently says.
    placeholder: &'static str,
    pub focused: bool,
    pub is_first: bool,
    pub is_last: bool,
    pub sidebar_hidden: bool,
    pub review_open: bool,
    pub width: f32,
    dock: Dock,
    dock_focus: FocusHandle,
    dock_command: Entity<InputState>,
    dock_reason: Entity<TextareaState>,
    dock_field: Entity<TextareaState>,
    compact_input: Entity<InputState>,
    compact_open: bool,
    tab_menu_focus: FocusHandle,
    tab_menu_selection: Option<usize>,
    model_search: Entity<InputState>,
    model_picker_open: bool,
    /// The group shown in the model picker, or every group when `None`.
    model_group_filter: Option<String>,
    /// The picker row that ↑↓ move and Enter picks, as (provider, id). `None` means the first row.
    model_highlight: Option<(String, String)>,
    model_rows_scroll: ScrollHandle,
    drop_zone: Option<DropZone>,
    _session_observer: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl Pane {
    pub fn new(
        workspace: WeakEntity<Workspace>,
        review: Entity<ReviewPanel>,
        session: Entity<Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx).auto_grow(2, 9).submit_on_enter(true).placeholder(EMPTY_PLACEHOLDER)
        });
        let dock_command = cx.new(|cx| InputState::new(window, cx));
        let dock_reason =
            cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 5).submit_on_enter(true).placeholder("告诉 Peregrine 换个做法，可以留空"));
        let dock_field = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 10).submit_on_enter(true));
        let compact_input = cx.new(|cx| InputState::new(window, cx).placeholder("重点保留什么？可以留空"));
        let model_search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索模型名称或 ID…"));

        let subscriptions = vec![
            cx.subscribe_in(&composer, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { secondary, .. } => this.submit(*secondary, window, cx),
                InputEvent::Change => cx.notify(),
                InputEvent::Focus => this.request_focus(window, cx),
                _ => {}
            }),
            cx.subscribe_in(&dock_command, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.dock_confirm(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            }),
            cx.subscribe_in(&dock_reason, window, |this, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.dock_confirm(window, cx);
                }
            }),
            cx.subscribe_in(&dock_field, window, |this, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.dock_confirm(window, cx);
                }
            }),
            cx.subscribe_in(&compact_input, window, |this, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.compact(window, cx);
                }
            }),
            cx.subscribe_in(&model_search, window, |this, _, event, _, cx| match event {
                InputEvent::PressEnter { .. } => this.choose_highlighted_model(cx),
                InputEvent::Change => {
                    this.reset_model_highlight();
                    cx.notify();
                }
                _ => {}
            }),
            cx.observe(&review, |_, _, cx| cx.notify()),
        ];

        let mut pane = Pane {
            workspace,
            review,
            tabs: Vec::new(),
            tab_added: HashMap::new(),
            active: 0,
            composer,
            placeholder: EMPTY_PLACEHOLDER,
            focused: false,
            is_first: true,
            is_last: true,
            sidebar_hidden: false,
            review_open: false,
            width: 1000.,
            dock: Dock::default(),
            dock_focus: cx.focus_handle(),
            dock_command,
            dock_reason,
            dock_field,
            compact_input,
            compact_open: false,
            tab_menu_focus: cx.focus_handle(),
            tab_menu_selection: None,
            model_search,
            model_picker_open: false,
            model_group_filter: None,
            model_highlight: None,
            model_rows_scroll: ScrollHandle::new(),
            drop_zone: None,
            _session_observer: None,
            _subscriptions: subscriptions,
        };
        pane.insert_tab(0, session, window, cx);
        pane
    }

    pub fn active_session(&self) -> Option<&Entity<Session>> {
        self.tabs.get(self.active)
    }

    pub fn contains(&self, session: &Entity<Session>) -> bool {
        self.tabs.contains(session)
    }

    /// The active tab is a new chat nobody has typed into yet.
    pub fn is_untouched(&self, cx: &App) -> bool {
        let composer_empty = self.composer.read(cx).value().trim().is_empty();
        self.active_session().is_some_and(|session| {
            let session = session.read(cx);
            session.items.is_empty() && !session.loading && !session.is_running()
        }) && composer_empty
    }

    /// Run `f` on the workspace once this pane's update has finished.
    fn with_workspace(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| f(workspace, window, cx)).ok();
        });
    }

    fn request_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focused {
            return;
        }
        let id = cx.entity_id();
        self.with_workspace(window, cx, move |workspace, window, cx| workspace.focus_pane_by_id(id, false, window, cx));
    }

    // -----------------------------------------------------------------------
    // Tabs
    // -----------------------------------------------------------------------

    /// Insert `session` at `index` and show it.
    pub fn insert_tab(&mut self, index: usize, session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        let index = index.min(self.tabs.len());
        self.save_draft(cx);
        self.tab_added.insert(session.entity_id(), Instant::now());
        self.tabs.insert(index, session);
        self.show(index, window, cx);
    }

    /// Show the tab at `index`.
    pub fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        if index == self.active && self._session_observer.is_some() {
            return;
        }
        self.save_draft(cx);
        self.show(index, window, cx);
    }

    pub fn activate_session(&mut self, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.tabs.iter().position(|tab| tab == session) {
            self.activate(index, window, cx);
        }
    }

    /// Remove `session` from this pane. The neighbour takes its place.
    pub fn remove_tab(&mut self, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.tabs.iter().position(|tab| tab == session) else {
            return false;
        };
        let was_active = index == self.active;
        if was_active {
            self.save_draft(cx);
        }
        self.tabs.remove(index);
        self.tab_added.remove(&session.entity_id());
        if self.tabs.is_empty() {
            self.active = 0;
            self._session_observer = None;
        } else if was_active {
            self.show(index.min(self.tabs.len() - 1), window, cx);
        } else if index < self.active {
            self.active -= 1;
        }
        cx.notify();
        true
    }

    fn save_draft(&mut self, cx: &mut Context<Self>) {
        if self._session_observer.is_none() {
            return;
        }
        if let Some(session) = self.tabs.get(self.active).cloned() {
            let draft = self.composer.read(cx).value().to_string();
            session.update(cx, |session, _| session.draft = draft);
        }
    }

    fn show(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active = index;
        let session = self.tabs[index].clone();
        let draft = session.update(cx, |session, cx| {
            session.unread = false;
            session.refresh_branch(cx);
            session.draft.clone()
        });
        self.composer.update(cx, |composer, cx| composer.set_value(draft, window, cx));
        self._session_observer = Some(cx.observe_in(&session, window, |this, _, window, cx| {
            this.sync_dock(window, cx);
            cx.notify();
        }));
        self.dock = Dock::default();
        self.compact_open = false;
        self.model_picker_open = false;
        self.sync_dock(window, cx);
        if self.focused {
            self.focus_input(window, cx);
        }
        cx.notify();
    }

    /// Put keyboard focus where the user types next: the panel when the agent waits, the composer otherwise.
    pub fn focus_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let waiting = self.active_session().is_some_and(|session| session.read(cx).pending().is_some());
        if !waiting {
            self.composer.update(cx, |composer, cx| composer.focus(window, cx));
        } else if self.dock.saying {
            self.dock_reason.update(cx, |reason, cx| reason.focus(window, cx));
        } else {
            window.focus(&self.dock_focus, cx);
        }
    }

    // -----------------------------------------------------------------------
    // Composer
    // -----------------------------------------------------------------------

    fn submit(&mut self, follow_up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).value().trim().to_string();
        let Some(session) = self.active_session().cloned() else {
            return;
        };
        if text.is_empty() {
            return;
        }
        session.update(cx, |session, cx| session.submit(text, follow_up, cx));
        self.composer.update(cx, |composer, cx| composer.set_value("", window, cx));
        let id = cx.entity_id();
        self.with_workspace(window, cx, move |workspace, _, cx| workspace.session_started(id, cx));
    }

    pub fn restore_draft(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.composer.read(cx).value().to_string();
        let joined = if current.trim().is_empty() { text.to_string() } else { format!("{text}\n\n{current}") };
        self.composer.update(cx, |composer, cx| composer.set_value(joined, window, cx));
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.active_session() {
            session.update(cx, |session, cx| session.stop(cx));
        }
    }

    fn compact(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let instructions = self.compact_input.read(cx).value().to_string();
        if let Some(session) = self.active_session() {
            session.update(cx, |session, cx| session.compact(instructions, cx));
        }
        self.compact_open = false;
        self.compact_input.update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    fn set_model_picker_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.model_picker_open = open;
        if open {
            let current = self.active_session().and_then(|session| session.read(cx).model.clone());
            self.model_group_filter = current.as_ref().map(model_group);
            self.model_highlight = current.as_ref().map(model_key);
            self.model_search.update(cx, |search, cx| search.set_value("", window, cx));
            let visible = self.picker_visible(cx);
            let position = highlighted_position(&visible, self.model_highlight.as_ref());
            self.model_rows_scroll.scroll_to_item(picker_row_index(&visible, position, self.model_group_filter.is_none()));
        }
        cx.notify();
    }

    fn choose_model(&mut self, model: Model, cx: &mut Context<Self>) {
        if let Some(session) = self.active_session() {
            session.update(cx, |session, cx| session.set_model(model, cx));
        }
        self.model_picker_open = false;
        cx.notify();
    }

    fn picker_visible(&self, cx: &App) -> Vec<Model> {
        let query = self.model_search.read(cx).value();
        picker_models(&cx.global::<PiHost>().models, self.model_group_filter.as_deref(), &query)
    }

    /// After the search or group changes, the first row is highlighted and the list starts at the top.
    fn reset_model_highlight(&mut self) {
        self.model_highlight = None;
        self.model_rows_scroll.set_offset(point(px(0.), px(0.)));
    }

    fn move_model_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        let visible = self.picker_visible(cx);
        if visible.is_empty() {
            return;
        }
        let position = highlighted_position(&visible, self.model_highlight.as_ref());
        let next = (position as isize + delta).rem_euclid(visible.len() as isize) as usize;
        self.model_highlight = Some(model_key(&visible[next]));
        self.model_rows_scroll.scroll_to_item(picker_row_index(&visible, next, self.model_group_filter.is_none()));
        cx.notify();
    }

    fn choose_highlighted_model(&mut self, cx: &mut Context<Self>) {
        let visible = self.picker_visible(cx);
        let position = highlighted_position(&visible, self.model_highlight.as_ref());
        if let Some(model) = visible.get(position) {
            self.choose_model(model.clone(), cx);
        }
    }

    // -----------------------------------------------------------------------
    // The panel that replaces the composer
    // -----------------------------------------------------------------------

    /// Reset the panel when the request it shows changes.
    fn sync_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.active_session().cloned() else {
            return;
        };
        let pending = session.read(cx).pending().map(|pending| match pending {
            Pending::Approval { item_id, tool } => (item_id, Some(tool.args.get("command").and_then(|c| c.as_str()).unwrap_or_default().to_string()), None),
            Pending::Dialog { item_id, request, .. } => (item_id, None, Some(request.prefill.clone().unwrap_or_default())),
        });
        let current = pending.as_ref().map(|(id, _, _)| *id);
        if current == self.dock.item_id {
            return;
        }
        let had_dock = self.dock.item_id.is_some();
        self.dock = Dock { item_id: current, shown: Some(Instant::now()), ..Dock::default() };
        match pending {
            Some((_, command, prefill)) => {
                let command = command.unwrap_or_default();
                self.dock.original_command = command.clone();
                self.dock_command.update(cx, |input, cx| input.set_value(command, window, cx));
                self.dock_reason.update(cx, |input, cx| input.set_value("", window, cx));
                self.dock_field.update(cx, |input, cx| input.set_value(prefill.unwrap_or_default(), window, cx));
                if self.focused {
                    window.focus(&self.dock_focus, cx);
                }
            }
            None if had_dock && self.focused => self.composer.update(cx, |composer, cx| composer.focus(window, cx)),
            None => {}
        }
    }

    fn dock_options(&self, cx: &App) -> Vec<(SharedString, bool)> {
        let Some(session) = self.active_session() else {
            return Vec::new();
        };
        let session = session.read(cx);
        match session.pending() {
            Some(Pending::Approval { .. }) => {
                let edited = self.command_edited(cx);
                vec![
                    ((if edited { "运行修改后的命令" } else { "允许运行" }).into(), false),
                    ("本对话内总是允许".into(), false),
                    ("不行，告诉它换个做法".into(), true),
                ]
            }
            Some(Pending::Dialog { request, .. }) => match request.method.as_str() {
                "select" => request.options.iter().map(|option| (option.clone().into(), false)).collect(),
                "confirm" => vec![("是".into(), false), ("否".into(), true)],
                _ => Vec::new(),
            },
            None => Vec::new(),
        }
    }

    fn command_edited(&self, cx: &App) -> bool {
        let value = self.dock_command.read(cx).value();
        !self.dock.original_command.is_empty() && value.trim() != self.dock.original_command.trim()
    }

    fn dock_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.dock_options(cx).len();
        if count == 0 || self.dock.saying {
            return;
        }
        self.dock.selected = (self.dock.selected as isize + delta).rem_euclid(count as isize) as usize;
        cx.notify();
    }

    fn dock_pick(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.dock_options(cx).len() {
            return;
        }
        self.dock.selected = index;
        self.dock_confirm(window, cx);
    }

    fn dock_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.active_session().cloned() else {
            return;
        };
        let Some(item_id) = self.dock.item_id else {
            return;
        };
        let selected = self.dock.selected;
        let (is_approval, method, options) = match session.read(cx).pending() {
            Some(Pending::Approval { .. }) => (true, String::new(), Vec::new()),
            Some(Pending::Dialog { request, .. }) => (false, request.method.clone(), request.options.clone()),
            None => return,
        };
        if is_approval {
            let edited = self.command_edited(cx).then(|| self.dock_command.read(cx).value().trim().to_string());
            let choice = match selected {
                0 => ApprovalChoice::Allow,
                1 => ApprovalChoice::AllowForSession,
                _ if !self.dock.saying => {
                    self.dock.saying = true;
                    self.dock_reason.update(cx, |reason, cx| reason.focus(window, cx));
                    cx.notify();
                    return;
                }
                _ => ApprovalChoice::Deny,
            };
            let reason = self.dock_reason.read(cx).value().to_string();
            let edited = if choice == ApprovalChoice::Deny { None } else { edited };
            session.update(cx, |session, cx| session.answer_approval(item_id, choice, edited, reason, cx));
            return;
        }
        let (response, shown) = match method.as_str() {
            "select" => {
                let Some(option) = options.get(selected).cloned() else {
                    return;
                };
                (UiAnswer::Value { value: option.clone() }, DialogAnswer::Answered(option))
            }
            "confirm" => (UiAnswer::Confirmed { confirmed: selected == 0 }, DialogAnswer::Answered(if selected == 0 { "是" } else { "否" }.into())),
            _ => {
                let value = self.dock_field.read(cx).value().to_string();
                let shown = if method == "editor" { "已确认内容".to_string() } else { value.clone() };
                (UiAnswer::Value { value }, DialogAnswer::Answered(shown))
            }
        };
        session.update(cx, |session, cx| session.answer_dialog(item_id, response, shown, cx));
    }

    fn dock_skip(&mut self, cx: &mut Context<Self>) {
        let (Some(session), Some(item_id)) = (self.active_session().cloned(), self.dock.item_id) else {
            return;
        };
        session.update(cx, |session, cx| {
            session.answer_dialog(item_id, UiAnswer::Cancelled { cancelled: true }, DialogAnswer::Skipped, cx)
        });
    }

    fn on_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dock.saying {
            self.dock.saying = false;
            window.focus(&self.dock_focus, cx);
            cx.notify();
            return;
        }
        if self.active_session().is_some_and(|session| session.read(cx).status() != Status::Idle) {
            self.stop(cx);
        } else {
            cx.propagate();
        }
    }

    // -----------------------------------------------------------------------
    // Rendering: tab bar
    // -----------------------------------------------------------------------

    fn render_tab_bar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pane_id = cx.entity_id();
        let tabs: Vec<AnyElement> =
            self.tabs.iter().enumerate().map(|(index, session)| self.render_tab(index, session, window, cx)).collect();
        let left_padding = if self.is_first && self.sidebar_hidden { 66. } else { 12. };

        let strip = h_flex()
            .id("tab-strip")
            .min_w_0()
            .gap(px(2.))
            .overflow_x_scroll()
            .children(tabs);

        let new_tab = icon_button("new-tab", Lucide::Plus, 28.).on_click(cx.listener(|this, _, window, cx| {
            let id = cx.entity_id();
            this.with_workspace(window, cx, move |workspace, window, cx| workspace.new_tab_in(id, None, window, cx));
        }));

        let end_drop = window_drag_area(div().id("tab-bar-space").flex_1().h_full())
            .on_drop(cx.listener(move |this, tab: &DraggedTab, window, cx| {
                let index = this.tabs.len();
                let (session, from) = (tab.session.clone(), tab.from);
                this.with_workspace(window, cx, move |workspace, window, cx| workspace.move_tab(from, pane_id, session, index, window, cx));
            }));

        let review_open = self.review_open;
        let compact = self.width <= COMPACT_WIDTH;
        let window_buttons = self.is_last.then(|| {
            h_flex()
                .flex_none()
                .gap(px(if compact { 0. } else { 2. }))
                .pl(px(if compact { 0. } else { 8. }))
                .child(
                    icon_button("split", Lucide::Columns2, 30.).tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("向右拆分 ⌘D").build(window, cx)).on_click(
                        cx.listener(|this, _, window, cx| {
                            let id = cx.entity_id();
                            let session = this.active_session().cloned();
                            this.with_workspace(window, cx, move |workspace, window, cx| {
                                if let Some(session) = session {
                                    workspace.split(id, session, Side::Right, window, cx);
                                }
                            });
                        }),
                    ),
                )
                .child(icon_button("open-terminal", Lucide::SquareTerminal, 30.).on_click(cx.listener(|this, _, window, cx| {
                    this.with_workspace(window, cx, |workspace, _, cx| workspace.open_review(true, cx));
                })))
                .child(self.render_more_menu(cx))
                .child(
                    icon_button("toggle-review", Lucide::PanelRight, 30.)
                        .when(review_open, |this| this.bg(color(theme::RAISED)).text_color(color(theme::TEXT)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.with_workspace(window, cx, |workspace, _, cx| workspace.toggle_review(cx));
                        })),
                )
                .children(crate::widgets::window_controls())
        });

        h_flex()
            .h(px(TAB_BAR_HEIGHT))
            .flex_none()
            .gap(px(4.))
            .pl(px(left_padding))
            .pr(px(10.))
            .child(strip)
            .child(new_tab)
            .child(end_drop)
            .children(window_buttons)
    }

    fn render_tab(&self, index: usize, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let pane_id = cx.entity_id();
        // A new tab fades in and drops 4px into place.
        let shown = entrance(self.tab_added.get(&session.entity_id()).copied(), Duration::from_millis(300), window);
        let is_active = index == self.active;
        let (title, status, unread) = {
            let session = session.read(cx);
            let title: SharedString = if session.items.is_empty() && session.file.is_none() { "新对话".into() } else { session.title.clone() };
            (title, session.status(), session.unread)
        };
        let mark: Option<AnyElement> = match status {
            Status::Running => Some(spinner(11.)),
            Status::NeedsApproval => Some(pulse_dot(("tab-wait", session.entity_id().as_u64()))),
            Status::Idle if unread => Some(div().size(px(7.)).rounded_full().bg(color(theme::BLUE)).into_any_element()),
            Status::Idle => None,
        };
        let (background, foreground) = match (is_active, self.focused) {
            (true, true) => (Some(color(theme::RAISED_2)), color(theme::TEXT)),
            (true, false) => (Some(color(theme::RAISED)), color(theme::TEXT_2)),
            _ => (None, color(theme::MUTED)),
        };
        let dragged = DraggedTab { session: session.clone(), from: pane_id, title: title.clone() };
        let close_target = session.clone();
        let middle_target = session.clone();
        let menu_target = session.clone();
        let has_other_pane = !(self.is_last && self.is_first);

        let close = h_flex()
            .id(("tab-close", session.entity_id().as_u64()))
            .flex_none()
            .size(px(20.))
            .justify_center()
            .rounded(px(6.))
            .text_color(color(theme::FAINT))
            .when(!is_active, |this| this.invisible().group_hover("ptab", |style| style.visible()))
            .hover(|style| style.bg(color(0x38383e)).text_color(color(theme::TEXT)))
            .child(Icon::new(Lucide::X).size(px(12.)))
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                let id = cx.entity_id();
                let session = close_target.clone();
                this.with_workspace(window, cx, move |workspace, window, cx| workspace.close_tab(id, &session, window, cx));
            }));

        let tab = h_flex()
            .id(("ptab", session.entity_id().as_u64()))
            .group("ptab")
            .relative()
            .top(px((shown - 1.) * 4.))
            .opacity(shown)
            .h(px(32.))
            .flex_none()
            .min_w(px(92.))
            .max_w(px(220.))
            .gap(px(7.))
            .pl(px(11.))
            .pr(px(5.))
            .rounded(px(9.))
            .text_size(px(13.5))
            .text_color(foreground)
            .whitespace_nowrap()
            .when_some(background, |this, background| this.bg(background))
            .when(!is_active, |this| this.hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT_2))))
            .tooltip({
                let tip = title.clone();
                move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
            })
            .when_some(mark, |this, mark| this.child(h_flex().w(px(12.)).ml(px(-2.)).flex_none().justify_center().child(mark)))
            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().child(title))
            .child(close)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.activate(index, window, cx);
                this.request_focus(window, cx);
                this.focus_input(window, cx);
            }))
            .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _, window, cx| {
                let id = cx.entity_id();
                let session = middle_target.clone();
                this.with_workspace(window, cx, move |workspace, window, cx| workspace.close_tab(id, &session, window, cx));
            }))
            .on_drag(dragged, |tab, _, _, cx| cx.new(|_| tab.clone()))
            .drag_over::<DraggedTab>(|style, _, _, _| style.border_l_2().border_color(color(theme::ACCENT)))
            .on_drop(cx.listener(move |this, tab: &DraggedTab, window, cx| {
                let (session, from) = (tab.session.clone(), tab.from);
                let _ = this;
                this.with_workspace(window, cx, move |workspace, window, cx| workspace.move_tab(from, pane_id, session, index, window, cx));
            }));

        let menu_pane = cx.entity().downgrade();
        let reset_pane = menu_pane.clone();
        Popover::new(("tab-menu", session.entity_id().as_u64()))
            .anchor(Anchor::TopLeft)
            .offset(px(6.))
            .mouse_button(MouseButton::Right)
            .appearance(false)
            .track_focus(&self.tab_menu_focus)
            .trigger(Trigger::new(move |_| tab.into_any_element()))
            .on_open_change(move |_, _, cx| {
                let _ = reset_pane.update(cx, |pane, cx| {
                    pane.tab_menu_selection = None;
                    cx.notify();
                });
            })
            .content(move |_, _, cx| {
                render_tab_menu(&menu_pane, &menu_target, has_other_pane, cx)
            })
            .into_any_element()
    }

    fn render_more_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.active_session().cloned();
        let pane = cx.entity();
        Button::new("session-more")
            .custom(picker_variant(color(theme::MUTED), cx))
            .size(px(30.))
            .rounded(px(7.))
            .icon(Icon::new(Lucide::Ellipsis))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let Some(session) = session.clone() else {
                    return menu;
                };
                let clone_target = session.clone();
                let export_target = session.clone();
                let compact_pane = pane.clone();
                menu.item(PopupMenuItem::new("复制一份会话").icon(Icon::new(Lucide::Copy)).on_click(move |_, _, cx| {
                    clone_target.update(cx, |session, cx| session.clone_session(cx));
                }))
                .item(PopupMenuItem::new("导出 HTML").icon(Icon::new(Lucide::Download)).on_click(move |_, _, cx| {
                    export_target.update(cx, |session, cx| session.export_html(cx));
                }))
                .item(PopupMenuItem::new("压缩上下文").icon(Icon::new(Lucide::ChevronsDownUp)).on_click(move |_, window, cx| {
                    compact_pane.update(cx, |pane, cx| pane.compact(window, cx));
                }))
            })
    }

    // -----------------------------------------------------------------------
    // Rendering: thread
    // -----------------------------------------------------------------------

    fn render_thread(&self, session: &Entity<Session>, cx: &mut Context<Self>) -> AnyElement {
        let (loading, scroller) = {
            let session = session.read(cx);
            (session.loading, session.scroller.clone())
        };
        if loading {
            return v_flex().flex_1().items_center().justify_center().child(spinner(16.)).into_any_element();
        }
        let render_session = session.clone();
        div()
            .flex_1()
            .min_h_0()
            .child(
                MessageScroller::new("timeline", scroller, move |index, window, cx| {
                    let row = timeline::render_row(&render_session, index, window, cx);
                    // The first row keeps the column's top padding.
                    if index == 0 { div().pt(px(6.)).child(row).into_any_element() } else { row }
                })
                .with_jump_button_label("回到最新")
                // The column spaces rows itself. The scroller's default 32px gap and 12px inset would double it.
                .with_row_style(StyleRefinement::default().px(px(0.)).pb(px(0.)))
                .size_full(),
            )
            .into_any_element()
    }

    fn render_hero(&self, session: &Entity<Session>, cx: &mut Context<Self>) -> AnyElement {
        let compact = self.width <= COMPACT_WIDTH;
        let (project, branch) = {
            let session = session.read(cx);
            (store::project_name(&session.cwd), session.branch.clone())
        };
        let pane = cx.entity_id();
        let projects = self.workspace.upgrade().map(|workspace| workspace.read(cx).project_dirs()).unwrap_or_default();
        let project_session = session.clone();
        let project_button = Button::new("hero-project")
            .custom(ButtonCustomVariant::new(cx).color(color(theme::RAISED)).foreground(color(theme::TEXT_2)).hover(color(theme::RAISED_2)).active(color(theme::RAISED_2)))
            .h(px(28.))
            .px(px(10.))
            .rounded(px(9.))
            .border_1()
            .border_color(color(theme::LINE))
            .text_size(px(13.))
            .child(h_flex().gap(px(6.)).child(Icon::new(Lucide::Folder).size(px(14.))).child(project).child(Icon::new(Lucide::ChevronDown).size(px(14.)).text_color(color(theme::FAINT))))
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                for cwd in &projects {
                    let session = project_session.clone();
                    let cwd = cwd.clone();
                    let current = session.clone();
                    menu = menu.item(PopupMenuItem::new(store::project_name(&cwd)).icon(Icon::new(Lucide::Folder)).on_click(move |_, _, cx| {
                        let cwd = cwd.clone();
                        current.update(cx, |session, cx| {
                            session.cwd = cwd;
                            session.refresh_branch(cx);
                            cx.notify();
                        });
                    }));
                }
                menu.separator().item(PopupMenuItem::new("打开文件夹…").icon(Icon::new(Lucide::FolderOpen)).on_click(move |_, window, cx| {
                    Workspace::with_global(window, cx, move |workspace, window, cx| workspace.open_project_into(pane, window, cx));
                }))
            });

        v_flex()
            .w_full()
            .items_center()
            .gap(px(if compact { 10. } else { 14. }))
            .child(gpui_kit::svg().path(MARK).size(px(40.)).text_color(color(theme::ACCENT)))
            .child(div().text_size(px(28.)).font_weight(FontWeight::SEMIBOLD).text_color(color(theme::TEXT)).child("要做什么？"))
            .child(
                h_flex()
                    .gap(px(if compact { 5. } else { 8. }))
                    .when(compact, |row| row.w_full().flex_wrap().justify_center())
                    .text_size(px(13.5))
                    .text_color(color(theme::MUTED))
                    .child("在")
                    .child(project_button)
                    .when_some(branch, |this, branch| {
                        this.child("的").child(branch_chip(branch, cx)).child("分支上工作")
                    })
                    .when(session.read(cx).branch.is_none(), |this| this.child("里工作")),
            )
            .into_any_element()
    }

    fn render_suggestions(&self, cx: &mut Context<Self>) -> AnyElement {
        const SUGGESTIONS: [(Lucide, &str); 3] = [
            (Lucide::Gauge, "找出启动最慢的三个环节，给出优化方案"),
            (Lucide::CircleCheck, "给最近改动的模块补单元测试并跑通"),
            (Lucide::Pencil, "把 README 的安装步骤更新到最新版本"),
        ];
        let compact = self.width <= COMPACT_WIDTH;
        h_flex()
            .when(compact, |list| list.flex_col())
            .w_full()
            .max_w(px(COMPOSER_WIDTH))
            .mx_auto()
            .gap(px(if compact { 6. } else { 10. }))
            .items_stretch()
            .children(SUGGESTIONS.into_iter().enumerate().map(|(index, (glyph, text))| {
                v_flex()
                    .id(("suggest", index))
                    .when(!compact, |card| card.flex_1())
                    .when(compact, |card| card.flex_row().items_center().w_full())
                    .min_w_0()
                    .gap(px(8.))
                    .px(px(if compact { 9. } else { 14. }))
                    .py(px(if compact { 6. } else { 12. }))
                    .rounded(px(14.))
                    .border_1()
                    .border_color(color(theme::LINE_SOFT))
                    .bg(color(0x1a1a1c))
                    .text_size(px(13.))
                    .line_height(relative(1.5))
                    .text_color(color(theme::TEXT_2))
                    .cursor_pointer()
                    .hover(|style| style.bg(color(theme::RAISED)).border_color(color(theme::LINE)))
                    .child(div().flex_none().child(Icon::new(glyph).size(px(16.)).text_color(color(theme::ACCENT))))
                    .child(div().min_w_0().child(text))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.composer.update(cx, |composer, cx| {
                            composer.set_value(text, window, cx);
                            composer.focus(window, cx);
                        });
                    }))
            }))
            .into_any_element()
    }

    // -----------------------------------------------------------------------
    // Rendering: composer, panel, status line
    // -----------------------------------------------------------------------

    fn render_composer(&self, session: &Entity<Session>, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let host = cx.global::<PiHost>();
        let probed = host.probed;
        let state = session.read(cx);
        let busy = state.status() != Status::Idle;
        let empty_thread = state.items.is_empty();
        let model_name: SharedString = match &state.model {
            Some(model) if is_free_model(model) => format!("{}（免费）", model_display_name(model)).into(),
            Some(model) => model_display_name(model).into(),
            None if probed => "未配置模型".into(),
            None => "读取模型…".into(),
        };
        let model_source = state.model.as_ref().map(model_source);
        let thinking = state.thinking;
        let approval = state.approval;
        let context_percent = state.context_percent;
        let has_text = !self.composer.read(cx).value().trim().is_empty();
        let composer_focused = self.composer.read(cx).focus_handle(cx).contains_focused(window, cx);
        let narrow = self.width < 620.;
        let very_narrow = self.width < 480.;

        let mode_session = session.clone();
        let mode_color = mode_color(approval);
        let mode_picker = Button::new("mode-picker")
            .custom(picker_variant(mode_color, cx))
            .h(px(28.))
            .px(px(8.))
            .rounded(px(8.))
            .text_size(px(13.))
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(Icon::new(mode_icon(approval)).size(px(14.)))
                    .when(!very_narrow, |this| this.child(approval.label()))
                    .child(Icon::new(Lucide::ChevronDown).size(px(14.)).text_color(color(theme::FAINT))),
            )
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                for mode in ApprovalMode::ALL {
                    let session = mode_session.clone();
                    menu = menu.item(
                        PopupMenuItem::element(move |_, _| {
                            h_flex()
                                .gap(px(10.))
                                .items_start()
                                .child(Icon::new(mode_icon(mode)).size(px(16.)).mt(px(2.)).text_color(mode_color_of(mode)))
                                .child(
                                    v_flex()
                                        .child(div().text_size(px(13.5)).child(mode.label()))
                                        .child(div().text_size(px(12.)).text_color(color(theme::FAINT)).child(mode.description())),
                                )
                        })
                        .checked(mode == approval)
                        .on_click(move |_, window, cx| {
                            session.update(cx, |session, cx| session.set_approval(mode, cx));
                            window.push_notification(format!("权限模式：{}", mode.label()), cx);
                        }),
                    );
                }
                menu.min_w(px(300.))
            });

        let picker_session = session.clone();
        let picker_pane = cx.entity();
        let open_pane = cx.entity().downgrade();
        let picker_width = (self.width - 32.).clamp(370., 660.);
        let model_picker = Popover::new("model-picker")
            .anchor(Anchor::BottomRight)
            .appearance(false)
            .trigger_style(StyleRefinement::default().min_w_0())
            .open(self.model_picker_open)
            .track_focus(&self.model_search.read(cx).focus_handle(cx))
            .on_open_change(move |open, window, cx| {
                open_pane.update(cx, |pane, cx| pane.set_model_picker_open(*open, window, cx)).ok();
            })
            .trigger(Trigger::new(move |open| {
                h_flex()
                    .id("model-picker-trigger")
                    .h(px(28.))
                    .min_w_0()
                    .gap(px(4.))
                    .px(px(8.))
                    .rounded(px(8.))
                    .text_size(px(13.))
                    .text_color(color(if open { theme::ACCENT_TEXT } else { theme::TEXT_2 }))
                    .cursor_pointer()
                    .when(open, |this| this.bg(alpha(theme::ACCENT, 0.12)))
                    .hover(|style| style.bg(color(theme::HOVER)))
                    .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(model_name))
                    .when(!narrow, |this| {
                        this.child(div().flex_none().text_color(color(theme::MUTED)).child(format!("· {}", effort_label(thinking))))
                            .when_some(model_source, |this, source| {
                                this.child(div().flex_none().text_size(px(12.)).text_color(color(theme::FAINT)).child(format!("· {source}")))
                            })
                    })
                    .child(Icon::new(if open { Lucide::ChevronUp } else { Lucide::ChevronDown }).size(px(14.)).ml(px(2.)).text_color(color(theme::FAINT)))
                    .into_any_element()
            }))
            .content(move |_, _, cx| model_picker_panel(&picker_session, &picker_pane, picker_width, cx));

        let attach = Button::new("attach")
            .custom(picker_variant(color(theme::MUTED), cx))
            .size(px(28.))
            .rounded(px(7.))
            .icon(Icon::new(Lucide::Plus))
            .dropdown_menu_with_anchor(Anchor::BottomLeft, {
                let pane = cx.entity_id();
                let composer = self.composer.clone();
                move |menu, _, _| {
                    let mention = composer.clone();
                    let command = composer.clone();
                    menu.item(PopupMenuItem::new("引用文件").icon(Icon::new(Lucide::AtSign)).on_click(move |_, window, cx| {
                        mention.update(cx, |composer, cx| {
                            let text = format!("{}@", composer.value());
                            composer.set_value(text, window, cx);
                            composer.focus(window, cx);
                        });
                    }))
                    .item(PopupMenuItem::new("调用命令").icon(Icon::new(Lucide::SquareSlash)).on_click(move |_, window, cx| {
                        command.update(cx, |composer, cx| {
                            composer.set_value("/", window, cx);
                            composer.focus(window, cx);
                        });
                    }))
                    .separator()
                    .item(PopupMenuItem::new("在其他项目里新建对话…").icon(Icon::new(Lucide::FolderOpen)).on_click(move |_, window, cx| {
                        Workspace::with_global(window, cx, move |workspace, window, cx| workspace.open_project_into(pane, window, cx));
                    }))
                }
            });

        let send: AnyElement = if busy {
            div()
                .id("stop")
                .flex_none()
                .size(px(32.))
                .ml(px(2.))
                .rounded_full()
                .bg(color(theme::TEXT))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .child(div().size(px(10.)).rounded(px(2.)).bg(color(0x111111)))
                .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                .into_any_element()
        } else {
            div()
                .id("send")
                .flex_none()
                .size(px(32.))
                .ml(px(2.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(color(if has_text { theme::ACCENT } else { 0x3a3a3f }))
                .text_color(color(if has_text { theme::ACCENT_INK } else { 0x6a6a72 }))
                .when(has_text, |this| this.cursor_pointer())
                .child(Icon::new(Lucide::ArrowUp).size(px(16.)))
                .on_click(cx.listener(|this, _, window, cx| this.submit(false, window, cx)))
                .into_any_element()
        };

        let context = context_percent.filter(|_| !empty_thread && !narrow).map(|percent| {
            h_flex()
                .flex_none()
                .gap(px(6.))
                .px(px(6.))
                .text_size(px(12.))
                .text_color(color(theme::FAINT))
                .child(ring(percent))
                .child(format!("{percent:.0}%"))
        });

        let mic = (!very_narrow).then(|| {
            icon_button("mic", Lucide::Mic, 28.).on_click(|_, window, cx| {
                window.push_notification("语音输入还没接入：需要打包成 .app 并申请麦克风权限", cx);
            })
        });

        v_flex()
            .w_full()
            .max_w(px(COMPOSER_WIDTH))
            .mx_auto()
            // XSmall gives the textarea 4px side padding and none vertically, so these
            // add up to the design's 12/18 frame plus the textarea's own 2px top padding.
            .pt(px(14.))
            .pr(px(12.))
            .pb(px(10.))
            .pl(px(if self.width <= COMPACT_WIDTH { 12. } else { 14. }))
            .rounded(px(22.))
            .bg(color(theme::RAISED))
            .border_1()
            .border_color(color(if composer_focused { 0x3e3e45 } else { theme::LINE }))
            .when(composer_focused, |this| {
                this.shadow(vec![BoxShadow {
                    color: theme::alpha(0xffffff, 0.025),
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(4.),
                    inset: false,
                }])
            })
            .child(Textarea::new(&self.composer).appearance(false).xsmall().text_size(px(14.5)).line_height(relative(1.6)))
            .child(
                h_flex()
                    .mt(px(4.))
                    .ml(px(-6.))
                    .gap(px(6.))
                    .child(attach)
                    .child(mode_picker)
                    .child(div().flex_1().min_w_0())
                    .children(context)
                    .child(model_picker)
                    .children(mic)
                    .child(send),
            )
            .into_any_element()
    }

    fn render_queue(&self, session: &Entity<Session>, cx: &App) -> Option<AnyElement> {
        let state = session.read(cx);
        let queued: Vec<String> = state.queue.steering.iter().chain(&state.queue.follow_up).cloned().collect();
        if queued.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .w_full()
                .max_w(px(COMPOSER_WIDTH))
                .mx_auto()
                .mb(px(8.))
                .gap(px(6.))
                .children(queued.into_iter().enumerate().map(|(index, text)| {
                    h_flex()
                        .id(("queued", index))
                        .gap(px(8.))
                        .py(px(6.))
                        .pl(px(12.))
                        .pr(px(8.))
                        .rounded(px(11.))
                        .bg(color(0x1c1c1e))
                        .border_1()
                        .border_dashed()
                        .border_color(color(theme::LINE))
                        .text_size(px(13.))
                        .text_color(color(theme::MUTED))
                        .child(Icon::new(Lucide::Clock).size(px(14.)))
                        .child("排队中")
                        .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(color(theme::TEXT_2)).child(store::first_line(&text)))
                }))
                .into_any_element(),
        )
    }

    fn render_dock(&self, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = session.read(cx);
        let pending = state.pending()?;
        let options = self.dock_options(cx);
        let mono = cx.theme().mono_font_family.clone();
        let saying = self.dock.saying;
        let selected = self.dock.selected;

        let (glyph, title, body, method, deadline): (Lucide, SharedString, Option<AnyElement>, String, Option<Instant>) = match &pending {
            Pending::Approval { tool, .. } if tool.name == "bash" => {
                let edited = self.command_edited(cx);
                let command = h_flex()
                    .mt(px(12.))
                    .gap(px(8.))
                    .py(px(3.))
                    .px(px(12.))
                    .rounded(px(11.))
                    .bg(color(theme::FIELD))
                    .border_1()
                    .border_color(color(theme::LINE_SOFT))
                    .font_family(mono.clone())
                    .text_size(px(13.))
                    .child(div().text_color(color(theme::ACCENT)).child("$"))
                    .child(div().flex_1().min_w_0().child(Input::new(&self.dock_command).appearance(false)))
                    .when(edited, |this| this.child(div().flex_none().text_size(px(11.5)).text_color(color(theme::ACCENT_TEXT)).child("已修改")));
                (Lucide::ShieldCheck, "运行这条命令？".into(), Some(command.into_any_element()), String::new(), None)
            }
            Pending::Approval { tool, .. } => {
                let detail = div()
                    .mt(px(4.))
                    .ml(px(27.))
                    .text_size(px(13.))
                    .text_color(color(theme::MUTED))
                    .font_family(mono.clone())
                    .child(timeline::tool_activity(tool));
                (Lucide::ShieldCheck, format!("允许调用 {}？", tool.name).into(), Some(detail.into_any_element()), String::new(), None)
            }
            Pending::Dialog { request, deadline, .. } => {
                let mut parts: Vec<AnyElement> = Vec::new();
                if let Some(message) = request.message.clone().filter(|message| !message.is_empty()) {
                    parts.push(div().mt(px(4.)).ml(px(27.)).text_size(px(13.)).line_height(relative(1.55)).text_color(color(theme::MUTED)).child(message).into_any_element());
                }
                if matches!(request.method.as_str(), "input" | "editor") {
                    let field = div()
                        .mt(px(12.))
                        .px(px(12.))
                        .py(px(6.))
                        .rounded(px(10.))
                        .bg(color(theme::FIELD))
                        .border_1()
                        .border_color(color(theme::LINE))
                        .text_size(px(13.5))
                        .when(request.method == "editor", |this| this.font_family(mono.clone()).text_size(px(12.5)))
                        .child(Textarea::new(&self.dock_field).appearance(false));
                    parts.push(field.into_any_element());
                }
                let glyph = match request.method.as_str() {
                    "input" => Lucide::TextAlignStart,
                    "editor" => Lucide::Pencil,
                    _ => Lucide::CircleQuestionMark,
                };
                let body = (!parts.is_empty()).then(|| v_flex().children(parts).into_any_element());
                (glyph, request.title.clone().unwrap_or_default().into(), body, request.method.clone(), *deadline)
            }
        };

        let option_rows: Vec<AnyElement> = options
            .iter()
            .enumerate()
            .map(|(index, (label, is_no))| {
                let is_selected = index == selected;
                let number_bg = match (is_selected, is_no) {
                    (true, true) => color(theme::RED),
                    (true, false) => color(theme::ACCENT),
                    _ => color(0x2c2c31),
                };
                let number_fg = match (is_selected, is_no) {
                    (true, true) => color(0x1d0b0a),
                    (true, false) => color(theme::ACCENT_INK),
                    _ => color(theme::MUTED),
                };
                h_flex()
                    .id(("dock-option", index))
                    .w_full()
                    .min_h(px(38.))
                    .gap(px(12.))
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(11.))
                    .text_size(px(14.))
                    .text_color(color(if is_selected { theme::TEXT } else { theme::TEXT_2 }))
                    .when(is_selected, |this| this.bg(color(0x2b2b30)))
                    .when(!is_selected, |this| this.hover(|style| style.bg(color(0x26262a))))
                    .cursor_pointer()
                    .child(
                        div()
                            .flex_none()
                            .size(px(22.))
                            .rounded(px(7.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(number_bg)
                            .text_color(number_fg)
                            .font_family(mono.clone())
                            .text_size(px(12.))
                            .child((index + 1).to_string()),
                    )
                    .child(label.clone())
                    .on_click(cx.listener(move |this, _, window, cx| this.dock_pick(index, window, cx)))
                    .into_any_element()
            })
            .collect();

        let mut keys: Vec<&str> = Vec::new();
        if !options.is_empty() {
            keys.push(if saying { "⏎ 拒绝并发送" } else { "↑↓ 选择" });
            keys.push(if saying { "Esc 返回" } else { "⏎ 确认" });
        }
        if matches!(method.as_str(), "input" | "editor") {
            keys.push("⏎ 提交");
        }
        if !saying {
            keys.push("Esc 停止");
        }

        let timer = deadline.map(|deadline| {
            let left = deadline.saturating_duration_since(Instant::now()).as_secs() + 1;
            let suffix = if method == "confirm" { "秒后按「否」继续" } else { "秒后自动跳过" };
            format!("{left} {suffix}")
        });

        let buttons: Vec<AnyElement> = match method.as_str() {
            "select" => vec![ghost_button("dock-skip", "跳过").h(px(30.)).on_click(cx.listener(|this, _, _, cx| this.dock_skip(cx))).into_any_element()],
            "input" | "editor" => vec![
                ghost_button("dock-skip", "跳过").h(px(30.)).on_click(cx.listener(|this, _, _, cx| this.dock_skip(cx))).into_any_element(),
                primary_button("dock-submit", "提交").h(px(30.)).on_click(cx.listener(|this, _, window, cx| this.dock_confirm(window, cx))).into_any_element(),
            ],
            _ => Vec::new(),
        };

        Some(
            v_flex()
                .id("dock")
                .relative()
                .w_full()
                .max_w(px(COMPOSER_WIDTH))
                .mx_auto()
                .overflow_hidden()
                .rounded(px(22.))
                .bg(color(theme::RAISED))
                .border_1()
                .border_color(alpha(theme::ACCENT, 0.42))
                .pt(px(14.))
                .px(px(14.))
                .pb(px(10.))
                .when_some(deadline.zip(match &pending {
                    Pending::Dialog { request, .. } => request.timeout,
                    _ => None,
                }), |this, (deadline, timeout)| {
                    // The bar drains every frame. The 1-second ticker only redraws the countdown text.
                    window.request_animation_frame();
                    let fraction = deadline.saturating_duration_since(Instant::now()).as_millis() as f32 / timeout.max(1) as f32;
                    this.child(div().absolute().top_0().left_0().h(px(2.)).w(relative(fraction.clamp(0., 1.))).bg(color(theme::ACCENT)).opacity(0.7))
                })
                .child(
                    h_flex()
                        .gap(px(9.))
                        .px(px(4.))
                        .child(Icon::new(glyph).size(px(16.)).text_color(color(theme::ACCENT)))
                        .child(div().flex_1().min_w_0().text_size(px(14.5)).font_weight(FontWeight::SEMIBOLD).text_color(color(theme::TEXT)).child(title))
                        .when_some(timer, |this, timer| this.child(div().flex_none().text_size(px(12.)).text_color(color(theme::FAINT)).child(timer))),
                )
                .children(body)
                .when(!option_rows.is_empty(), |this| {
                    this.child(
                        v_flex()
                            .key_context(DOCK_CONTEXT)
                            .track_focus(&self.dock_focus)
                            .mt(px(10.))
                            .gap(px(2.))
                            .on_action(cx.listener(|this, _: &DockUp, _, cx| this.dock_move(-1, cx)))
                            .on_action(cx.listener(|this, _: &DockDown, _, cx| this.dock_move(1, cx)))
                            .on_action(cx.listener(|this, _: &DockConfirm, window, cx| this.dock_confirm(window, cx)))
                            .on_action(cx.listener(|this, _: &DockPick1, window, cx| this.dock_pick(0, window, cx)))
                            .on_action(cx.listener(|this, _: &DockPick2, window, cx| this.dock_pick(1, window, cx)))
                            .on_action(cx.listener(|this, _: &DockPick3, window, cx| this.dock_pick(2, window, cx)))
                            .children(option_rows),
                    )
                })
                .when(saying, |this| {
                    this.child(
                        div()
                            .mt(px(8.))
                            .px(px(12.))
                            .py(px(6.))
                            .rounded(px(10.))
                            .bg(color(theme::FIELD))
                            .border_1()
                            .border_color(color(theme::LINE))
                            .text_size(px(13.5))
                            .child(Textarea::new(&self.dock_reason).appearance(false)),
                    )
                })
                .child(
                    h_flex()
                        .mt(px(8.))
                        .min_h(px(30.))
                        .gap(px(6.))
                        .pl(px(6.))
                        .pr(px(2.))
                        .child(h_flex().gap(px(12.)).text_size(px(12.)).text_color(color(theme::FAINT)).children(keys.into_iter().map(|key| div().child(key))))
                        .child(div().flex_1())
                        .children(buttons),
                )
                .into_any_element(),
        )
    }

    fn render_status(&self, session: &Entity<Session>, cx: &mut Context<Self>) -> AnyElement {
        let state = session.read(cx);
        let status = state.status();
        let turns = state.turns();
        let branch = state.branch.clone();
        let wide = self.width >= 900.;
        let show_branch = self.width >= 640.;
        let cost = state.stats.as_ref().map(|stats| stats.cost);
        let bold = |text: String| div().text_color(color(theme::MUTED)).child(text);
        let live_bold = |text: String| div().text_color(color(theme::TEXT_2)).child(text);

        let mut segments: Vec<AnyElement> = Vec::new();
        let mut running_hint = false;
        if let Some(live) = &state.live {
            let running = status == Status::Running;
            running_hint = running;
            segments.push(h_flex().gap(px(5.)).when(running, |this| this.child(spinner(11.))).child(format!("第 {turns} 轮")).into_any_element());
            if !running {
                segments.push(div().text_color(color(theme::TEXT_2)).child("等你处理").into_any_element());
            }
            let elapsed = live.started.elapsed();
            segments.push(match live.first_token {
                Some(first) => h_flex()
                    .gap(px(5.))
                    .child("首 token")
                    .child(live_bold(format_duration(first)))
                    .child("· 已")
                    .child(live_bold(format_duration(elapsed)))
                    .into_any_element(),
                None => h_flex().gap(px(5.)).child("等首 token").child(live_bold(format_duration(elapsed))).into_any_element(),
            });
            if wide {
                segments.push(
                    h_flex()
                        .gap(px(5.))
                        .child("输出")
                        .child(live_bold(format_tokens(live.output_tokens())))
                        .child("tok")
                        .when_some(live.tokens_per_second(), |this, rate| this.child("·").child(live_bold(format!("{rate:.0}"))).child("tok/s"))
                        .into_any_element(),
                );
            }
        } else if let Some(last) = &state.last_turn {
            segments.push(div().child(format!("{turns} 轮")).into_any_element());
            if wide {
                segments.push(
                    h_flex()
                        .gap(px(5.))
                        .when_some(last.first_token, |this, first| this.child("首 token").child(bold(format_duration(first))).child("·"))
                        .child("回复")
                        .child(bold(format_duration(last.total)))
                        .when_some(last.tokens_per_second, |this, rate| this.child("· 流式").child(bold(format!("{rate:.0}"))).child("tok/s"))
                        .into_any_element(),
                );
                if let Some(hit) = last.cache_hit {
                    segments.push(h_flex().gap(px(5.)).child("缓存命中").child(bold(format!("{hit:.0}%"))).into_any_element());
                }
            }
            segments.push(
                h_flex()
                    .gap(px(5.))
                    .child("输入")
                    .child(bold(format_tokens(last.input)))
                    .child("· 输出")
                    .child(bold(format_tokens(last.output)))
                    .child("tok")
                    .into_any_element(),
            );
            if let Some(cost) = cost {
                segments.push(bold(format!("${cost:.2}")).into_any_element());
            }
        }

        let separated: Vec<AnyElement> = segments
            .into_iter()
            .enumerate()
            .flat_map(|(index, segment)| {
                let bar = (index > 0).then(|| div().w(px(1.)).h(px(10.)).bg(color(0x34343a)).into_any_element());
                bar.into_iter().chain([segment])
            })
            .collect();

        let stats = (!separated.is_empty()).then(|| {
            let panel_session = session.clone();
            let pane = cx.entity();
            Popover::new("context-panel")
                .anchor(Anchor::BottomRight)
                .appearance(false)
                .trigger(Trigger::new(move |open| {
                    h_flex()
                        .id("status-stats")
                        .h(px(22.))
                        .gap(px(9.))
                        .px(px(6.))
                        .rounded(px(7.))
                        .text_color(color(theme::FAINT))
                        .when(open, |this| this.bg(color(theme::HOVER)))
                        .hover(|style| style.bg(color(theme::HOVER)))
                        .cursor_pointer()
                        .children(separated)
                        .into_any_element()
                }))
                .content(move |_, window, cx| context_panel(&panel_session, &pane, window, cx))
        });

        h_flex()
            .w_full()
            .max_w(px(COMPOSER_WIDTH))
            .mx_auto()
            .mt(px(7.))
            .h(px(22.))
            .gap(px(10.))
            .pl(px(10.))
            .pr(px(4.))
            .text_size(px(12.))
            .text_color(color(theme::FAINT))
            .whitespace_nowrap()
            .when(show_branch, |this| {
                this.child(
                    h_flex()
                        .min_w_0()
                        .overflow_hidden()
                        .gap(px(6.))
                        .text_color(color(theme::MUTED))
                        .map(|this| match branch {
                            Some(branch) => this
                                .child(Icon::new(Lucide::GitBranch).size(px(12.)))
                                .child(div().overflow_hidden().text_ellipsis().font_family(cx.theme().mono_font_family.clone()).text_size(px(11.5)).child(branch)),
                            None => this.child(Icon::new(Lucide::Folder).size(px(12.))).child(store::project_name(&session.read(cx).cwd)),
                        }),
                )
            })
            .child(div().flex_1())
            .children(stats)
            .when(running_hint, |this| this.child(div().flex_none().child("Esc 停止")))
            .into_any_element()
    }

    fn render_card(&self, session: &Entity<Session>, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.is_last || self.review_open || self.width < 1180. {
            return None;
        }
        let state = session.read(cx);
        if state.items.is_empty() {
            return None;
        }
        let branch = state.branch.clone()?;
        let review = self.review.read(cx);
        if review.cwd() != Some(state.cwd.as_path()) {
            return None;
        }
        let changes = review.changes();
        let mono = cx.theme().mono_font_family.clone();
        let last_run = state.items.iter().rev().find_map(|item| match &item.kind {
            ItemKind::Tool(tool) if tool.name == "bash" => Some(tool),
            _ => None,
        });
        let counts = |added: usize, removed: usize| {
            h_flex()
                .flex_none()
                .gap(px(6.))
                .font_family(mono.clone())
                .text_size(px(12.))
                .when(added > 0, |this| this.child(div().text_color(color(theme::GREEN)).child(format!("+{added}"))))
                .when(removed > 0, |this| this.child(div().text_color(color(theme::RED)).child(format!("-{removed}"))))
        };
        let divider = || div().mt(px(11.)).mb(px(8.)).h(px(1.)).bg(color(theme::LINE_SOFT));
        let files: Vec<AnyElement> = changes
            .files
            .iter()
            .take(4)
            .enumerate()
            .map(|(index, file)| {
                h_flex()
                    .id(("card-file", index))
                    .h(px(28.))
                    .mx(px(-6.))
                    .px(px(6.))
                    .gap(px(8.))
                    .rounded(px(6.))
                    .text_size(px(12.5))
                    .text_color(color(theme::TEXT_2))
                    .hover(|style| style.bg(color(theme::HOVER)))
                    .cursor_pointer()
                    .child(Icon::new(Lucide::File).size(px(14.)).text_color(color(theme::FAINT)))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().font_family(mono.clone()).child(file.path.rsplit('/').next().unwrap_or(&file.path).to_string()))
                    .child(counts(file.additions, file.deletions))
                    .on_click({
                        let path = file.path.clone();
                        cx.listener(move |this, _, window, cx| {
                            let path = path.clone();
                            this.with_workspace(window, cx, move |workspace, _, cx| workspace.jump_to_file(&path, cx));
                        })
                    })
                    .into_any_element()
            })
            .collect();
        let more = changes.files.len().saturating_sub(4);
        let has_files = !changes.files.is_empty();

        Some(
            v_flex()
                .absolute()
                .top(px(56.))
                .right(px(14.))
                .w(px(248.))
                .p(px(12.))
                .rounded(px(14.))
                .bg(color(0x1e1e20))
                .border_1()
                .border_color(color(theme::LINE))
                .shadow_lg()
                // The design's text lines use the browser's normal line height, about 1.3.
                .line_height(relative(1.3))
                .child(
                    h_flex()
                        .mb(px(8.))
                        .text_size(px(12.5))
                        .text_color(color(theme::MUTED))
                        .child("改动")
                        .child(div().flex_1())
                        .child(counts(changes.additions(), changes.deletions())),
                )
                .child(
                    h_flex()
                        .gap(px(8.))
                        .text_size(px(12.5))
                        .text_color(color(theme::TEXT_2))
                        .child(Icon::new(Lucide::GitBranch).size(px(14.)).text_color(color(theme::MUTED)))
                        .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().font_family(mono.clone()).child(format!("{} · {branch}", store::project_name(&state.cwd)))),
                )
                .child(divider())
                .children(files)
                .when(more > 0, |this| this.child(div().py(px(4.)).text_size(px(12.5)).text_color(color(theme::FAINT)).child(format!("还有 {more} 个文件"))))
                .when(has_files, |this| {
                    this.child(
                        h_flex()
                            .mt(px(10.))
                            .gap(px(6.))
                            .child(plain_button("card-review", "审查").flex_1().h(px(28.)).px(px(10.)).text_size(px(12.5)).justify_center().on_click(cx.listener(|this, _, window, cx| {
                                this.with_workspace(window, cx, |workspace, _, cx| workspace.open_review(false, cx));
                            })))
                            .child(primary_button("card-commit", "提交…").flex_1().h(px(28.)).px(px(10.)).text_size(px(12.5)).justify_center().on_click(cx.listener(|this, _, window, cx| {
                                this.review.update(cx, |review, cx| review.open_commit_dialog(window, cx));
                            }))),
                    )
                })
                .when(!has_files, |this| this.child(div().py(px(4.)).text_size(px(12.5)).text_color(color(theme::FAINT)).child("还没有改动")))
                .when_some(last_run, |this, run| {
                    let status: AnyElement = match run.state {
                        ToolState::Running | ToolState::Pending => spinner(13.),
                        ToolState::Done => Icon::new(Lucide::Check).size(px(14.)).text_color(color(theme::GREEN)).into_any_element(),
                        ToolState::AwaitingApproval => Icon::new(Lucide::ShieldCheck).size(px(14.)).text_color(color(theme::ACCENT)).into_any_element(),
                        _ => Icon::new(Lucide::X).size(px(14.)).text_color(color(theme::FAINT)).into_any_element(),
                    };
                    this.child(divider()).child(div().mb(px(2.)).text_size(px(12.5)).text_color(color(theme::MUTED)).child("终端")).child(
                        h_flex()
                            .id("card-terminal")
                            .h(px(28.))
                            .mx(px(-6.))
                            .px(px(6.))
                            .gap(px(8.))
                            .rounded(px(6.))
                            .text_size(px(12.5))
                            .text_color(color(theme::TEXT_2))
                            .hover(|style| style.bg(color(theme::HOVER)))
                            .cursor_pointer()
                            .child(status)
                            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().font_family(mono.clone()).child(timeline::command_of(run)))
                            .when_some(run.duration_ms, |this, ms| this.child(div().text_size(px(12.)).text_color(color(theme::FAINT)).child(format!("{} 秒", (ms / 1000).max(1)))))
                            .on_click(cx.listener(|this, _, window, cx| this.with_workspace(window, cx, |workspace, _, cx| workspace.open_review(true, cx)))),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_drop_overlay(&self, cx: &App) -> Option<AnyElement> {
        let zone = self.drop_zone?;
        if !cx.has_active_drag() {
            return None;
        }
        let (label, glyph) = match zone {
            DropZone::Left => ("在左侧拆分", Lucide::Columns2),
            DropZone::Right => ("在右侧拆分", Lucide::Columns2),
            DropZone::Center => ("移到这个窗格", Lucide::PanelRight),
        };
        let half = (self.width / 2.).max(10.);
        Some(
            div()
                .absolute()
                .top(px(TAB_BAR_HEIGHT + 6.))
                .bottom(px(10.))
                .left(px(if zone == DropZone::Right { half } else { 10. }))
                .right(px(if zone == DropZone::Left { half } else { 10. }))
                .rounded(px(16.))
                .border_2()
                .border_dashed()
                .border_color(alpha(theme::ACCENT, 0.55))
                .bg(alpha(theme::ACCENT, 0.07))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    h_flex()
                        .gap(px(8.))
                        .px(px(12.))
                        .py(px(7.))
                        .rounded(px(10.))
                        .bg(color(0x2a2414))
                        .text_size(px(13.))
                        .text_color(color(theme::ACCENT_TEXT))
                        .child(Icon::new(glyph).size(px(14.)))
                        .child(label),
                )
                .into_any_element(),
        )
    }

    fn on_body_drag_move(&mut self, event: &DragMoveEvent<DraggedTab>, cx: &mut Context<Self>) {
        let position = event.event.position;
        let bounds = event.bounds;
        let zone = bounds.contains(&position).then(|| {
            let fraction = ((position.x - bounds.left()) / bounds.size.width).clamp(0., 1.);
            let tab = event.drag(cx);
            let can_split = self.workspace.upgrade().is_some_and(|workspace| workspace.read(cx).can_split())
                && !(tab.from == cx.entity_id() && self.tabs.len() == 1);
            match fraction {
                fraction if can_split && fraction > 0.68 => DropZone::Right,
                fraction if can_split && fraction < 0.32 => DropZone::Left,
                _ => DropZone::Center,
            }
        });
        // Dropping a tab back into its own pane's middle does nothing, so show nothing.
        let zone = zone.filter(|zone| !(*zone == DropZone::Center && event.drag(cx).from == cx.entity_id()));
        if zone != self.drop_zone {
            self.drop_zone = zone;
            cx.notify();
        }
    }
}

impl Render for Pane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pane_id = cx.entity_id();
        let Some(session) = self.active_session().cloned() else {
            return div().flex_1().into_any_element();
        };
        let empty = {
            let session = session.read(cx);
            session.items.is_empty() && !session.loading
        };
        let compact = self.width <= COMPACT_WIDTH;
        let placeholder = match session.read(cx).status() {
            _ if empty && compact => "描述任务，@ 引用文件，\n/ 调用命令",
            _ if empty => EMPTY_PLACEHOLDER,
            Status::Running if compact => "运行中，回车把消息\n加入队列",
            Status::Running => "运行中，回车把消息加入队列",
            _ if compact => "补充要求，@ 引用文件，\n/ 调用命令",
            _ => "补充要求，@ 引用文件，/ 调用命令",
        };
        if self.placeholder != placeholder {
            self.placeholder = placeholder;
            self.composer.update(cx, |composer, cx| composer.set_placeholder(placeholder, window, cx));
        }
        let dock = self.render_dock(&session, window, cx);
        let asking = dock.is_some();
        let gutter = px(if compact { 14. } else { 32. });

        let composer_area = v_flex()
            .relative()
            .flex_none()
            .w_full()
            .when(!empty, |this| {
                this.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(px(-28.))
                        .h(px(28.))
                        .bg(linear_gradient(180., linear_color_stop(theme::alpha(theme::MAIN, 0.), 0.), linear_color_stop(color(theme::MAIN), 1.))),
                )
            })
            .pt(px(4.))
            .px(gutter)
            .pb(px(if empty && compact { 10. } else { 16. }))
            .children(self.render_queue(&session, cx))
            .children(dock.map(|dock| {
                // The panel rises 10px into the composer's place.
                let shown = entrance(self.dock.shown, Duration::from_millis(340), window);
                div().relative().top(px((1. - shown) * 10.)).opacity(shown).child(dock)
            }))
            .when(!asking, |this| this.child(self.render_composer(&session, window, cx)))
            .when(!empty, |this| this.child(self.render_status(&session, cx)));

        let body = if empty {
            let space = if compact {
                div().h(px((f32::from(window.viewport_size().height) * 0.07).clamp(16., 48.) + 8.))
            } else {
                div().h(relative(0.2)).min_h(px(80.))
            };
            v_flex()
                .flex_1()
                .min_h_0()
                .child(space.flex_none())
                .child(div().px(gutter).pb(px(if compact { 14. } else { 28. })).child(self.render_hero(&session, cx)))
                .child(composer_area)
                .child(div().px(gutter).pt(px(if compact { 0. } else { 10. })).child(self.render_suggestions(cx)))
                .child(div().flex_1())
                .into_any_element()
        } else {
            v_flex()
                .flex_1()
                .min_h_0()
                .child(self.render_thread(&session, cx))
                .child(composer_area)
                .into_any_element()
        };

        v_flex()
            .id(("pane", pane_id.as_u64()))
            .key_context(PANE_CONTEXT)
            .relative()
            .size_full()
            .min_w_0()
            .on_action(cx.listener(|this, _: &StopRun, window, cx| this.on_escape(window, cx)))
            .on_any_mouse_down(cx.listener(|this, _, window, cx| this.request_focus(window, cx)))
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<DraggedTab>, _, cx| this.on_body_drag_move(event, cx)))
            .on_drop(cx.listener(move |this, tab: &DraggedTab, window, cx| {
                let Some(zone) = this.drop_zone.take() else {
                    return;
                };
                let (session, from) = (tab.session.clone(), tab.from);
                let index = this.tabs.len();
                this.with_workspace(window, cx, move |workspace, window, cx| match zone {
                    DropZone::Center => workspace.move_tab(from, pane_id, session, index, window, cx),
                    DropZone::Left => workspace.split(pane_id, session, Side::Left, window, cx),
                    DropZone::Right => workspace.split(pane_id, session, Side::Right, window, cx),
                });
                cx.notify();
            }))
            .child(self.render_tab_bar(window, cx))
            .child(body)
            .children(self.render_card(&session, cx))
            .children(self.render_drop_overlay(cx))
            .into_any_element()
    }
}

fn context_panel(session: &Entity<Session>, pane: &Entity<Pane>, _window: &mut Window, cx: &mut App) -> AnyElement {
    let state = session.read(cx);
    let busy = state.status() != Status::Idle;
    let model = state.model.clone();
    let stats = state.stats.clone().unwrap_or_default();
    let usage = stats.context_usage.clone().unwrap_or_default();
    let window_size = usage.context_window.max(model.as_ref().map(|model| model.context_window).unwrap_or(0));
    let used = usage.tokens;
    let percent = usage.percent;
    let auto = state.auto_compaction;
    let file = state.file.clone();
    let compact_open = pane.read(cx).compact_open;
    let compact_input = pane.read(cx).compact_input.clone();
    let mono = cx.theme().mono_font_family.clone();
    let model_label = model.as_ref().map(|model| if model.name.is_empty() { model.id.clone() } else { model.name.clone() }).unwrap_or_else(|| "未选模型".into());

    let section = || v_flex().px(px(16.)).py(px(13.)).border_t_1().border_color(color(theme::LINE));
    let kv = |label: &str, value: AnyElement| {
        h_flex().gap(px(8.)).text_size(px(12.5)).text_color(color(theme::MUTED)).child(label.to_string()).child(div().flex_1()).child(value)
    };
    let value = |text: String| div().text_color(color(theme::TEXT_2)).child(text).into_any_element();

    let status_text = match (used, window_size) {
        (None, _) if stats.context_usage.is_some() => "刚压缩过，下一次回复后显示准确数值".to_string(),
        (Some(used), size) if size > 0 => {
            let left = size.saturating_sub(used);
            let until = size.saturating_sub(RESERVE_TOKENS).saturating_sub(used);
            if auto && until > 0 {
                format!("还剩 {}，再用 {} 会自动压缩", format_tokens(left), format_tokens(until))
            } else {
                format!("还剩 {}", format_tokens(left))
            }
        }
        _ => "发出第一条消息后显示".to_string(),
    };
    let reserve_fraction = if window_size > 0 { RESERVE_TOKENS as f32 / window_size as f32 } else { 0. };
    let fill = percent.unwrap_or(0.) as f32 / 100.;

    let tokens = &stats.tokens;
    let parts = [
        ("输入", tokens.input, color(theme::SLATE)),
        ("输出", tokens.output, color(theme::ACCENT)),
        ("缓存读取", tokens.cache_read, color(theme::GREEN)),
        ("缓存写入", tokens.cache_write, color(0xb58cf0)),
    ];
    let total: u64 = parts.iter().map(|part| part.1).sum();
    let hit = (tokens.cache_read + tokens.input > 0).then(|| tokens.cache_read as f64 / (tokens.cache_read + tokens.input) as f64 * 100.);
    let price = model.as_ref().map(|model| model.cost).filter(|cost| cost.input > 0. || cost.output > 0.);

    let gauge = div()
        .relative()
        .h(px(8.))
        .mt(px(10.))
        .mb(px(8.))
        .rounded(px(4.))
        .bg(color(0x34343a))
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .w(relative(reserve_fraction))
                .rounded_r(px(4.))
                .border_l_2()
                .border_color(color(0x8a8a93))
                .bg(alpha(0xffffff, 0.12)),
        )
        .child(div().absolute().top_0().bottom_0().left_0().w(relative(fill.clamp(0., 1.))).rounded(px(4.)).bg(color(theme::ACCENT)));

    let stack = h_flex()
        .h(px(6.))
        .mt(px(2.))
        .mb(px(10.))
        .gap(px(2.))
        .rounded(px(3.))
        .overflow_hidden()
        .children(parts.iter().filter(|part| part.1 > 0).map(|(_, count, tint)| div().h_full().flex_grow(1.).flex_basis(relative(*count as f32 / total.max(1) as f32)).bg(*tint)));

    let legend = v_flex().gap(px(6.)).children([&parts[0..2], &parts[2..4]].map(|row| {
        h_flex().gap(px(16.)).children(row.iter().map(|(label, count, tint)| {
            h_flex()
                .flex_1()
                .gap(px(7.))
                .text_size(px(12.5))
                .text_color(color(theme::MUTED))
                .child(div().size(px(8.)).rounded(px(2.)).bg(*tint))
                .child(label.to_string())
                .child(div().flex_1())
                .child(div().font_family(mono.clone()).text_size(px(12.)).text_color(color(theme::TEXT_2)).child(format_tokens(*count)))
        }))
    }));

    let compact_pane = pane.clone();
    let auto_session = session.clone();
    let clone_session = session.clone();
    let export_session = session.clone();
    let submit_pane = pane.clone();

    v_flex()
        .w(px(400.))
        .rounded(px(12.))
        .bg(color(theme::MENU))
        .border_1()
        .border_color(color(0x34343a))
        .shadow_xl()
        .overflow_hidden()
        .child(
            section()
                .border_t_0()
                .child(
                    h_flex()
                        .gap(px(6.))
                        .mb(px(10.))
                        .text_size(px(12.))
                        .text_color(color(theme::FAINT))
                        .child("上下文")
                        .child(div().flex_1())
                        .child(div().text_color(color(theme::MUTED)).child(if window_size > 0 {
                            format!("{model_label} · {} 窗口", format_tokens(window_size))
                        } else {
                            model_label.clone()
                        })),
                )
                .child(
                    h_flex()
                        .items_baseline()
                        .gap(px(4.))
                        .child(div().text_size(px(26.)).font_weight(FontWeight::SEMIBOLD).text_color(color(theme::TEXT)).child(match percent {
                            Some(percent) => format!("{percent:.0}%"),
                            None => "–".to_string(),
                        }))
                        .when_some(used.filter(|_| window_size > 0), |this, used| {
                            this.child(div().text_size(px(13.)).text_color(color(theme::MUTED)).child(format!("{} / {}", format_tokens(used), format_tokens(window_size))))
                        }),
                )
                .child(gauge)
                .child(div().text_size(px(12.5)).text_color(color(theme::MUTED)).child(status_text)),
        )
        .child(
            section()
                .child(
                    h_flex()
                        .mb(px(10.))
                        .text_size(px(12.))
                        .text_color(color(theme::FAINT))
                        .child("本会话用量")
                        .child(div().flex_1())
                        .child(div().text_color(color(theme::MUTED)).child(format!("{} token", format_tokens(tokens.total.max(total))))),
                )
                .child(stack)
                .child(legend)
                .child(div().mt(px(10.)).child(kv("缓存命中率", value(hit.map(|hit| format!("{hit:.0}%")).unwrap_or_else(|| "–".into()))))),
        )
        .child(
            section()
                .gap(px(7.))
                .child(kv("花费", div().text_size(px(15.)).text_color(color(theme::TEXT)).child(format!("${:.2}", stats.cost)).into_any_element()))
                .child(kv(
                    "单价",
                    value(match price {
                        Some(price) => format!("输入 ${} · 输出 ${} / 百万 token", price.input, price.output),
                        None => "未提供单价".to_string(),
                    }),
                ))
                .child(kv(
                    "消息",
                    value(format!("你 {} 条 · 回复 {} 条 · 工具 {} 次", stats.user_messages, stats.assistant_messages, stats.tool_calls)),
                ))
                .when_some(file, |this, file| {
                    let shown = file.file_name().map(|name| format!("…/{}", name.to_string_lossy())).unwrap_or_default();
                    let full = file.display().to_string();
                    this.child(
                        h_flex()
                            .mt(px(1.))
                            .gap(px(6.))
                            .py(px(6.))
                            .pl(px(10.))
                            .pr(px(6.))
                            .rounded(px(8.))
                            .bg(color(0x1a1a1c))
                            .font_family(mono.clone())
                            .text_size(px(11.5))
                            .text_color(color(theme::MUTED))
                            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(shown))
                            .child(icon_button("copy-session-path", Lucide::Copy, 22.).on_click(move |_, window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(full.clone()));
                                window.push_notification("已复制会话文件路径", cx);
                            })),
                    )
                }),
        )
        .child(
            section()
                .child(
                    h_flex()
                        .id("auto-compaction")
                        .gap(px(10.))
                        .cursor_pointer()
                        .child(switch(auto))
                        .child(
                            v_flex()
                                .child(div().text_size(px(13.)).text_color(color(theme::TEXT_2)).child("自动压缩"))
                                .child(div().mt(px(2.)).text_size(px(12.)).text_color(color(theme::FAINT)).child(format!("剩余不足 {} 时，把较早的对话总结成摘要", format_tokens(RESERVE_TOKENS)))),
                        )
                        .on_click(move |_, _, cx| auto_session.update(cx, |session, cx| session.set_auto_compaction(!auto, cx))),
                )
                .child(
                    h_flex()
                        .mt(px(12.))
                        .gap(px(6.))
                        .flex_wrap()
                        .child(
                            plain_button("compact-open", "压缩上下文…")
                                .h(px(30.))
                                .px(px(11.))
                                .text_size(px(12.5))
                                .when(busy, |this| this.opacity(0.45))
                                .when(!busy, |this| {
                                    this.on_click(move |_, window, cx| {
                                        compact_pane.update(cx, |pane, cx| {
                                            pane.compact_open = !pane.compact_open;
                                            pane.compact_input.update(cx, |input, cx| input.focus(window, cx));
                                            cx.notify();
                                        })
                                    })
                                }),
                        )
                        .child(plain_button("clone-session", "复制一份会话").h(px(30.)).px(px(11.)).text_size(px(12.5)).on_click(move |_, _, cx| {
                            clone_session.update(cx, |session, cx| session.clone_session(cx));
                        }))
                        .child(plain_button("export-html", "导出 HTML").h(px(30.)).px(px(11.)).text_size(px(12.5)).on_click(move |_, _, cx| {
                            export_session.update(cx, |session, cx| session.export_html(cx));
                        })),
                )
                .when(compact_open, |this| {
                    this.child(
                        h_flex()
                            .mt(px(10.))
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex_1()
                                    .h(px(30.))
                                    .px(px(10.))
                                    .flex()
                                    .items_center()
                                    .rounded(px(8.))
                                    .bg(color(theme::FIELD))
                                    .border_1()
                                    .border_color(color(theme::LINE))
                                    .text_size(px(12.5))
                                    .child(Input::new(&compact_input).appearance(false)),
                            )
                            .child(primary_button("compact-submit", "压缩").h(px(30.)).px(px(11.)).text_size(px(12.5)).on_click(move |_, window, cx| {
                                submit_pane.update(cx, |pane, cx| pane.compact(window, cx));
                            })),
                    )
                }),
        )
        .into_any_element()
}

pub fn format_tokens(count: u64) -> String {
    match count {
        0..1000 => count.to_string(),
        1000..1_000_000 => format!("{:.1}k", count as f64 / 1000.),
        _ => format!("{:.2}M", count as f64 / 1_000_000.),
    }
}

/// A 14px ring showing how full the context is.
/// A 14px pie: the used share of the context window over a dark disc.
fn ring(percent: f64) -> AnyElement {
    let tint = if percent > 80. { color(theme::ACCENT) } else { color(theme::MUTED) };
    let share = (percent / 100.).clamp(0., 1.) as f32;
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let radius = bounds.size.width.min(bounds.size.height) / 2.;
            let center = bounds.center();
            window.paint_quad(fill(Bounds::centered_at(center, size(radius * 2., radius * 2.)), color(0x3a3a3f)).corner_radii(radius));
            if share >= 1. {
                window.paint_quad(fill(Bounds::centered_at(center, size(radius * 2., radius * 2.)), tint).corner_radii(radius));
                return;
            }
            if share <= 0. {
                return;
            }
            // Clockwise from twelve o'clock, like a CSS conic gradient.
            let angle = share * std::f32::consts::TAU;
            let start = point(center.x, center.y - radius);
            let end = point(center.x + radius * angle.sin(), center.y - radius * angle.cos());
            let mut path = PathBuilder::fill();
            path.move_to(center);
            path.line_to(start);
            path.arc_to(point(radius, radius), px(0.), share > 0.5, true, end);
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(path, tint);
            }
        },
    )
    .flex_none()
    .size(px(14.))
    .into_any_element()
}

fn branch_chip(branch: String, cx: &App) -> AnyElement {
    h_flex()
        .h(px(24.))
        .px(px(8.))
        .gap(px(6.))
        .rounded(px(6.))
        .bg(color(theme::RAISED))
        .text_color(color(theme::SLATE))
        .text_size(px(12.))
        .font_family(cx.theme().mono_font_family.clone())
        .child(Icon::new(Lucide::GitBranch).size(px(14.)))
        .child(branch)
        .into_any_element()
}

/// A dot that pulses while the session waits on the user.
pub fn pulse_dot(id: (&'static str, u64)) -> AnyElement {
    use gpui_kit::{Animation, AnimationExt as _};
    div()
        .size(px(7.))
        .rounded_full()
        .bg(color(theme::ACCENT))
        .with_animation(
            gpui_kit::ElementId::NamedInteger(id.0.into(), id.1),
            Animation::new(std::time::Duration::from_secs(2)).repeat().with_easing(gpui_kit::pulsating_between(0.35, 1.)),
            |dot, delta| dot.opacity(delta),
        )
        .into_any_element()
}

fn picker_variant(foreground: Hsla, cx: &App) -> ButtonCustomVariant {
    ButtonCustomVariant::new(cx)
        .color(gpui_kit::transparent_black())
        .foreground(foreground)
        .hover(color(theme::HOVER))
        .active(color(theme::HOVER))
        .hover_foreground(foreground)
}

/// Gateway ids like `qoder/dfmodel` are grouped by their prefix, other models by provider.
fn model_group(model: &Model) -> String {
    match model.id.split_once('/') {
        Some((prefix, _)) => prefix.to_string(),
        None => model.provider.clone(),
    }
}

/// Gateway names read `Hy4 flash (FREE) · WorkBuddy`: the model, then where it comes from.
fn model_display_name(model: &Model) -> String {
    if model.name.is_empty() {
        return model.id.clone();
    }
    let name = model.name.split(" · ").next().unwrap_or(&model.name);
    name.replace(" (FREE)", "").replace("(FREE)", "").trim().to_string()
}

fn model_source(model: &Model) -> String {
    if model_group(model) == "auto" {
        return "自动路由".into();
    }
    match model.name.rsplit_once(" · ") {
        Some((_, source)) => source.to_string(),
        None => model_group(model),
    }
}

fn is_free_model(model: &Model) -> bool {
    model.name.to_uppercase().contains("(FREE)") || model.id.ends_with("-free")
}

fn format_context_window(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        let millions = format!("{:.1}", tokens as f64 / 1_000_000.);
        format!("{}M", millions.trim_end_matches(".0"))
    } else {
        format!("{}K", tokens / 1000)
    }
}

/// Groups in the order pi lists them.
fn model_groups(models: &[Model]) -> Vec<String> {
    let mut groups: Vec<String> = Vec::new();
    for model in models {
        let group = model_group(model);
        if !groups.contains(&group) {
            groups.push(group);
        }
    }
    groups
}

/// Letter badge shown before a group in the picker: letter, background and text color.
fn group_badge(group: &str, label: &str) -> (String, u32, u32) {
    match group {
        "workbuddy" => ("W".into(), 0x21463e, 0x8fe4c5),
        "trae-cn" => ("T".into(), 0x3e3d53, 0xd2d0f5),
        "qoder" => ("Q".into(), 0x373b40, 0xd6dce3),
        "codex" => ("C".into(), 0x31433b, 0xbbd8c8),
        "yyh" => ("Y".into(), 0x4b3431, 0xedb6a7),
        "auto" => ("A".into(), 0x373b50, 0xbdcafa),
        _ => {
            let letter = label.chars().next().map(|letter| letter.to_uppercase().to_string()).unwrap_or_default();
            (letter, theme::RAISED_2, theme::TEXT_2)
        }
    }
}

/// Models the picker lists, kept together by group.
fn picker_models(models: &[Model], group: Option<&str>, query: &str) -> Vec<Model> {
    let query = query.trim().to_lowercase();
    model_groups(models)
        .into_iter()
        .filter(|candidate| group.is_none_or(|group| group == candidate))
        .flat_map(|group| models.iter().filter(move |model| model_group(model) == group))
        .filter(|model| {
            let free = if is_free_model(model) { " 免费" } else { "" };
            format!("{} {}{free}", model.id, model.name).to_lowercase().contains(&query)
        })
        .cloned()
        .collect()
}

fn model_key(model: &Model) -> (String, String) {
    (model.provider.clone(), model.id.clone())
}

fn highlighted_position(visible: &[Model], highlight: Option<&(String, String)>) -> usize {
    highlight.and_then(|key| visible.iter().position(|model| &model_key(model) == key)).unwrap_or(0)
}

/// Child index of a model in the picker list. With every group shown, each group has a caption row above it.
fn picker_row_index(visible: &[Model], position: usize, with_captions: bool) -> usize {
    if !with_captions || visible.is_empty() {
        return position;
    }
    let captions = (0..=position).filter(|&index| index == 0 || model_group(&visible[index]) != model_group(&visible[index - 1])).count();
    position + captions
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TabMenuItem {
    SplitRight,
    SplitLeft,
    Move,
    Close,
    CloseOthers,
}

impl TabMenuItem {
    fn presentation(self) -> (&'static str, Option<Lucide>) {
        match self {
            Self::SplitRight => ("向右拆分", Some(Lucide::Columns2)),
            Self::SplitLeft => ("向左拆分", Some(Lucide::Columns2)),
            Self::Move => ("移到另一个窗格", Some(Lucide::ChevronRight)),
            Self::Close => ("关闭", Some(Lucide::X)),
            Self::CloseOthers => ("关闭其他标签", None),
        }
    }

    fn run(self, pane: EntityId, session: Entity<Session>, window: &mut Window, cx: &mut App) {
        Workspace::with_global(window, cx, move |workspace, window, cx| match self {
            Self::SplitRight => workspace.split(pane, session, Side::Right, window, cx),
            Self::SplitLeft => workspace.split(pane, session, Side::Left, window, cx),
            Self::Move => workspace.move_to_other_pane(pane, session, window, cx),
            Self::Close => workspace.close_tab(pane, &session, window, cx),
            Self::CloseOthers => workspace.close_other_tabs(pane, &session, window, cx),
        });
    }
}

fn render_tab_menu(pane: &WeakEntity<Pane>, session: &Entity<Session>, has_other_pane: bool, cx: &mut Context<PopoverState>) -> AnyElement {
    use TabMenuItem::{Close, CloseOthers, Move, SplitLeft, SplitRight};

    let items: Vec<_> = [SplitRight, SplitLeft, Move, Close, CloseOthers].into_iter()
        .filter(|item| *item != Move || has_other_pane)
        .collect();
    let Some(pane_entity) = pane.upgrade() else {
        return div().into_any_element();
    };
    let pane_state = pane_entity.read(cx);
    let focus = pane_state.tab_menu_focus.clone();
    let selected = pane_state.tab_menu_selection;
    let selected_item = selected.and_then(|index| items.get(index).copied());
    let pane_id = pane.entity_id();
    let count = items.len();
    let move_selection = |delta: isize| {
        let pane = pane.clone();
        move |cx: &mut App| {
            let _ = pane.update(cx, |pane, cx| {
                let next = pane.tab_menu_selection.map_or_else(
                    || if delta > 0 { 0 } else { count - 1 },
                    |index| (index as isize + delta).rem_euclid(count as isize) as usize,
                );
                pane.tab_menu_selection = Some(next);
                cx.notify();
            });
        }
    };
    let up = move_selection(-1);
    let down = move_selection(1);
    let popover = cx.entity().downgrade();
    let run = |item: TabMenuItem| {
        let session = session.clone();
        let popover = popover.clone();
        move |window: &mut Window, cx: &mut App| {
            let _ = popover.update(cx, |state, cx| state.dismiss(window, cx));
            item.run(pane_id, session.clone(), window, cx);
        }
    };
    let mut menu = v_flex()
        .id("tab-context-menu")
        .role(Role::Menu)
        .aria_label("标签操作")
        .key_context(TAB_MENU_CONTEXT)
        .track_focus(&focus)
        .w(px(220.))
        .p(px(6.))
        .rounded(px(12.))
        .bg(color(0x222225))
        .border_1()
        .border_color(color(0x34343a))
        .shadow(vec![BoxShadow {
            color: alpha(0x000000, 0.45),
            offset: point(px(0.), px(18.)),
            blur_radius: px(40.),
            spread_radius: px(0.),
            inset: false,
        }])
        .on_action(move |_: &TabMenuUp, _, cx| up(cx))
        .on_action(move |_: &TabMenuDown, _, cx| down(cx))
        .on_action({
            let close = run(Close);
            move |_: &CloseTab, window, cx| close(window, cx)
        })
        .on_action({
            let confirm = selected_item.map(run);
            move |_: &TabMenuConfirm, window, cx| {
                if let Some(action) = &confirm {
                    action(window, cx);
                }
            }
        });

    for (index, item) in items.into_iter().enumerate() {
        let (label, icon) = item.presentation();
        let click = run(item);
        if item == Close {
            menu = menu.child(div().mx(px(4.)).my(px(6.)).h(px(1.)).bg(color(0x303035)));
        }
        menu = menu.child(
            h_flex()
                .id(("tab-menu-item", index))
                .role(Role::MenuItem)
                .aria_label(label)
                .h(px(33.))
                .px(px(10.))
                .gap(px(10.))
                .rounded(px(8.))
                .text_size(px(13.5))
                .text_color(color(theme::TEXT_2))
                .when(Some(index) == selected, |row| row.bg(color(0x2d2d31)).text_color(color(theme::TEXT)))
                .hover(|row| row.bg(color(0x2d2d31)).text_color(color(theme::TEXT)))
                .cursor_pointer()
                .when_some(icon, |row, icon| row.child(Icon::new(icon).size(px(14.)).text_color(color(theme::MUTED))))
                .child(div().flex_1().child(label))
                .when(item == Close, |row| {
                    let shortcut = if cfg!(target_os = "macos") { "⌘W" } else { "Ctrl+W" };
                    row.child(div().text_size(px(12.)).text_color(color(theme::FAINT)).child(shortcut))
                })
                .on_click(move |_, window, cx| click(window, cx)),
        );
    }

    menu.into_any_element()
}

fn model_picker_panel(session: &Entity<Session>, pane: &Entity<Pane>, width: f32, cx: &mut App) -> AnyElement {
    let models = cx.global::<PiHost>().models.clone();
    let state = session.read(cx);
    let current = state.model.as_ref().map(|model| (model.provider.clone(), model.id.clone()));
    let thinking = state.thinking;
    let pane_state = pane.read(cx);
    let search = pane_state.model_search.clone();
    let group_filter = pane_state.model_group_filter.clone();
    let rows_scroll = pane_state.model_rows_scroll.clone();
    let query = search.read(cx).value();
    let mono = cx.theme().mono_font_family.clone();
    let visible = picker_models(&models, group_filter.as_deref(), &query);
    let highlighted = highlighted_position(&visible, pane_state.model_highlight.as_ref());

    let group_button = |index: usize, group: Option<String>, label: String, count: usize, leading: AnyElement| {
        let active = group == group_filter;
        let pane = pane.clone();
        h_flex()
            .id(("model-group", index))
            .h(px(34.))
            .gap(px(9.))
            .px(px(9.))
            .rounded(px(7.))
            .text_size(px(13.))
            .text_color(color(if active { theme::ACCENT_TEXT } else { theme::TEXT_2 }))
            .when(active, |this| this.bg(alpha(theme::ACCENT, 0.13)))
            .cursor_pointer()
            .hover(|style| style.bg(color(theme::HOVER)))
            .child(leading)
            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(label))
            .child(div().font_family(mono.clone()).text_size(px(11.)).text_color(color(if active { theme::ACCENT_TEXT } else { theme::FAINT })).child(count.to_string()))
            .on_click(move |_, window, cx| {
                pane.update(cx, |pane, cx| {
                    pane.model_group_filter = group.clone();
                    pane.reset_model_highlight();
                    pane.model_search.update(cx, |search, cx| {
                        search.set_value("", window, cx);
                        search.focus(window, cx);
                    });
                    cx.notify();
                });
            })
    };
    let groups = model_groups(&models);
    let nav = v_flex()
        .id("model-groups")
        .w(px(158.))
        .flex_none()
        .p(px(8.))
        .gap(px(2.))
        .overflow_y_scroll()
        .border_r_1()
        .border_color(color(theme::LINE))
        .bg(color(theme::PANEL))
        .child(div().px(px(9.)).pt(px(2.)).pb(px(6.)).text_size(px(11.)).text_color(color(theme::FAINT)).child("模型分组"))
        .child(group_button(
            0,
            None,
            "全部模型".into(),
            models.len(),
            Icon::new(Lucide::LayoutPanelLeft).size(px(15.)).text_color(color(theme::TEXT_2)).into_any_element(),
        ))
        .child(div().h(px(1.)).mx(px(6.)).my(px(6.)).bg(color(theme::LINE)))
        .children(groups.iter().enumerate().map(|(index, group)| {
            let group_models: Vec<&Model> = models.iter().filter(|model| &model_group(model) == group).collect();
            let label = group_models.first().map(|model| model_source(model)).unwrap_or_else(|| group.clone());
            let (letter, background, foreground) = group_badge(group, &label);
            let badge = div()
                .flex_none()
                .size(px(21.))
                .rounded(px(5.))
                .flex()
                .items_center()
                .justify_center()
                .bg(color(background))
                .text_color(color(foreground))
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(letter)
                .into_any_element();
            group_button(index + 1, Some(group.clone()), label, group_models.len(), badge)
        }));

    let mut rows: Vec<AnyElement> = Vec::new();
    let mut last_group: Option<String> = None;
    for (index, model) in visible.iter().enumerate() {
        let group = model_group(model);
        if group_filter.is_none() && last_group.as_ref() != Some(&group) {
            rows.push(
                div()
                    .px(px(10.))
                    .pt(px(if rows.is_empty() { 4. } else { 12. }))
                    .pb(px(4.))
                    .text_size(px(11.))
                    .text_color(color(theme::FAINT))
                    .child(model_source(model))
                    .into_any_element(),
            );
        }
        last_group = Some(group.clone());
        let name = model_display_name(model);
        let same_name = models.iter().any(|other| {
            other.id != model.id && model_group(other) == group && model_display_name(other) == name && is_free_model(other) == is_free_model(model)
        });
        let checked = current.as_ref() == Some(&model_key(model));
        let border = if index == highlighted {
            alpha(theme::ACCENT, 0.6)
        } else if checked {
            alpha(theme::ACCENT, 0.32)
        } else {
            gpui_kit::transparent_black()
        };
        let pane = pane.clone();
        let chosen = model.clone();
        rows.push(
            h_flex()
                .id(("model-row", index))
                .h(px(36.))
                .flex_none()
                .gap(px(10.))
                .px(px(10.))
                .rounded(px(7.))
                .border_1()
                .border_color(border)
                .when(index == highlighted && !checked, |this| this.bg(color(theme::HOVER)))
                .when(checked, |this| this.bg(alpha(theme::ACCENT, 0.12)))
                .cursor_pointer()
                .hover(|style| style.bg(color(theme::HOVER)))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(7.))
                        .text_size(px(13.5))
                        .text_color(color(if checked { theme::ACCENT_TEXT } else { theme::TEXT }))
                        .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(name))
                        .when(is_free_model(model), |this| {
                            this.child(
                                div()
                                    .flex_none()
                                    .px(px(5.))
                                    .rounded(px(4.))
                                    .border_1()
                                    .border_color(alpha(theme::GREEN, 0.35))
                                    .bg(alpha(theme::GREEN, 0.12))
                                    .text_size(px(10.5))
                                    .text_color(color(theme::GREEN))
                                    .child("免费"),
                            )
                        })
                        .when(same_name, |this| {
                            let id = model.id.rsplit('/').next().unwrap_or(&model.id).to_string();
                            this.child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().font_family(mono.clone()).text_size(px(11.)).text_color(color(theme::FAINT)).child(id))
                        }),
                )
                .when(model.context_window > 0, |this| {
                    this.child(
                        div()
                            .flex_none()
                            .px(px(6.))
                            .rounded(px(4.))
                            .border_1()
                            .border_color(color(theme::LINE))
                            .bg(color(theme::RAISED_2))
                            .font_family(mono.clone())
                            .text_size(px(11.))
                            .text_color(color(theme::TEXT_2))
                            .child(format_context_window(model.context_window)),
                    )
                })
                .child(div().w(px(14.)).flex_none().when(checked, |this| this.child(Icon::new(Lucide::Check).size(px(14.)).text_color(color(theme::ACCENT_TEXT)))))
                .on_click(move |_, _, cx| pane.update(cx, |pane, cx| pane.choose_model(chosen.clone(), cx)))
                .into_any_element(),
        );
    }
    if rows.is_empty() {
        rows.push(div().p(px(16.)).text_size(px(13.)).text_color(color(theme::MUTED)).child("没有匹配的模型").into_any_element());
    }

    let efforts = [ThinkingLevel::Off, ThinkingLevel::Low, ThinkingLevel::Medium, ThinkingLevel::High, ThinkingLevel::Xhigh];
    let effort_buttons = efforts.into_iter().map(|level| {
        let selected = level == thinking;
        let session = session.clone();
        div()
            .id(SharedString::from(format!("model-effort-{}", effort_label(level))))
            .h(px(24.))
            .px(px(9.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .text_size(px(12.))
            .text_color(color(if selected { theme::ACCENT_INK } else { theme::TEXT_2 }))
            .when(selected, |this| this.bg(color(theme::ACCENT)))
            .when(!selected, |this| this.hover(|style| style.bg(color(theme::HOVER))))
            .cursor_pointer()
            .child(effort_label(level))
            .on_click(move |_, _, cx| session.update(cx, |session, cx| session.set_thinking(level, cx)))
    });

    let up_pane = pane.clone();
    let down_pane = pane.clone();
    v_flex()
        .w(px(width))
        .on_action(move |_: &MoveUp, _, cx| up_pane.update(cx, |pane, cx| pane.move_model_highlight(-1, cx)))
        .on_action(move |_: &MoveDown, _, cx| down_pane.update(cx, |pane, cx| pane.move_model_highlight(1, cx)))
        .rounded(px(14.))
        .overflow_hidden()
        .bg(color(theme::MENU))
        .border_1()
        .border_color(color(0x3a3a40))
        .shadow(vec![BoxShadow {
            color: theme::alpha(0x000000, 0.45),
            offset: point(px(0.), px(18.)),
            blur_radius: px(40.),
            spread_radius: px(0.),
            inset: false,
        }])
        .child(
            h_flex()
                .gap(px(9.))
                .px(px(16.))
                .pt(px(14.))
                .pb(px(10.))
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(Icon::new(Lucide::Sparkle).size(px(16.)).text_color(color(theme::ACCENT_TEXT)))
                .child("选择模型")
                .child(div().flex_1())
                .child(div().px(px(5.)).rounded(px(4.)).border_1().border_color(color(theme::LINE)).font_family(mono.clone()).text_size(px(10.5)).text_color(color(theme::FAINT)).child("esc")),
        )
        .child(
            h_flex()
                .mx(px(14.))
                .mb(px(12.))
                .h(px(34.))
                .gap(px(8.))
                .px(px(10.))
                .rounded(px(8.))
                .bg(color(theme::FIELD))
                .border_1()
                .border_color(color(theme::LINE))
                .text_size(px(13.))
                .child(Icon::new(Lucide::Search).size(px(14.)).text_color(color(theme::FAINT)))
                .child(div().flex_1().child(Input::new(&search).appearance(false))),
        )
        .child(
            h_flex()
                .h(px(288.))
                .items_start()
                .border_t_1()
                .border_color(color(theme::LINE))
                .child(nav.h_full())
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(
                            h_flex()
                                .flex_none()
                                .px(px(18.))
                                .pt(px(10.))
                                .pb(px(6.))
                                .text_size(px(11.))
                                .text_color(color(theme::FAINT))
                                .child(div().flex_1().child("模型名称"))
                                .child(div().mr(px(24.)).child("上下文")),
                        )
                        .child(
                            v_flex()
                                .id("model-rows")
                                .flex_1()
                                .min_h_0()
                                .px(px(8.))
                                .pb(px(8.))
                                .overflow_y_scroll()
                                .track_scroll(&rows_scroll)
                                .children(rows),
                        ),
                ),
        )
        .child(
            h_flex()
                .gap(px(8.))
                .px(px(14.))
                .py(px(9.))
                .border_t_1()
                .border_color(color(theme::LINE))
                .bg(color(theme::RAISED))
                .text_size(px(12.))
                .text_color(color(theme::MUTED))
                .child(Icon::new(Lucide::Brain).size(px(14.)).text_color(color(theme::ACCENT_TEXT)))
                .child("思考强度")
                .child(h_flex().gap(px(2.)).children(effort_buttons)),
        )
        .into_any_element()
}

fn mode_icon(mode: ApprovalMode) -> Lucide {
    match mode {
        ApprovalMode::Read => Lucide::Lock,
        ApprovalMode::Ask => Lucide::ShieldCheck,
        ApprovalMode::Full => Lucide::Zap,
    }
}

fn mode_color_of(mode: ApprovalMode) -> Hsla {
    match mode {
        ApprovalMode::Read => color(theme::SLATE),
        ApprovalMode::Ask => color(theme::ACCENT_TEXT),
        ApprovalMode::Full => color(theme::ORANGE),
    }
}

fn mode_color(mode: ApprovalMode) -> Hsla {
    mode_color_of(mode)
}

pub fn effort_label(level: ThinkingLevel) -> &'static str {
    match level {
        ThinkingLevel::Off => "关闭",
        ThinkingLevel::Minimal => "最低",
        ThinkingLevel::Low => "低",
        ThinkingLevel::Medium => "中",
        ThinkingLevel::High => "高",
        ThinkingLevel::Xhigh => "极高",
        ThinkingLevel::Max => "最高",
    }
}
