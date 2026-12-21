//! One pane: a strip of tabs, the conversation of the active tab, and the
//! composer. While the agent waits on the user, a panel with the choices
//! takes the composer's place.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::input::{Escape as InputEscape, InlineToken, InlineTokenContext, Input, InputContent, InputEvent, InputState, MoveDown, MoveUp, Position, Textarea, TextareaState};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::message_scroller::MessageScroller;
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::{ActiveTheme as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnimationExt as _, AnyElement, App, AppContext as _, BoxShadow, Bounds, ClipboardItem, Context, DragMoveEvent, Entity, EntityId, EntityInputHandler as _, ExternalPaths, FocusHandle,
    Focusable as _, FontFeatures, FontWeight, Hsla, PathBuilder, Pixels, ScrollHandle, StyleRefinement, canvas, fill, linear_color_stop, linear_gradient, point, size, InteractiveElement as _, IntoElement, KeyBinding, MouseButton, ParentElement as _, Render, SharedString,
    Role, StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, actions, div, px, relative,
};
use agent_core::{AgentCommand, ApprovalChoice, Effort, ItemKind, ModelInfo as Model, PermissionMode, QuestionAnswer, QuestionKind, Stats, TodoStatus, ToolStatus};

use crate::agents::{self, AgentKind};
use crate::assets::MARK;
use crate::attachments;
use crate::host::{AgentFix, AgentHost, AgentStatus};
use crate::mention;
use crate::review::ReviewPanel;
use crate::session::{Pending, Session, Status, Submission, WorkTarget};
use crate::store;
use crate::slash;
use crate::theme::{self, alpha, color};
use crate::timeline;
use crate::widgets::{Trigger, entrance, ghost_button, icon_button, plain_button, primary_button, running_label, running_mark, switch, window_drag_area};
use crate::workspace::Workspace;
use crate::workspace::session_menu::{self, MenuConversation, MenuPlace};

pub(crate) mod group_view;
mod plugin_status;
pub(crate) mod composer_plugins;

const PANE_CONTEXT: &str = "Pane";
// Start at the top left tangent and trace clockwise. Interpolate on the
// current edge, never along the radius of the following corner.
fn trace_countdown(w: f32, h: f32, fraction: f32, mut line: impl FnMut(f32, f32)) {
    let r = 21_f32.min(w * 0.5).min(h * 0.5);
    if r <= 0. || fraction <= 0. { return; }
    let quarter = std::f32::consts::FRAC_PI_2;
    let mut left = fraction.min(1.) * (2. * (w + h - 4. * r) + 4. * quarter * r);
    let mut from = (r, 0.);
    line(from.0, from.1);
    for (i, (end, center)) in [
        ((w - r, 0.), (w - r, r)),
        ((w, h - r), (w - r, h - r)),
        ((r, h), (r, h - r)),
        ((0., r), (r, r)),
    ].into_iter().enumerate() {
        let dx = end.0 - from.0;
        let dy = end.1 - from.1;
        let length = dx.hypot(dy);
        if left <= length && length > 0. {
            line(from.0 + dx * (left / length), from.1 + dy * (left / length));
            return;
        }
        line(end.0, end.1);
        left -= length;
        let sweep = (left / r).min(quarter);
        let segments = (sweep * 10.).ceil() as usize;
        for j in 1..=segments {
            let angle = (i as f32 - 1.) * quarter + sweep * j as f32 / segments as f32;
            from = (center.0 + r * angle.cos(), center.1 + r * angle.sin());
            line(from.0, from.1);
        }
        left -= quarter * r;
        if left <= 0. { return; }
    }
}

fn dock_countdown(fraction: f32) -> impl IntoElement {
    canvas(|_, _, _| (), move |bounds, _, window, _| {
        let mut path = PathBuilder::stroke(px(2.));
        let mut first = true;
        trace_countdown(bounds.size.width.into(), bounds.size.height.into(), fraction, |x, y| {
            let point = bounds.origin + point(px(x), px(y));
            if first { path.move_to(point); first = false; } else { path.line_to(point); }
        });
        if !first && let Ok(path) = path.build() { window.paint_path(path, color(theme::ACCENT)); }
    }).absolute().inset_0()
}

const DOCK_CONTEXT: &str = "DolinaDock";
const MENTION_CONTEXT: &str = "DolinaMention > Input";
pub const TAB_BAR_HEIGHT: f32 = 52.;
const COMPACT_WIDTH: f32 = 360.;
const CHAT_WIDTH: f32 = 760.;
const EMPTY_PLACEHOLDER: &str = "描述任务，@ 引用文件，/ 调用命令";
static STATUS_DIGITS: LazyLock<FontFeatures> = LazyLock::new(|| FontFeatures(Arc::new(vec![("tnum".into(), 1)])));
/// pi keeps this many tokens free and compacts when the context reaches it.
const RESERVE_TOKENS: u64 = 16_384;

actions!(dolina_pane, [StopRun, DockUp, DockDown, DockConfirm, DockPick1, DockPick2, DockPick3, DockPick4, DockPick5, DockPick6, DockPick7, DockPick8, DockPick9, MentionAccept, SuggestionEnter]);

pub fn key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("escape", StopRun, Some(PANE_CONTEXT)),
        KeyBinding::new("up", DockUp, Some(DOCK_CONTEXT)),
        KeyBinding::new("down", DockDown, Some(DOCK_CONTEXT)),
        KeyBinding::new("enter", DockConfirm, Some(DOCK_CONTEXT)),
        KeyBinding::new("1", DockPick1, Some(DOCK_CONTEXT)),
        KeyBinding::new("2", DockPick2, Some(DOCK_CONTEXT)),
        KeyBinding::new("3", DockPick3, Some(DOCK_CONTEXT)),
        KeyBinding::new("4", DockPick4, Some(DOCK_CONTEXT)),
        KeyBinding::new("5", DockPick5, Some(DOCK_CONTEXT)),
        KeyBinding::new("6", DockPick6, Some(DOCK_CONTEXT)),
        KeyBinding::new("7", DockPick7, Some(DOCK_CONTEXT)),
        KeyBinding::new("8", DockPick8, Some(DOCK_CONTEXT)),
        KeyBinding::new("9", DockPick9, Some(DOCK_CONTEXT)),
        KeyBinding::new("enter", SuggestionEnter, Some(MENTION_CONTEXT)),
        KeyBinding::new("tab", MentionAccept, Some(MENTION_CONTEXT)),
    ].into_iter().chain(crate::extensions::settings::group_extension_keys()).collect()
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
    owner: Option<gpui_kit::EntityId>,
    item_id: Option<u64>,
    /// The MCP write request Dolina itself is asking about.
    extension: Option<u64>,
    selected: Option<usize>,
    leaving: Option<Instant>,
    /// The "tell it to do something else" field is open.
    saying: bool,
    original_command: String,
    /// When the panel appeared, for its entrance.
    shown: Option<Instant>,
}

struct MentionMenu {
    query: String,
    results: Vec<mention::File>,
    /// Group members matching the query, listed before the files.
    members: Vec<crate::group::Who>,
    /// 交给智能体 rows, between the members and the knowledge bases.
    crew: Vec<crate::workspace::CrewHit>,
    knowledge: Vec<crate::extensions::Base>,
    selected: usize,
}

impl MentionMenu {
    fn len(&self) -> usize { self.before() + self.results.len() }
    /// Rows above the files.
    fn before(&self) -> usize { self.members.len() + self.crew.len() + self.knowledge.len() }
    /// Files shown under the rows above; fewer when agents are offered too.
    fn files(&self, files: Vec<mention::File>) -> Vec<mention::File> {
        if self.crew.is_empty() { files } else { files.into_iter().take(5).collect() }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct SlashScope {
    session: EntityId,
    agent: AgentKind,
    cwd: PathBuf,
}

struct SlashMenu {
    scope: SlashScope,
    results: Vec<AgentCommand>,
    query: String,
    selected: Option<usize>,
    shown: Instant,
    changed: Option<Instant>,
    from: Option<f32>,
    scroll: ScrollHandle,
    pointer: Option<gpui_kit::Point<Pixels>>,
}

impl SlashMenu {
    fn select(&mut self, index: usize, scroll: bool) {
        if self.selected == Some(index) { return; }
        self.from = self.position(self.progress());
        self.selected = Some(index);
        self.changed = Some(Instant::now());
        if scroll { self.scroll.scroll_to_item(index + 1); }
    }

    fn position(&self, progress: f32) -> Option<f32> {
        let index = self.selected? as f32;
        let from = self.from.unwrap_or(index);
        Some(from + (index - from) * progress)
    }

    fn progress(&self) -> f32 {
        self.changed.map_or(1., |time| 1. - (1. - (time.elapsed().as_secs_f32() / 0.24).min(1.)).powi(4))
    }
}

fn slash_query(text: &str, cursor: usize) -> Option<&str> {
    let query = text.get(..cursor)?.strip_prefix('/')?;
    (!query.contains(|ch: char| ch.is_whitespace() || ch == '/')).then_some(query)
}

fn slash_hits(commands: &[AgentCommand], query: &str) -> Vec<AgentCommand> {
    let query = query.to_lowercase();
    let mut hits: Vec<_> = commands.iter().filter(|command| command.name.to_lowercase().contains(&query)).cloned().collect();
    hits.sort_by_key(|command| !command.name.to_lowercase().starts_with(&query));
    hits
}

fn insert_slash(content: &InputContent, cursor: usize, command: &AgentCommand, owner: Option<&str>) -> Option<InputContent> {
    slash_query(content.text(), cursor)?;
    let suffix = &content.text()[cursor..];
    let rest = suffix.trim_start_matches(|ch: char| !ch.is_whitespace()).trim_start();
    let prefix = format!("/{} ", command.name);
    let rest_start = content.text().len() - rest.len();
    let mut result = InputContent::new(format!("{prefix}{rest}"));
    for span in content.tokens().iter().filter(|span| span.range().start >= rest_start) {
        let start = prefix.len() + span.range().start - rest_start;
        let end = prefix.len() + span.range().end - rest_start;
        result = result.with_token(start..end, span.token().clone()).ok()?;
    }
    Some(slash::annotate_owned(result, command, prefix.len() - 1, owner))
}

/// Paint only the compact label; the editor still copies and submits the
/// token's underlying path, and keeps it whole during ordinary text edits.
fn file_reference_label(context: &InlineTokenContext) -> gpui_kit::Div {
    let token = context.token();
    let title = token.label().as_ref();
    let file = Path::new(token.id().as_ref()).file_name().and_then(|part| part.to_str());
    let (name, source) = file.and_then(|name| title.strip_prefix(name).map(|source| (name, source)))
        .unwrap_or((title, ""));
    let focus = context.is_selected();
    let dark = theme::is_dark();
    h_flex()
        .h(context.line_height())
        .max_w(context.available_width())
        .min_w_0()
        .pr(px(4.))
        .child(h_flex()
            .min_w_0()
            .h((context.line_height() - px(3.)).max(px(16.)))
            .rounded(px(5.))
            .border_1()
            .border_color(alpha(theme::FILE_REF_BORDER, if focus { 1. } else if dark { 0.18 } else { 1. }))
            .bg(alpha(theme::FILE_REF_FILL, if dark { if focus { 0.34 } else { 0.16 } } else { 1. }))
            .px(px(3.))
            .text_size(px(14.5))
            .text_color(color(theme::FILE_REF_INK))
            .child(div().flex_none().mr(px(4.)).child("▤"))
            .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(name.to_owned()))
            .when(!source.is_empty(), |label| label.child(div().ml(px(3.)).min_w_0().max_w(relative(0.50))
                .overflow_hidden().whitespace_nowrap().text_ellipsis()
                .text_color(color(theme::FILE_REF_SOURCE)).child(source.trim_start().to_owned()))))
}

struct ClaudePromptCheck {
    session: Entity<Session>,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    plugin: String,
    detail: String,
    started: Instant,
}

impl Drop for ClaudePromptCheck {
    fn drop(&mut self) {
        self.cancel.store(true, std::sync::atomic::Ordering::Release);
    }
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
    /// Where the "…" button was drawn, so its menu opens below it.
    more_button: Rc<Cell<Bounds<Pixels>>>,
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
    compact_popover: Option<WeakEntity<PopoverState>>,
    model_search: Entity<InputState>,
    swap_agent:Option<AgentKind>,
    model_picker_open: bool,
    model_picker_effort: Option<Effort>,
    /// The group shown in the model picker, or every group when `None`.
    model_group_filter: Option<String>,
    /// The picker row that ↑↓ move and Enter picks, as (provider, id).
    model_highlight: Option<(String, String)>,
    model_rows_scroll: PickerScroll,
    mention: Option<MentionMenu>,
    knowledge_query: bool,
    claude_check: Option<ClaudePromptCheck>,
    claude_blocked: Option<(gpui_kit::EntityId, String, String)>,
    slash: Option<SlashMenu>,
    composer_bounds: ScrollHandle,
    slash_token_shown: Option<Instant>,
    slash_token_hover: bool,
    plan_focus: FocusHandle,
    gate_recheck: Option<EntityId>,
    mention_roots: Vec<PathBuf>,
    mention_files: Vec<mention::File>,
    mention_scan: Option<u64>,
    mention_version: u64,
    mention_indexed_at: Option<Instant>,
    drop_zone: Option<DropZone>,
    group_ui: group_view::GroupUi,
    plugin_status: plugin_status::State,
    composer_picker: Option<composer_plugins::Picker>,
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
            cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 5).submit_on_enter(true).placeholder("告诉 Dolina 换个做法，可以留空"));
        let dock_field = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 10).submit_on_enter(true));
        let compact_input = cx.new(|cx| InputState::new(window, cx).placeholder("重点保留什么？可以留空"));
        let model_search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索模型、分组或 ID…"));

        let (group_ui, group_subscriptions) = group_view::GroupUi::new(window, cx);
        let mut subscriptions = vec![
            cx.subscribe_in(&composer, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { secondary, shift: false } => {
                    if *secondary || !this.pick_suggestion(None, window, cx) {
                        let action = this.active_session().map_or(Submission::Send, |session| {
                            let session = session.read(cx);
                            if !session.occupies_slot() { Submission::Send }
                            else if !*secondary { Submission::FollowUp }
                            else if session.descriptor().capabilities.steer { Submission::Steer }
                            else { Submission::FollowUp }
                        });
                        this.submit(action, window, cx);
                    }
                }
                InputEvent::PressEnter { shift: true, .. } => {}
                InputEvent::Change => this.update_suggestions(window, cx),
                InputEvent::Blur => { this.mention = None; this.slash = None; cx.notify(); }
                InputEvent::Focus => {
                    this.request_focus(window, cx);
                    this.update_suggestions(window, cx);
                }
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
            cx.subscribe_in(&dock_field, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.dock_submit_text(window, cx),
                InputEvent::Focus => { this.dock.selected = None; cx.notify(); }
                InputEvent::Blur | InputEvent::Change => cx.notify(),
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
            cx.on_focus_lost(window, |this, window, cx| {
                if this.focused && this.active_session().is_some_and(|session| {
                    session.read(cx).group.as_ref().is_some_and(|group| group.side.is_some())
                }) {
                    this.composer.update(cx, |composer, cx| composer.focus(window, cx));
                }
            }),
        ];
        subscriptions.extend(group_subscriptions);

        let mut pane = Pane {
            workspace,
            review,
            tabs: Vec::new(),
            tab_added: HashMap::new(),
            active: 0,
            composer,
            placeholder: EMPTY_PLACEHOLDER,
            focused: false,
            more_button: Rc::default(),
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
            compact_popover: None,
            model_search,
            swap_agent:None,
            model_picker_open: false,
            model_picker_effort: None,
            model_group_filter: None,
            model_highlight: None,
            model_rows_scroll: PickerScroll::default(),
            mention: None,
            knowledge_query: false,
            claude_check: None,
            claude_blocked: None,
            slash: None,
            composer_bounds: ScrollHandle::new(),
            slash_token_shown: None,
            slash_token_hover: false,
            plan_focus: cx.focus_handle(),
            gate_recheck: None,
            mention_roots: Vec::new(),
            mention_files: Vec::new(),
            mention_scan: None,
            mention_version: 0,
            mention_indexed_at: None,
            drop_zone: None,
            group_ui,
            plugin_status: plugin_status::State::default(),
            composer_picker: None,
            _session_observer: None,
            _subscriptions: subscriptions,
        };
        pane.insert_tab(0, session, window, cx);
        pane
    }

    #[cfg(all(test, feature = "ui-test"))]
    pub fn draft_text_for_test(&self, cx: &App) -> String { self.composer.read(cx).value().to_string() }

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
            session.can_pick_agent() && session.items.is_empty() && !session.loading && !matches!(session.work_target, WorkTarget::Creating | WorkTarget::Linked(_))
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

    pub(crate) fn save_draft(&mut self, cx: &mut Context<Self>) {
        if self._session_observer.is_none() {
            return;
        }
        if let Some(session) = self.tabs.get(self.active).cloned() {
            let draft = self.composer.read(cx).content();
            session.update(cx, |session, _| session.draft = draft);
        }
    }

    fn show(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.composer_picker = None;
        if self.model_picker_open {
            self.set_model_picker_open(false, window, cx);
        }
        if self.claude_check.as_ref().is_some_and(|check| self.tabs.get(index) != Some(&check.session)) {
            self.claude_check = None;
        }
        self.active = index;
        self.mention = None;
        self.slash = None;
        self.slash_token_shown = None;
        self.slash_token_hover = false;
        self.gate_recheck = None;
        let session = self.tabs[index].clone();
        let draft = session.update(cx, |session, cx| {
            session.unread = false;
            session.refresh_branch(cx);
            session.draft.clone()
        });
        self.composer.update(cx, |composer, cx| composer.set_value(draft, window, cx));
        self._session_observer = Some(cx.observe_in(&session, window, |this, session, window, cx| {
            this.sync_dock(window, cx);
            let host = cx.global::<AgentHost>();
            let rechecked = this.gate_recheck == Some(session.entity_id()) && !host.checking;
            let focus_after_check = rechecked && this.focused && host.usable(session.read(cx).agent);
            if rechecked { this.gate_recheck = None; }
            if focus_after_check || (this.plan_focus.is_focused(window) && !session.read(cx).is_running()) {
                window.focus(&this.composer.read(cx).focus_handle(cx), cx);
            }
            cx.notify();
        }));
        self.dock = Dock::default();
        self.compact_open = false;
        self.swap_agent=None;
        self.model_picker_open = false;
        self.sync_dock(window, cx);
        if self.focused {
            self.focus_input(window, cx);
        }
        cx.notify();
    }

    /// Put keyboard focus where the user types next: the panel when the agent waits, the composer otherwise.
    pub fn focus_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let waiting = self.active_session().is_some_and(|session| session.read(cx).status() == Status::NeedsApproval);
        if !waiting {
            self.composer.update(cx, |composer, cx| composer.focus(window, cx));
        } else if self.dock.saying {
            self.dock_reason.update(cx, |reason, cx| reason.focus(window, cx));
        } else {
            window.focus(&self.dock_focus, cx);
        }
    }

    pub(crate) fn select_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |composer, cx| {
            let length = composer.value().len();
            composer.set_selected_range(0..length, cx);
            composer.focus(window, cx);
        });
    }

    // -----------------------------------------------------------------------
    // Composer
    // -----------------------------------------------------------------------

    fn update_mention(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let composer = self.composer.read(cx);
        let value = composer.value();
        let range = (!composer.is_composing() && composer.focus_handle(cx).contains_focused(window, cx))
            .then(|| mention::range(&value, composer.cursor())).flatten();
        let Some(range) = range else {
            self.mention = None;
            cx.notify();
            return;
        };
        let roots = self.active_session().and_then(|s| self.workspace.upgrade()
            .map(|w| {
                let state = s.read(cx);
                if crate::git::worktree::managed(&state.cwd) {
                    std::iter::once(state.cwd.clone()).chain(state.extra_dirs.iter().cloned()).collect()
                } else { w.read(cx).mention_roots(state.project()) }
            })).unwrap_or_default();
        let same_roots = self.mention_roots == roots;
        if !same_roots {
            self.mention_roots = roots.clone();
            self.mention_files.clear();
            self.mention_scan = None;
            self.mention_indexed_at = None;
        }
        let query = value[range.start + 1..range.end].to_string();
        let members = self.active_session().map(|session| group_view::member_hits(session, &query, cx)).unwrap_or_default();
        let knowledge = self.active_session().map(|session| {
            let state = session.read(cx);
            if state.group.is_some() { return vec![]; }
            crate::plugins::input_context::mentions(
                &crate::extensions::root(), state.project(), &query, &state.extension_overrides,
            )
        }).unwrap_or_default();
        let crew = self.active_session().and_then(|session| self.workspace.upgrade()
            .map(|workspace| workspace.read(cx).crew_mention_hits(session, &query, cx))).unwrap_or_default();
        let mut menu = MentionMenu { results: vec![], members, crew, knowledge, query, selected: 0 };
        menu.results = menu.files(mention::find(&self.mention_files, &menu.query));
        self.mention = Some(menu);
        if !roots.is_empty() && self.mention_scan.is_none()
            && self.mention_indexed_at.is_none_or(|at| at.elapsed() > Duration::from_secs(15))
        {
            self.mention_version += 1;
            let version = self.mention_version;
            self.mention_scan = Some(version);
            cx.spawn_in(window, async move |this, cx| {
                let files = cx.background_spawn(async move { mention::index(&roots) }).await;
                this.update_in(cx, |this, _, cx| {
                    if this.mention_scan == Some(version) {
                        this.mention_scan = None;
                        this.mention_indexed_at = Some(Instant::now());
                        this.mention_files = files;
                        if let Some(menu) = &mut this.mention {
                            let people = menu.before();
                            let selected = menu.selected.checked_sub(people).and_then(|index| menu.results.get(index));
                            let results = menu.files(mention::find(&this.mention_files, &menu.query));
                            if menu.selected >= people {
                                menu.selected = selected.and_then(|s| results.iter().position(|f| f.root == s.root && f.relative == s.relative))
                                    .map_or(0, |index| index + people);
                            }
                            menu.results = results;
                        }
                        cx.notify();
                    }
                }).ok();
            }).detach();
        }
        cx.notify();
    }

    fn update_suggestions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.composer.read(cx);
        let text = input.value();
        let has_token = input.tokens().iter().any(|span| slash::token_name(span.token()).is_some());
        let is_composing = input.is_composing();
        let query = (!has_token && !is_composing && input.focus_handle(cx).is_focused(window))
            .then(|| slash_query(&text, input.cursor())).flatten();
        let session = self.active_session().cloned();
        let scope = session.as_ref().map(|session| SlashScope {
            session: session.entity_id(),
            agent: session.read(cx).agent,
            cwd: session.read(cx).cwd.clone(),
        });
        if self.slash.as_ref().is_some_and(|menu| Some(&menu.scope) != scope.as_ref()) {
            self.slash = None;
        }
        let opens_project_menu = query.is_some() && self.slash.is_none()
            && scope.as_ref().is_some_and(|scope| scope.agent.adapter().has_project_commands());
        let probe = scope.as_ref().filter(|_| opens_project_menu)
            .and_then(|scope| cx.global::<AgentHost>().get(scope.agent).binary.clone());
        if opens_project_menu && let Some(session) = &session {
            session.update(cx, |state, _| state.project_commands = None);
        }
        let managed = session.as_ref().filter(|_| query.is_some() || text.starts_with('/'))
            .map_or_else(Vec::new, |session| slash::managed(session.read(cx)));
        let native = session.as_ref().map_or(&[][..], |session| slash::suggestion_commands(session.read(cx), cx));
        let combined = (!managed.is_empty()).then(|| native.iter().cloned().chain(
            managed.into_iter().filter(|item| !native.iter().any(|other| other.name == item.name))
        ).collect::<Vec<_>>());
        let commands = combined.as_deref().unwrap_or(native);
        if !is_composing && !has_token
            && let Some((command, end)) = slash::leading(&text, commands)
            && text.as_bytes().get(end) == Some(&b' ')
        {
            let owner = session.as_ref().and_then(|session| slash::plugin_owner(session.read(cx), &command.name, cx));
            let annotated = slash::annotate_owned(self.composer.read(cx).content(), command, end, owner.as_deref());
            self.slash = None;
            if self.composer.update(cx, |input, cx| input.set_tokens(annotated, cx)).is_ok() {
                self.slash_token_shown = Some(Instant::now());
            }
            self.update_mention(window, cx);
            return;
        }
        if let Some((query, scope)) = query.zip(scope)
            && (!commands.is_empty() || probe.is_some() || self.slash.is_some())
        {
            let results = slash_hits(commands, query);
            match &mut self.slash {
                Some(menu) if menu.query != query || menu.results != results => {
                    menu.query = query.to_owned();
                    menu.results = results;
                    menu.selected = None;
                    menu.changed = None;
                    menu.from = None;
                    menu.scroll = ScrollHandle::new();
                }
                Some(_) => {}
                None => self.slash = Some(SlashMenu { scope, results, query: query.to_owned(), selected: None, shown: Instant::now(),
                    changed: None, from: None, scroll: ScrollHandle::new(), pointer: None }),
            }
        } else {
            self.slash = None;
        }
        if self.slash.is_some() {
            self.mention = None;
            if let Some((menu, (session, binary))) = self.slash.as_ref().zip(session.zip(probe)) {
                self.probe_project_commands(session, menu.scope.clone(), binary, menu.shown, window, cx);
            }
            cx.notify();
        } else {
            self.update_mention(window, cx);
        }
    }

    fn probe_project_commands(&self, session: Entity<Session>, scope: SlashScope, binary: PathBuf, menu_opened: Instant, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |pane, cx| {
            let lookup_dir = scope.cwd.clone();
            let agent = scope.agent;
            let commands = cx.background_spawn(async move { agent.adapter().project_commands(&binary, &lookup_dir) }).await;
            let commands = match commands {
                Some(Ok(commands)) => commands,
                Some(Err(error)) => { log::debug!("{} command discovery failed: {error}", agent.setup().name); return; }
                None => return,
            };
            pane.update_in(cx, |pane, window, cx| {
                if pane.active_session() != Some(&session)
                    || pane.slash.as_ref().is_none_or(|menu| menu.shown != menu_opened)
                    || session.read(cx).agent != agent || session.read(cx).cwd != scope.cwd
                {
                    return;
                }
                session.update(cx, |session, _| session.project_commands = Some((scope.cwd, commands)));
                pane.update_suggestions(window, cx);
            }).ok();
        }).detach();
    }

    fn pick_suggestion(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(menu) = &self.slash else { return self.pick_mention(index, window, cx); };
        let Some(command) = index.or(menu.selected).and_then(|index| menu.results.get(index)) else { return true; };
        let composer = self.composer.read(cx);
        if composer.is_composing() { return false; }
        let owner = self.active_session().and_then(|session| slash::plugin_owner(session.read(cx), &command.name, cx));
        let Some(content) = insert_slash(&composer.content(), composer.cursor(), command, owner.as_deref()) else { return true; };
        let column = format!("/{} ", command.name).encode_utf16().count() as u32;
        self.slash = None;
        self.slash_token_shown = Some(Instant::now());
        self.composer.update(cx, |input, cx| {
            input.set_value(content, window, cx);
            input.set_cursor_position(Position::new(0, column), window, cx);
            input.focus(window, cx);
        });
        cx.notify();
        true
    }

    fn pick_mention(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(menu) = &self.mention else { return false; };
        let index = index.unwrap_or(menu.selected);
        if let Some(who) = menu.members.get(index).cloned() {
            return self.pick_member(who, window, cx);
        }
        if let Some(hit) = menu.crew.get(index - menu.members.len()).cloned() {
            return self.pick_crew(hit, window, cx);
        }
        let index = index - menu.members.len() - menu.crew.len();
        let composer = self.composer.read(cx);
        let text = composer.value();
        let cursor = composer.cursor();
        if composer.is_composing() { return false; }
        let Some(range) = mention::range(&text, cursor) else { return false; };
        if text[range.start + 1..range.end] != menu.query { return false; }
        let Some(session) = self.active_session() else { return false; };
        let token = if let Some(base) = menu.knowledge.get(index) {
            InlineToken::new(format!("dolina:knowledge:{}", base.id), format!("@kb:{} ", base.id))
                .with_label(base.name.clone())
        } else {
            let Some(file) = menu.results.get(index - menu.knowledge.len()) else { return false; };
            file.token(&session.read(cx).cwd, self.mention_roots.first().map(PathBuf::as_path), &self.mention_files)
        };
        let inserted = self.composer.update(cx, |composer, cx| composer.replace_range_with_token(range, token, window, cx));
        if let Err(error) = inserted {
            log::warn!("cannot insert file reference: {error}");
            window.push_notification("无法插入这个文件引用", cx);
            // Don't turn a rejected selection into sending the partial query.
            return true;
        }
        self.mention = None;
        cx.notify();
        true
    }

    /// `@` an agent: drop the query and put the agent on the draft as a delegation.
    fn pick_crew(&mut self, hit: crate::workspace::CrewHit, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(session) = self.active_session().cloned() else { return false; };
        let composer = self.composer.read(cx);
        let text = composer.value().to_string();
        let Some(range) = mention::range(&text, composer.cursor()) else { return false; };
        let start = text[..range.start].encode_utf16().count();
        let end = start + text[range].encode_utf16().count();
        self.composer.update(cx, |composer, cx| composer.replace_text_in_range(Some(start..end), "", window, cx));
        self.mention = None;
        let workspace = self.workspace.clone();
        // The workspace focuses this pane's input after attaching, so leave this update first.
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| workspace.crew_mention_pick(&session, hit.role, window, cx)).ok();
        });
        cx.notify();
        true
    }

    /// `@` a group member: drop the query and open that member beside the thread.
    fn pick_member(&mut self, who: crate::group::Who, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(session) = self.active_session().cloned() else { return false; };
        let composer = self.composer.read(cx);
        let text = composer.value().to_string();
        let Some(range) = mention::range(&text, composer.cursor()) else { return false; };
        let start = text[..range.start].encode_utf16().count();
        let end = start + text[range].encode_utf16().count();
        self.composer.update(cx, |composer, cx| composer.replace_text_in_range(Some(start..end), "", window, cx));
        self.mention = None;
        self.open_member(&session, who.key(), None, true, window, cx);
        true
    }

    fn move_mention(&mut self, direction: isize, cx: &mut Context<Self>) {
        if self.composer.read(cx).is_composing() {
            cx.propagate();
            return;
        }
        if let Some(menu) = &mut self.slash && !menu.results.is_empty() {
            let len = menu.results.len();
            menu.select(menu.selected.map_or(if direction > 0 { 0 } else { len - 1 }, |ix| (ix as isize + direction).rem_euclid(len as isize) as usize), true);
            cx.notify();
            cx.stop_propagation();
        } else if let Some(menu) = &mut self.mention
            && menu.len() > 0
        {
            menu.selected = (menu.selected as isize + direction).rem_euclid(menu.len() as isize) as usize;
            cx.notify();
            cx.stop_propagation();
        } else {
            cx.propagate();
        }
    }

    /// Only the checkout is special. Resume the ordinary composer path so models,
    /// tools, permissions, queued prompts and change tracking behave identically.
    fn prepare_worktree(&mut self, session: Entity<Session>, text: String, action: Submission,
        window: &mut Window, cx: &mut Context<Self>,
    ) {
        let state = session.read(cx);
        if !state.can_pick_agent() || state.loading { return; }
        let Some(branch) = state.branch.clone() else {
            window.push_notification("当前分支不可用，草稿已保留。", cx);
            return;
        };
        let source = state.cwd.clone();
        session.update(cx, |state, cx| { state.work_target = WorkTarget::Creating; cx.notify(); });
        cx.spawn_in(window, async move |pane, cx| {
            let result = cx.background_spawn(async move { crate::git::worktree::create(&source, &branch) }).await;
            // Never send a replacement draft or leave a checkout behind if
            // the originating tab was closed/moved during a large checkout.
            let mut pending = Some(result);
            let _ = pane.update_in(cx, |pane, window, cx| {
                if pane.active_session() != Some(&session) || pane.composer.read(cx).value().trim() != text {
                    return;
                }
                let ready = session.update(cx, |state, cx| {
                    if state.work_target != WorkTarget::Creating { return false; }
                    cx.notify();
                    match pending.take().unwrap() {
                        Ok(tree) => {
                            state.cwd = tree.cwd.clone();
                            state.branch = Some(tree.branch.clone());
                            state.work_target = WorkTarget::Linked(Box::new(tree));
                            true
                        }
                        Err(error) => {
                            state.work_target = WorkTarget::New;
                            state.refresh_branch(cx);
                            window.push_notification(format!("创建 Worktree 失败，草稿已保留。{error}"), cx);
                            false
                        }
                    }
                });
                if ready { pane.submit(action, window, cx); }
            });
            if let Some(result) = pending {
                let _ = session.update(cx, |state, cx| {
                    if state.work_target == WorkTarget::Creating {
                        state.work_target = WorkTarget::New;
                        cx.notify();
                    }
                });
                if let Ok(tree) = result {
                    cx.background_spawn(async move { tree.discard_unused() }).await;
                }
            }
        }).detach();
    }

    fn submit(&mut self, action: Submission, window: &mut Window, cx: &mut Context<Self>) {
        if self.knowledge_query || self.claude_check.is_some() { return; }
        let text = self.composer.read(cx).value().trim().to_string();
        let Some(session) = self.active_session().cloned() else {
            return;
        };
        if session.read(cx).composer_job.is_some() { return; }
        let content = self.composer.read(cx).content();
        if let Some((owner, alias)) = content.tokens().iter().find(|span| span.range().start == 0)
            .and_then(|span| slash::plugin_token(span.token()))
            && slash::plugin_owner(session.read(cx), alias, cx).as_deref() != Some(owner)
        {
            window.push_notification(format!("插件命令 /{alias} 已不可用，草稿已保留"), cx);
            return;
        }
        if session.read(cx).draft_attachments.is_empty() && (text.is_empty()
            || content.tokens().first().is_some_and(|span| span.range().start == 0
                && content.text()[span.range().end..].trim().is_empty()
                && slash::plugin_token(span.token()).is_some_and(|(owner, alias)|
                    crate::extensions::plugin_task::reference(owner, alias).is_some()))) {
            return;
        }
        let state=session.read(cx);
        let host=cx.global::<AgentHost>();
        if state.group.is_none() && !state.has_history() && host.usable(state.agent) &&
            state.model(cx).is_none_or(|m|host.catalog.why(state.agent,&m).is_some()) {
            self.set_model_picker_open(true,window,cx);return;
        }
        match session.read(cx).work_target {
            WorkTarget::Creating => return,
            WorkTarget::New => {
                self.prepare_worktree(session, text, action, window, cx);
                return;
            }
            WorkTarget::Direct | WorkTarget::Linked(_) => {}
        }
        if let Err(error) = crate::git::worktree::validate(&session.read(cx).cwd) {
            window.push_notification(error, cx);
            return;
        }
        if let Some(workspace) = self.workspace.upgrade() && crate::workspace::crew_chip(&self.workspace, &session, cx).is_some() {
            workspace.update(cx, |workspace, cx| workspace.crew_review(session.clone(), text.clone(), window, cx));
            return;
        }
        let key = session.read(cx).project().to_path_buf();
        let (project, queue) = self.workspace.upgrade().map_or_else(|| (key.clone(), false), |workspace| {
            let workspace = workspace.read(cx);
            (workspace.project_key(&key), workspace.should_schedule(&session, cx))
        });
        if session.read(cx).group.is_none()
            && let Some(provider) = crate::plugins::input_context::for_text(&text)
        {
            if !provider.available(&crate::extensions::root()) {
                window.push_notification(format!("{}插件已关闭，草稿已保留", provider.name), cx);
                return;
            }
            let query = text.clone();
            let project_dir = project.clone();
            let selected = session.read(cx).extension_overrides.clone();
            let lookup = selected.clone();
            self.knowledge_query = true;
            cx.notify();
            cx.spawn_in(window, async move |owner, cx| {
                let (result, revision) = cx.background_spawn(async move {
                    let root = crate::extensions::root();
                    let revision = crate::extensions::Library::load(&root).ok().map(|state| state.revision);
                    (provider.lookup(&root, &project_dir, &query, &lookup), revision)
                }).await;
                let _ = owner.update_in(cx, |pane, window, cx| {
                    pane.knowledge_query = false;
                    cx.notify();
                    let live = crate::extensions::Library::load(&crate::extensions::root()).ok().map(|state| state.revision);
                    if pane.active_session() != Some(&session) || pane.composer.read(cx).value().trim() != text
                        || session.read(cx).extension_overrides != selected || live != revision
                        || !provider.available(&crate::extensions::root()) {
                        window.push_notification("草稿或知识库设置已改变，请重新发送", cx);
                        return;
                    }
                    match result {
                        Ok(hits) if !hits.is_empty() => pane.dispatch_prompt(session, text, action, project, queue, hits, window, cx),
                        Ok(_) => window.push_notification("引用的知识库未找到相关片段，草稿已保留", cx),
                        Err(error) => window.push_notification(error, cx),
                    }
                });
            }).detach();
            return;
        }
        if session.read(cx).revising_message() { return; }
        self.dispatch_prompt(session, text, action, project, queue, vec![], window, cx);
    }

    /// A delegation took the draft: clear what was typed.
    pub(crate) fn crew_sent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |composer, cx| composer.set_value("", window, cx));
        self.focus_input(window, cx);
        cx.notify();
    }

    fn dispatch_prompt(&mut self, session: Entity<Session>, text: String, action: Submission, project: PathBuf, queue: bool,
        hits: Vec<crate::extensions::knowledge::Hit>, window: &mut Window, cx: &mut Context<Self>,
    ) {
        self.claude_blocked = None;
        if self.start_claude_check(&session, &text, action, &project, queue, &hits, window, cx) { return; }
        if !session.update(cx, |state, cx| state.submit_with_context(text, action, project, queue, hits, cx)) { return; }
        self.composer.update(cx, |composer, cx| composer.set_value("", window, cx));
        self.with_workspace(window, cx, move |workspace, _, cx| workspace.session_started(session, cx));
    }

    fn start_claude_check(
        &mut self, session: &Entity<Session>, draft: &str, action: Submission, project: &std::path::Path,
        queue: bool, hits: &[crate::extensions::knowledge::Hit], window: &mut Window, cx: &mut Context<Self>,
    ) -> bool {
        use crate::extensions::{self, claude_commands, claude_plugin};
        use serde_json::json;
        use std::sync::atomic::Ordering;

        let state = session.read(cx);
        if state.group.is_some() || state.link.is_some() || state.automation_id().is_some()
            || !cx.global::<AgentHost>().usable(state.agent) { return false; }
        let root = extensions::root();
        let project = extensions::canonical(project);
        let Ok(library) = extensions::Library::load(&root) else { return false; };
        let grants = &state.extension_overrides.plugin_on;
        let starting = !state.has_agent_process();
        let plugins = claude_plugin::prompt_hooks(&library, &project, grants, starting);
        let command = draft.strip_prefix('/').and_then(|slash| {
            let end = slash.find(char::is_whitespace).unwrap_or(slash.len());
            let alias = &slash[..end];
            if slash::native(state, alias, cx) { return None; }
            claude_commands::lookup(&library, &project, grants, alias).ok().flatten()
                .filter(|(_, command)| !command.inline.is_empty())
                .map(|(plugin, command)| (plugin.clone(), command.clone(), alias.to_owned()))
        });
        if plugins.is_empty() && command.is_none() { return false; }
        if action == Submission::Steer && !state.can_steer() { return false; }
        let supports = attachments::supports_images(state.agent, state.model(cx).as_ref());
        if state.draft_attachments.iter().any(|file| file.blocked(supports)) { return true; }
        let (prompt, images) = match attachments::prepare(draft, &state.draft_attachments) {
            Ok(prepared) => prepared,
            Err(error) => { window.push_notification(format!("无法发送附件：{error}"), cx); return true; }
        };
        let expanded = if command.is_none() {
            match slash::expand_managed(&prompt, &project, state, cx) {
                Ok(text) => text,
                Err(error) => { window.push_notification(error, cx); return true; }
            }
        } else { prompt };
        let cwd = state.cwd.clone();
        if !cwd.exists() && crate::store::is_chat_dir(&cwd) && let Err(error) = std::fs::create_dir_all(&cwd) {
            window.push_notification(format!("无法创建聊天目录：{error}"), cx);
            return true;
        }
        let cwd = if cwd.is_dir() || crate::git::worktree::managed(&cwd) { cwd } else { project.clone() };
        let conversation = state.hook_conversation(project.clone());
        let mode = state.mode();
        let permission = match mode {
            PermissionMode::ReadOnly | PermissionMode::Plan => "plan",
            PermissionMode::Ask => "default",
            PermissionMode::AcceptEdits => "acceptEdits",
            PermissionMode::Auto => "auto",
            PermissionMode::Bypass => "bypassPermissions",
        };
        let agent = state.agent;
        let attachments = state.draft_attachments.clone();
        let session_id = conversation.id.clone().unwrap_or_else(|| format!("{:?}", session.entity_id()));
        let draft = draft.to_owned();
        let session = session.clone();
        let hits = hits.to_vec();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let check_id = cancel.clone();
        let (plugin, detail) = if let Some((plugin, _, alias)) = &command {
            (plugin.name.clone(), format!("发送前运行的命令 · /{alias}"))
        } else {
            let plugin = &plugins[0];
            let hook = plugin.claude.hooks.iter().find(|hook| hook.event == "UserPromptSubmit")
                .or_else(|| plugin.claude.hooks.iter().find(|hook| hook.event == "SessionStart")).expect("active hook");
            (plugin.name.clone(), format!("{}钩子 · {}", hook.label(), hook.command))
        };
        self.claude_check = Some(ClaudePromptCheck { session: session.clone(), cancel: cancel.clone(), plugin, detail, started: Instant::now() });
        cx.notify();
        let revision = library.revision;
        let selected = conversation.overrides.clone();
        cx.spawn_in(window, async move |owner, cx| {
            let sent_from = project.clone();
            let result = cx.background_spawn(async move {
                let text = if let Some((plugin, command, alias)) = command {
                    let args = &expanded[alias.len() + 1..];
                    let mut output = Vec::new();
                    for script in &command.inline {
                        if cancel.load(Ordering::Acquire) { return Err("已取消".to_owned()); }
                        output.push(match claude_plugin::run_command(&root, &cwd, &plugin, script, None, 10, &cancel) {
                            Ok((0, stdout, _)) => stdout,
                            Ok((code, stdout, stderr)) => format!("[退出码 {code}]\n{stdout}{stderr}"),
                            Err(error) => format!("[{error}]"),
                        });
                    }
                    claude_commands::expand_with_output(&root, &sent_from, &plugin, &command, args, &output)?
                } else { expanded };
                let source = if conversation.id.is_some() { "resume" } else { "startup" };
                let mut outcome = crate::plugins::before_prompt(crate::plugins::Prompt { conversation, text });
                let mut warnings = vec![];
                let mut blocked = None;
                if outcome.denied.is_none() && !cancel.load(Ordering::Acquire) {
                    let input = |event| json!({
                        "session_id":session_id, "cwd":cwd, "transcript_path":"", "hook_event_name":event,
                        "permission_mode":permission,
                    });
                    let mut prompt_input = input("UserPromptSubmit");
                    prompt_input["prompt"] = json!(outcome.text);
                    let checked = claude_plugin::run_hooks(&root, &cwd, &plugins, "UserPromptSubmit", &prompt_input, &cancel);
                    if starting && checked.blocked.is_none() {
                        let mut start_input = input("SessionStart");
                        start_input["source"] = json!(source);
                        let started = claude_plugin::run_hooks(&root, &cwd, &plugins, "SessionStart", &start_input, &cancel);
                        outcome.notes.extend(started.notes);
                        warnings.extend(started.warnings);
                    }
                    outcome.notes.extend(checked.notes);
                    warnings.extend(checked.warnings);
                    blocked = checked.blocked;
                }
                Ok((outcome, warnings, blocked))
            }).await;
            let _ = owner.update_in(cx, |pane, window, cx| {
                if !pane.claude_check.as_ref().is_some_and(|check| std::sync::Arc::ptr_eq(&check.cancel, &check_id)) { return; }
                pane.claude_check = None;
                cx.notify();
                let state = session.read(cx);
                if pane.active_session() != Some(&session) { return; }
                if pane.composer.read(cx).value().trim() != draft || state.agent != agent || state.mode() != mode
                    || state.extension_overrides != selected
                    || extensions::Library::load(&extensions::root()).ok().map(|library| library.revision) != Some(revision)
                    || state.draft_attachments.len() != attachments.len()
                    || !state.draft_attachments.iter().zip(&attachments).all(|(current, previous)| current.same_draft(previous)) {
                    window.push_notification("草稿或插件设置已改变，请重新发送", cx);
                    return;
                }
                match result {
                    Ok((_, _, Some((plugin, reason)))) => {
                        pane.claude_blocked = Some((session.entity_id(), plugin, reason));
                        pane.focus_input(window, cx);
                    }
                    Ok((outcome, warnings, None)) => {
                        let sent = session.update(cx, |state, cx| {
                            let sent = state.submit_prompt(draft, action, project, queue, (hits, Some((outcome, images))), cx);
                            if sent && !warnings.is_empty() { state.claude_hook_warnings(warnings, cx); }
                            sent
                        });
                        if sent {
                            pane.composer.update(cx, |composer, cx| composer.set_value("", window, cx));
                            pane.with_workspace(window, cx, move |workspace, _, cx| workspace.session_started(session, cx));
                        }
                    }
                    Err(error) => window.push_notification(error, cx),
                }
            });
        }).detach();
        true
    }

    fn render_claude_check(&self, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (title, detail, elapsed) = if let Some(check) = self.claude_check.as_ref().filter(|check| &check.session == session) {
            if !cx.reduce_motion() { window.request_animation_frame(); }
            (format!("{}正在检查这条消息", check.plugin), check.detail.clone(), Some(check.started.elapsed().as_secs()))
        } else {
            let (_, plugin, reason) = self.claude_blocked.as_ref().filter(|(id, _, _)| *id == session.entity_id())?;
            (format!("{plugin}拦下了这条消息，草稿已保留"), reason.clone(), None)
        };
        let close = cx.listener(|this, _, window, cx| {
            this.claude_check = None;
            this.claude_blocked = None;
            this.focus_input(window, cx);
            cx.notify();
        });
        let control = if elapsed.is_some() {
            Button::new("claude-cancel-send").ghost().small().label("取消发送").on_click(close).into_any_element()
        } else {
            Button::new("claude-dismiss-block").ghost().small().icon(Icon::new(Lucide::X).size(px(13.)))
                .accessibility_label("关闭提示").on_click(close).into_any_element()
        };
        let title = if elapsed.is_some() {
            crate::running_feedback::running_label("claude-check-running", title)
        } else {
            div().whitespace_nowrap().text_ellipsis().child(title).into_any_element()
        };
        Some(div().w_full().max_w(px(CHAT_WIDTH)).mx_auto().px(px(14.)).mb(px(-14.))
            .child(h_flex().id("claude-prompt-check").test_support().min_h(px(58.)).pt(px(6.)).pb(px(16.)).px(px(14.)).gap(px(8.))
                .rounded_t(px(16.)).border_1().border_b_0().border_color(color(theme::LINE)).bg(color(theme::QUEUE_TRAY))
                .child(Icon::new(if elapsed.is_some() { Lucide::Zap } else { Lucide::ShieldX }).size(px(14.))
                    .flex_none().text_color(color(if elapsed.is_some() { theme::ACCENT_TEXT } else { theme::RED })))
                .child(v_flex().flex_1().min_w_0().gap(px(3.))
                    .child(div().min_w_0().text_size(px(13.)).text_color(color(theme::TEXT)).child(title))
                    .child(div().id("claude-check-detail").text_size(px(12.)).text_color(color(theme::MUTED)).whitespace_nowrap().text_ellipsis()
                        .tooltip({ let detail = detail.clone(); move |window, cx| gpui_kit::component::tooltip::Tooltip::new(detail.clone()).build(window, cx) })
                        .child(detail)))
                .when_some(elapsed, |row, seconds| row.child(div().flex_none().text_size(px(12.)).text_color(color(theme::FAINT)).child(format!("{seconds} 秒"))))
                .child(control)).into_any_element())
    }

    pub(crate) fn insert_plugin_command(&mut self, name: &str, plugin: &str, window: &mut Window, cx: &mut Context<Self>) {
        let composer = self.composer.read(cx);
        if composer.is_composing() || self.active_session().is_none_or(|session| session.read(cx).status() == Status::NeedsApproval) {
            window.push_notification("请先结束输入或处理当前审批", cx);
            return;
        }
        let draft = composer.content();
        let prefix = format!("/{name} ");
        if draft.text().starts_with(&prefix) {
            self.focus_input(window, cx);
            return;
        }
        let mut content = InputContent::new(format!("{prefix}{}", draft.text()));
        for span in draft.tokens() {
            let range = span.range();
            let offset = prefix.len();
            let Ok(updated) = content.with_token(range.start + offset..range.end + offset, span.token().clone()) else {
                return;
            };
            content = updated;
        }
        let command = agent_core::AgentCommand { name: name.into(), description: String::new(), hint: None };
        let content = slash::annotate_owned(content, &command, prefix.len() - 1, Some(plugin));
        let column = prefix.len() as u32;
        self.slash = None;
        self.slash_token_shown = Some(Instant::now());
        self.composer.update(cx, |input, cx| {
            input.set_value(content, window, cx);
            input.set_cursor_position(Position::new(0, column), window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    pub fn restore_draft(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (text, files) = attachments::restore(crate::extensions::knowledge::split_context(text).0);
        if !files.is_empty() && let Some(session) = self.active_session() {
            session.update(cx, |session, cx| { session.draft_attachments.extend(files); cx.notify(); });
        }
        let prefix = if let Some(session) = self.active_session() {
            mention::restore_references(text.into(), &session.read(cx).cwd, &self.mention_files)
        } else { text.into() };
        let prefix = self.active_session().and_then(|session| slash::leading(prefix.text(), slash::commands(session.read(cx), cx)))
            .map_or_else(|| prefix.clone(), |(command, end)| slash::annotate(prefix.clone(), command, end));
        let joined = mention::prepend_to_draft(prefix, self.composer.read(cx).content());
        self.composer.update(cx, |composer, cx| composer.set_value(joined, window, cx));
    }

    fn pick_attachments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.active_session().cloned() else { return; };
        let selection = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true, directories: false, multiple: true, prompt: Some("添加图片或文件".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = selection.await else { return; };
            this.update_in(cx, |this, window, cx| {
                Self::add_attachment_paths(session.downgrade(), paths, window, cx);
                if this.active_session() == Some(&session) {
                    this.focus_input(window, cx);
                }
            }).ok();
        }).detach();
    }

    fn add_attachment_paths(session: WeakEntity<Session>, paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
        window.spawn(cx, async move |cx| {
            let files = cx.background_spawn(async move {
                paths.into_iter().map(|path| {
                    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    attachments::load(path).map_err(|error| format!("{name}：{error}"))
                }).collect::<Vec<_>>()
            }).await;
            cx.update(|window, cx| {
                let mut accepted = Vec::new();
                let mut rejected = Vec::new();
                for file in files {
                    match file {
                        Ok(file) => accepted.push(file),
                        Err(error) => rejected.push(error),
                    }
                }
                if !accepted.is_empty() {
                    let _ = session.update(cx, |session, cx| Self::append_draft_attachments(session, accepted, cx));
                }
                if !rejected.is_empty() {
                    window.push_notification(format!("无法添加附件：{}", rejected.join("；")), cx);
                }
            }).ok();
        }).detach();
    }

    pub(crate) fn attach_to_draft(&mut self, file: attachments::Attachment, cx: &mut Context<Self>) {
        if let Some(session) = self.active_session() {
            session.update(cx, |session, cx| Self::append_draft_attachments(session, [file], cx));
        }
    }

    fn append_draft_attachments(
        session: &mut Session,
        files: impl IntoIterator<Item = attachments::Attachment>,
        cx: &mut Context<Session>,
    ) {
        let now = Instant::now();
        session.draft_attachments.extend(files.into_iter().map(|mut file| {
            file.born = Some(now);
            file
        }));
        session.draft_attachments.sort_by_key(attachments::Attachment::kind);
        cx.notify();
    }

    fn render_attachments(&self, session: &Entity<Session>, supported: bool, model_name: SharedString, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let files = session.read(cx).draft_attachments.clone();
        if files.is_empty() { return None; }
        let blocked = files.iter().filter(|file| file.blocked(supported)).count();
        let owner = cx.entity().downgrade();
        let tiles = files.iter().enumerate().map(|(index, file)| {
            let preview = files.clone();
            let workspace = self.workspace.clone();
            let session = session.clone();
            let owner = owner.clone();
            let focus = window.use_keyed_state(format!("draft-attachment-focus-{}-{index}", session.entity_id().as_u64()), cx,
                |_, cx| cx.focus_handle().tab_stop(true)).read(cx).clone();
            attachments::tile(file, index, false, file.blocked(supported), Some(focus),
                move |origin, window, cx| {
                    if let Some(link) = preview[index].task_link()
                        && workspace.update(cx, |workspace, cx| workspace.open_attached_task(link, window, cx)).unwrap_or(false) { return; }
                    attachments::preview(preview.clone(), index, origin, window, cx);
                },
                Some(move |window: &mut Window, cx: &mut App| {
                    session.update(cx, |session, cx| {
                        if index < session.draft_attachments.len() { session.draft_attachments.remove(index); }
                        cx.notify();
                    });
                    owner.update(cx, |this, cx| this.composer.update(cx, |input, cx| input.focus(window, cx))).ok();
                }), window, cx)
        }).collect::<Vec<_>>();
        let convert = session.clone();
        let drop = session.clone();
        // The textarea supplies part of the composer padding itself. The tray
        // uses the prototype’s 12/18px frame and its own -6/-10px margins.
        let left_margin = if self.width <= COMPACT_WIDTH { -10. } else { -6. };
        Some(v_flex().mt(px(-8.)).mb(px(8.)).ml(px(left_margin)).mr(px(-6.))
            .child(h_flex().id("draft-attachments").overflow_x_scroll().w_full()
                .gap(px(8.)).pt(px(8.)).pb(px(2.)).pl(px(4.)).pr(px(8.)).children(tiles))
            .when(blocked > 0, |tray| tray.child(h_flex().flex_wrap().gap(px(6.)).pt(px(6.)).pl(px(6.))
                .child(div().text_size(px(12.)).text_color(color(theme::ORANGE))
                    .child(format!("{model_name} 不能读取图片，标出的 {blocked} 张需要处理后才能发送")))
                .child(Button::new("attach-as-path").ghost().xsmall().label("改为按路径发送")
                    .on_click(move |_, _, cx| convert.update(cx, |session, cx| {
                        for file in session.draft_attachments.iter_mut().filter(|file| file.blocked(supported)) { file.send_as_path(); }
                        cx.notify();
                    })))
                .child(Button::new("attach-drop-blocked").ghost().xsmall().label("移除这些图片")
                    .on_click(move |_, _, cx| drop.update(cx, |session, cx| {
                        session.draft_attachments.retain(|file| !file.blocked(supported));
                        cx.notify();
                    })))
                .child(Button::new("attach-change-model").ghost().xsmall().label("换模型")
                    .on_click(cx.listener(|this, _, window, cx| this.set_model_picker_open(true, window, cx))))))
            .into_any_element())
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if self.claude_check.take().is_some() {
            cx.notify();
            return;
        }
        if let Some(session) = self.active_session() {
            session.update(cx, |session, cx| session.stop(cx));
        }
    }

    pub(crate) fn open_voice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.active_session().map(Entity::entity_id) else { return; };
        let composer = self.composer.read(cx);
        if composer.is_composing() {
            window.push_notification("请先完成当前正在输入的文字", cx);
            return;
        }
        let anchor = crate::voice::DraftAnchor::new(composer.value().to_string(), composer.cursor());
        let owner = cx.entity().downgrade();
        let current = owner.clone();
        crate::voice::open(window, cx,
            move |cx| current.upgrade().is_some_and(|pane| pane.read(cx).active_session().map(Entity::entity_id) == Some(session)),
            move |text, window, cx| {
                owner.update(cx, |pane, cx| {
                    if pane.active_session().map(Entity::entity_id) != Some(session) { return; }
                    pane.composer.update(cx, |composer, cx| {
                        if composer.is_composing() { return; }
                        let range = anchor.insertion(&composer.value(), composer.cursor());
                        composer.set_selected_range(range, cx);
                        composer.insert(text, window, cx);
                        composer.focus(window, cx);
                    });
                    pane.update_suggestions(window, cx);
                }).ok();
            });
    }

    fn compact(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let instructions = self.compact_input.read(cx).value().to_string();
        let popover = self.compact_popover.take();
        if let Some(popover) = popover {
            cx.defer_in(window, move |_, window, cx| {
                let _ = popover.update(cx, |state, cx| state.dismiss(window, cx));
            });
        }
        if let Some(session) = self.active_session() {
            session.update(cx, |session, cx| session.compact(instructions, cx));
        }
        self.compact_open = false;
        self.compact_input.update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    fn set_model_picker_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if open != self.model_picker_open {
            self.model_picker_effort = None;
            if let Some(session) = self.active_session() {
                session.update(cx, |session, cx| session.model_picker_active(open, cx));
            }
        }
        if !open{self.swap_agent=None;}
        self.model_picker_open = open;
        if open {
            self.model_group_filter = None;
            self.reset_model_highlight();
            self.model_search.update(cx, |search, cx| search.set_value("", window, cx));
        }
        cx.notify();
    }

    fn choose_model(&mut self, model: Model, cx: &mut Context<Self>) {
        if let Some(session) = self.active_session() {
            session.update(cx, |session, cx| {
                if let Some(a)=self.swap_agent && session.pick_agent(a,cx).is_err(){return}
                let effort = self.model_picker_effort.filter(|effort| {
                    model.supported_efforts.contains(effort)
                        || session.agent == AgentKind::Pi && model.supported_efforts.is_empty()
                });
                if self.swap_agent.is_some() || session.model(cx).is_none_or(|current| model_key(&current) != model_key(&model)) {
                    session.set_model(model, cx);
                    if let Some(effort) = effort { session.set_thinking(effort, cx); }
                }
                session.model_picker_active(false, cx);
            });
        }
        self.model_picker_effort = None;
        self.swap_agent=None;
        self.model_picker_open = false;
        cx.notify();
    }

    fn picker_visible(&self, cx: &App) -> Vec<Model> {
        let query = self.model_search.read(cx).value();
        let Some(session) = self.active_session() else { return Vec::new() };
        let a=self.swap_agent.unwrap_or(session.read(cx).agent);
        picker_models(&session_models(session,a,cx),self.model_group_filter.as_deref(),&query).into_iter().filter(|m|cx.global::<AgentHost>().catalog.why(a,m).is_none()).collect()
    }

    /// After a filter changes, wait for an explicit choice.
    fn reset_model_highlight(&mut self) {
        self.model_highlight = None;
        self.model_rows_scroll.reset();
    }

    fn move_model_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        let visible = self.picker_visible(cx);
        if visible.is_empty() {
            return;
        }
        let position = highlighted_position(&visible, self.model_highlight.as_ref());
        let next = move_selection(position, delta, visible.len());
        self.model_highlight = Some(model_key(&visible[next]));
        self.model_rows_scroll.reveal();
        cx.notify();
    }

    fn choose_highlighted_model(&mut self, cx: &mut Context<Self>) {
        let visible = self.picker_visible(cx);
        let position = highlighted_position(&visible, self.model_highlight.as_ref());
        if let Some(model) = position.and_then(|i| visible.get(i)) {
            self.choose_model(model.clone(), cx);
        }
    }

    // -----------------------------------------------------------------------
    // The panel that replaces the composer
    // -----------------------------------------------------------------------

    fn dock_session(&self, cx: &App) -> Option<Entity<Session>> {
        let session = self.active_session()?;
        Some(session.read(cx).request_owner().map_or(session, |(_, member)| member).clone())
    }

    /// Reset the panel when the request it shows changes.
    fn sync_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.dock_session(cx) else {
            return;
        };
        let extension = session.read(cx).extension_prompt().map(|prompt| prompt.id);
        let pending = session.read(cx).pending().filter(|_| extension.is_none()).map(|pending| match pending {
            Pending::Approval { item_id, tool } => (item_id, Some(tool.input.get("command").and_then(|c| c.as_str()).unwrap_or_default().to_string()), None),
            Pending::Dialog { item_id, question, .. } => (item_id, None, Some(question.prefill.clone().unwrap_or_default())),
        });
        let current = pending.as_ref().map(|(id, _, _)| *id);
        let owner = (current.is_some() || extension.is_some()).then(|| session.entity_id());
        if self.dock.owner == owner && current == self.dock.item_id && extension == self.dock.extension {
            return;
        }
        let had_dock = self.dock.item_id.is_some() || self.dock.extension.is_some();
        self.dock = Dock { owner, item_id: current, extension, shown: Some(Instant::now()), ..Dock::default() };
        match pending {
            Some((_, command, prefill)) => {
                let command = command.unwrap_or_default();
                self.dock.original_command = command.clone();
                self.dock_command.update(cx, |input, cx| input.set_value(command, window, cx));
                self.dock_reason.update(cx, |input, cx| input.set_value("", window, cx));
                let placeholder = match session.read(cx).pending() {
                    Some(Pending::Dialog { item_id, question, .. }) if question.kind == QuestionKind::Select
                        && session.read(cx).host_dialog(item_id) => "其他回答…",
                    _ => "",
                };
                self.dock_field.update(cx, |input, cx| {
                    input.set_placeholder(placeholder, window, cx);
                    input.set_value(prefill.unwrap_or_default(), window, cx);
                });
                if self.focused {
                    window.focus(&self.dock_focus, cx);
                }
            }
            None if extension.is_some() => {
                if self.focused {
                    window.focus(&self.dock_focus, cx);
                }
            }
            None if had_dock && self.focused => self.composer.update(cx, |composer, cx| composer.focus(window, cx)),
            None => {}
        }
    }

    fn dock_options(&self, cx: &App) -> Vec<(SharedString, bool)> {
        let Some(session) = self.dock_session(cx) else {
            return Vec::new();
        };
        let session = session.read(cx);
        if let Some(prompt) = session.extension_prompt() {
            if prompt.member_tests.is_some() {
                return vec![("仅允许这一次".into(), false), ("本次对话允许相同的子智能体测试".into(), false), ("拒绝".into(), true)];
            }
            if prompt.app.is_some() {
                return vec![("仅本次允许".into(), false), ("始终允许".into(), false), ("拒绝".into(), true)];
            }
            if let Some(category)=&prompt.category {
                let mut options:Vec<(SharedString,bool)>=vec![(if category.kind=="destructive"{"允许这一次"}else{"仅这一次"}.into(),false)];
                if let Some(project)=&prompt.project_rule {options.push((format!("本次对话允许{}",category.label()).into(),false));options.push((format!("在 {} 内始终允许{}",store::project_name(Path::new(project)),category.label()).into(),false));}
                options.push(("拒绝".into(),true));return options;
            }
            let mut options: Vec<(SharedString, bool)> = vec![("允许这一次".into(), false)];
            if let Some(project) = &prompt.project_rule {
                options.push((format!("在 {} 内总是允许 {}", store::project_name(Path::new(project)), prompt.tool).into(), false));
            }
            options.push(("拒绝".into(), true));
            return options;
        }
        match session.pending() {
            Some(Pending::Approval { tool, .. }) if tool.approval_prompt.is_some() => {
                let prompt = tool.approval_prompt.as_ref().unwrap();
                let offer = session.command_offer(tool);
                let local = offer.is_some();
                let mut options: Vec<_> = prompt.choices.iter().map(|choice| {
                    let label = match choice {
                        ApprovalChoice::Allow if local => "仅允许这一次",
                        ApprovalChoice::Allow if prompt.allow_for_turn => "仅本轮允许",
                        ApprovalChoice::Allow if tool.name == "fileChange" => "允许修改",
                        ApprovalChoice::Allow => "允许运行",
                        ApprovalChoice::AllowForSession => "本对话内允许同类请求",
                        ApprovalChoice::Deny if prompt.denial_stops_turn => "拒绝并停止本轮",
                        ApprovalChoice::Deny => "拒绝",
                    };
                    (label.into(), *choice == ApprovalChoice::Deny)
                }).collect();
                if let Some(offer) = offer {
                    let label = match offer.label() {
                        Some(rule) => format!("本对话内不再询问 {rule}").into(),
                        None => "本次对话允许相同命令".into(),
                    };
                    options.insert(1, (label, false));
                }
                options
            }
            Some(Pending::Approval { .. }) => {
                let edited = self.command_edited(cx);
                vec![
                    ((if edited { "运行修改后的命令" } else { "允许运行" }).into(), false),
                    ("本对话内总是允许".into(), false),
                    ("不行，告诉它换个做法".into(), true),
                ]
            }
            Some(Pending::Dialog { question, .. }) => match question.kind {
                QuestionKind::Select => question.options.iter().map(|option| (option.clone().into(), false)).collect(),
                QuestionKind::Confirm => vec![("是".into(), false), ("否".into(), true)],
                QuestionKind::Input | QuestionKind::Editor => Vec::new(),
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
        if count == 0 || self.dock.saying || self.dock.leaving.is_some() {
            return;
        }
        self.dock.selected = Some(move_selection(self.dock.selected, delta, count));
        cx.notify();
    }

    fn dock_pick(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.dock_options(cx).len() {
            return;
        }
        self.dock.selected = Some(index);
        self.dock_confirm(window, cx);
    }

    fn dock_handoff(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dock.leaving.is_some() { return; }
        let Some(source) = self.active_session().filter(|session| {
            let session = session.read(cx);
            session.pending().is_some() || session.extension_prompt().is_some()
        }).cloned() else { return; };
        Workspace::with_global(window, cx, move |workspace, window, cx| workspace.open_handoff(source, window, cx));
    }

    fn dock_submit_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dock_field.read(cx).is_composing() { return; }
        if let Some(session) = self.dock_session(cx)
            && let Some(Pending::Dialog { item_id, question, .. }) = session.read(cx).pending()
            && question.kind == QuestionKind::Select && session.read(cx).host_dialog(item_id)
        {
            let input = self.dock_field.read(cx).value();
            if self.dock.item_id != Some(item_id) || input.trim().is_empty() || input.len() > 16384 { return; }
            let answer = QuestionAnswer::Entered(input.trim().to_owned());
            self.leave_dock(session, cx, move |s,cx| s.answer_dialog(item_id, answer, cx));
            return;
        }
        self.dock_confirm(window, cx);
    }

    fn dock_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.dock_session(cx) else {
            return;
        };
        if self.dock.leaving.is_some() || self.dock.owner != Some(session.entity_id()) { return; }
        if let Some(prompt) = session.read(cx).extension_prompt().filter(|prompt| self.dock.extension == Some(prompt.id)) {
            let (id, remembers) = (prompt.id, prompt.project_rule.is_some() || prompt.app.is_some());
            let Some(selected) = self.dock.selected else { return; };
            if prompt.member_tests.is_some() && selected == 1 {
                self.leave_dock(session, cx, move |s, cx| s.allow_tests_here(id, cx));
                return;
            }
            if prompt.category.is_some() && remembers { match selected {0=>self.leave_dock(session,cx,move|s,cx|s.decide_extension(id,true,cx)),1=>self.leave_dock(session,cx,move|s,cx|s.remember_session_extension(id,cx)),2=>self.leave_dock(session,cx,move|s,cx|s.remember_extension(id,cx)),_=>self.leave_dock(session,cx,move|s,cx|s.decide_extension(id,false,cx))};return;}
            match (selected, remembers) {
                (0, _) => self.leave_dock(session, cx, move |s, cx| s.decide_extension(id, true, cx)),
                (1, true) => self.leave_dock(session, cx, move |s, cx| s.remember_extension(id, cx)),
                _ => self.leave_dock(session, cx, move |s, cx| s.decide_extension(id, false, cx)),
            }
            return;
        }
        let Some(item_id) = self.dock.item_id else {
            return;
        };
        let selected = self.dock.selected;
        let (kind, options) = match session.read(cx).pending() {
            Some(Pending::Approval { item_id: pending_id, tool }) if tool.approval_prompt.is_some() => {
                let prompt = tool.approval_prompt.as_ref().unwrap();
                if item_id != pending_id { return; }
                let Some(mut index) = selected else { return };
                if session.read(cx).command_offer(tool).is_some() {
                    if index == 1 {
                        let Some(request) = tool.approval_request.clone() else { return };
                        self.leave_dock(session, cx, move |s, cx| s.allow_command_here(item_id, &request, cx));
                        return;
                    }
                    if index > 1 { index -= 1; }
                }
                let Some(choice) = prompt.choices.get(index).copied() else { return };
                self.leave_dock(session, cx, move |s, cx| s.answer_approval(item_id, choice, None, String::new(), cx));
                return;
            }
            Some(Pending::Approval { item_id: id, .. }) if id == item_id => (None, Vec::new()),
            Some(Pending::Dialog { item_id: id, question, .. }) if id == item_id => (Some(question.kind), question.options.clone()),
            _ => return,
        };
        let Some(kind) = kind else {
            let edited = self.command_edited(cx).then(|| self.dock_command.read(cx).value().trim().to_string());
            let Some(selected) = selected else { return; };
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
            self.leave_dock(session, cx, move |s, cx| s.answer_approval(item_id, choice, edited, reason, cx));
            return;
        };
        let answer = match kind {
            QuestionKind::Input if session.read(cx).host_dialog(item_id) => {
                let text = self.dock_field.read(cx).value();
                if text.trim().is_empty() || text.len() > 16384 { return; }
                QuestionAnswer::Entered(text.trim().to_owned())
            }
            QuestionKind::Select => {
                let Some(option) = selected.and_then(|index| options.get(index)).cloned() else {
                    return;
                };
                QuestionAnswer::Chosen(option)
            }
            QuestionKind::Confirm => {
                let Some(selected) = selected else { return; };
                QuestionAnswer::Confirmed(selected == 0)
            },
            QuestionKind::Input | QuestionKind::Editor => QuestionAnswer::Entered(self.dock_field.read(cx).value().to_string()),
        };
        self.leave_dock(session, cx, move |s, cx| s.answer_dialog(item_id, answer, cx));
    }

    fn leave_dock<R: 'static>(&mut self, session: Entity<Session>, cx: &mut Context<Self>,
        answer: impl FnOnce(&mut Session, &mut Context<Session>) -> R + 'static) {
        if self.dock.leaving.is_some() || self.dock.owner != Some(session.entity_id()) { return; }
        let key = (self.dock.item_id, self.dock.extension);
        if cx.reduce_motion() {
            session.update(cx, answer);
            return;
        }
        self.dock.leaving = Some(Instant::now());
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(200)).await;
            // An old animated click must not approve a replacement request.
            let valid = this.read_with(cx, |pane, cx| {
                pane.dock_session(cx).as_ref() == Some(&session)
                    && (pane.dock.item_id, pane.dock.extension) == key
            }).unwrap_or(false);
            if valid { session.update(cx, answer); }
            this.update(cx, |pane, cx| {
                if pane.dock.owner == Some(session.entity_id()) && (pane.dock.item_id, pane.dock.extension) == key {
                    pane.dock.leaving = None;
                    pane.dock.selected = None;
                }
                cx.notify();
            }).ok();
        }).detach();
    }

    fn dock_skip(&mut self, cx: &mut Context<Self>) {
        let (Some(session), Some(item_id)) = (self.dock_session(cx), self.dock.item_id) else {
            return;
        };
        self.leave_dock(session, cx, move |s, cx| s.answer_dialog(item_id, QuestionAnswer::Skipped, cx));
    }

    fn on_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dock_field.read(cx).focus_handle(cx).is_focused(window)
            && self.dock_session(cx).is_some_and(|s| matches!(s.read(cx).pending(),
                Some(Pending::Dialog { item_id, question, .. }) if question.kind == QuestionKind::Select && s.read(cx).host_dialog(item_id)))
        {
            if !self.dock_field.read(cx).is_composing() { window.focus(&self.dock_focus, cx); }
            return;
        }
        if self.dock.leaving.is_some() { return; }
        if self.composer_picker.is_some() {
            self.close_composer_picker(window, cx);
            return;
        }
        if self.slash.take().is_some() || self.mention.take().is_some() {
            cx.notify();
            return;
        }
        if self.close_member(window, cx) { return; }
        if self.plan_focus.is_focused(window)
            && let Some(session) = self.active_session().cloned()
            && session.read(cx).plan.as_ref().is_some_and(|plan| plan.opened && plan.leaving.is_none())
        {
            session.update(cx, |session, cx| session.toggle_plan_bar(cx));
            return;
        }
        if self.dock.saying {
            self.dock.saying = false;
            window.focus(&self.dock_focus, cx);
            cx.notify();
            return;
        }
        if let Some(session) = self.active_session().cloned()
            && session.update(cx, |s, cx| s.dismiss_command(window, cx)) {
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
            let update = self.workspace.upgrade().and_then(|owner| owner.read(cx).render_update_pill(self.workspace.clone()));
            h_flex()
                .flex_none()
                .gap(px(if compact { 0. } else { 2. }))
                .pl(px(if compact { 0. } else { 8. }))
                .children(update.map(|pill| div().flex_none().mr(px(6.)).child(pill)))
                .child(
                    icon_button("split", Lucide::Columns2, 30.).test_support().tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("向右拆分 ⌘D").build(window, cx)).on_click(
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
        let shown = entrance(self.tab_added.get(&session.entity_id()).copied(), Duration::from_millis(300), window, cx);
        let is_active = index == self.active;
        let (title, status, unread, agent, forked) = {
            let session = session.read(cx);
            let title: SharedString = session.title();
            (title, session.status(), session.unread, session.descriptor().label, session.fork_origin().is_some())
        };
        let mark: Option<AnyElement> = match status {
            Status::Running => Some(running_mark(11.)),
            Status::NeedsApproval => Some(pulse_dot(("tab-wait", session.entity_id().as_u64()))),
            Status::Idle if unread => Some(div().size(px(7.)).rounded_full().bg(color(theme::BLUE)).into_any_element()),
            Status::Idle if forked => Some(Icon::new(Lucide::GitFork).size(px(13.)).text_color(color(theme::SLATE)).into_any_element()),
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
        let menu_target = MenuConversation::Open(session.clone());
        let tab_id = gpui_kit::ElementId::from(("ptab", session.entity_id().as_u64()));
        let outlined = session_menu::is_outlined(&tab_id, cx);

        let close = h_flex()
            .id(("tab-close", session.entity_id().as_u64()))
            .flex_none()
            .size(px(20.))
            .justify_center()
            .rounded(px(6.))
            .text_color(color(theme::FAINT))
            .when(!is_active, |this| this.invisible().group_hover("ptab", |style| style.visible()))
            .hover(|style| style.bg(color(theme::TAB_CLOSE_HOVER)).text_color(color(theme::TEXT)))
            .child(Icon::new(Lucide::X).size(px(12.)))
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                let id = cx.entity_id();
                let session = close_target.clone();
                this.with_workspace(window, cx, move |workspace, window, cx| workspace.close_tab(id, &session, window, cx));
            }));

        h_flex()
            .id(tab_id.clone())
            .test_support()
            .role(Role::Tab).aria_label(format!("{title} · {agent}"))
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
                let s = session.read(cx);
                let where_ = if store::is_chat_dir(&s.cwd) { "聊天 · 不关联项目".to_owned() } else { store::project_name(s.project()) };
                let by = s.group.as_ref().map_or_else(|| s.descriptor().label.to_owned(), |group| format!("群聊 · {} 位成员", group.seats.len()));
                let tip = format!("{title}\n{where_} · {by}");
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
            }))
            .when(outlined, |tab| tab.child(session_menu::outline(9.)))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, event: &gpui_kit::MouseDownEvent, window, cx| {
                // Keeps the containers from taking focus, so closing the menu gives it back to where it was.
                window.prevent_default();
                let (target, id, at) = (menu_target.clone(), tab_id.clone(), event.position);
                this.with_workspace(window, cx, move |workspace, window, cx| {
                    workspace.open_session_menu(target, Some(id), MenuPlace::Pointer(at), window, cx);
                });
            }))
            .into_any_element()
    }

    fn render_more_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.active_session().cloned();
        let (anchor, measured) = (self.more_button.clone(), self.more_button.clone());
        div().relative().flex_none()
            .child(Button::new("session-more")
                .accessibility_label("会话更多操作")
                .custom(picker_variant(color(theme::MUTED), cx))
                .size(px(30.))
                .rounded(px(7.))
                .icon(Icon::new(Lucide::Ellipsis))
                .on_click(cx.listener(move |this, _, window, cx| {
                    let Some(session) = session.clone() else { return; };
                    let below = anchor.get();
                    this.with_workspace(window, cx, move |workspace, window, cx| {
                        workspace.open_session_menu(MenuConversation::Open(session), None, MenuPlace::Below(below), window, cx);
                    });
                })))
            .child(canvas(move |bounds, _, _| measured.set(bounds), |_, _, _, _| {})
                .absolute().top_0().left_0().size_full())
    }

    // -----------------------------------------------------------------------
    // Rendering: thread
    // -----------------------------------------------------------------------

    fn render_thread(&self, session: &Entity<Session>, gutter: Pixels, side_inset: f32, cx: &mut Context<Self>) -> AnyElement {
        let (loading, scroller, group) = {
            let session = session.read(cx);
            (session.loading && session.items.is_empty(), session.scroller.clone(), session.group.is_some())
        };
        if loading {
            return v_flex().flex_1().items_center().justify_center().child(running_mark(16.)).into_any_element();
        }
        let render_session = session.clone();
        let probe_owner = self.workspace.clone();
        let pane = cx.entity().downgrade();
        let pane_width = self.width;
        let agent_shortcut = self.review_open || !self.is_last || pane_width <= 1180.;
        let height = self.group_ui.thread_height.clone();
        let measured = height.clone();
        let resize_owner = pane.clone();
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .mr(px(side_inset))
            .when(group, |this| this.child(canvas(move |bounds, _, cx| {
                let next = f32::from(bounds.size.height);
                if next != measured.replace(next) {
                    let owner = resize_owner.clone();
                    cx.defer(move |cx| { owner.update(cx, |_, cx| cx.notify()).ok(); });
                }
            }, |_, _, _, _| {}).absolute().top_0().left_0().size_full()))
            .child(
                MessageScroller::new("timeline", scroller, move |index, window, cx| {
                    if group {
                        let thread_width = pane_width - side_inset;
                        let thread_height = if height.get() > 0. { height.get() } else { f32::from(window.viewport_size().height) - 200. };
                        let frame = group_view::RowFrame { avail: (thread_width - 2. * f32::from(gutter)).max(1.), thread_width, thread_height };
                        return div()
                            .w_full()
                            .when(index == 0, |this| this.pt(px(6.)))
                            .child(group_view::render_row(&pane, &render_session, index, frame, window, cx))
                            .into_any_element();
                    }
                    let state = render_session.read(cx);
                    let progress = state.context_progress() && index == state.items.len() + usize::from(state.gate);
                    let launch = state.launch_row()
                        && index == state.items.len() + usize::from(state.gate) + usize::from(state.context_progress());
                    let gate = state.gate && index == state.items.len();
                    div()
                        .w_full()
                        .max_w(px(CHAT_WIDTH))
                        .mx_auto()
                        .when(index == 0, |this| this.pt(px(6.)))
                        .child(if progress {
                            timeline::compaction_progress_row()
                        } else if launch {
                            timeline::launch_row(&render_session, window, cx)
                        } else if gate {
                            render_gate(&render_session, &probe_owner, &pane, cx)
                        } else {
                            let narrow = pane_width - side_inset - 2. * f32::from(gutter) <= 500.;
                            let row = timeline::team_step(&render_session, index, agent_shortcut, cx)
                                .unwrap_or_else(||timeline::render_row(&render_session, index, narrow, window, cx));
                            let task = crate::task_card::render(&render_session, &probe_owner, index, window, cx);
                            let blocks = crate::message_blocks::render(&render_session, &probe_owner, index, cx);
                            let before = crate::workspace::crew_cards(&probe_owner, &render_session, index, true, cx);
                            let after = crate::workspace::crew_cards(&probe_owner, &render_session, index, false, cx);
                            #[cfg(target_os = "macos")]
                            let (isolated_before, isolated_after) = (
                                crate::workspace::delivery::card(&render_session, index, true, cx),
                                crate::workspace::delivery::card(&render_session, index, false, cx),
                            );
                            #[cfg(not(target_os = "macos"))]
                            let (isolated_before, isolated_after) = (None::<AnyElement>, None::<AnyElement>);
                            if task.is_none() && blocks.is_none() && before.is_empty() && after.is_empty()
                                && isolated_before.is_none() && isolated_after.is_none() { row }
                            else {
                                v_flex().w_full().children(before).children(isolated_before)
                                    .child(row).children(task).children(blocks).children(after).children(isolated_after).into_any_element()
                            }
                        })
                        .into_any_element()
                })
                .with_jump_button_label("回到最新")
                .with_row_style(StyleRefinement::default().px(gutter).pb(px(0.)))
                .size_full(),
            )
            .into_any_element()
    }

    fn render_hero(&self, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let compact = self.width <= COMPACT_WIDTH;
        let (project, branch, group, chat, switch) = {
            let session = session.read(cx);
            let project = self.workspace.upgrade().map(|w| w.read(cx).project_title(session.project()))
                .unwrap_or_else(|| store::project_name(&session.cwd));
            let group = session.group.as_ref();
            let switch = session.can_pick_agent() || group.is_some_and(|group| !group.started());
            (project, session.branch.clone(), group.is_some(), store::is_chat_dir(&session.cwd), switch)
        };
        let pane = cx.entity_id();
        let projects = self.workspace.upgrade().map(|workspace| workspace.read(cx).project_choices()).unwrap_or_default();
        let current = session.read(cx).project().to_path_buf();
        let project_button = Button::new("hero-project")
            .custom(ButtonCustomVariant::new(cx).color(color(theme::RAISED)).foreground(color(theme::TEXT_2)).hover(color(theme::RAISED_2)).active(color(theme::RAISED_2)))
            .h(px(28.))
            .px(px(10.))
            .rounded(px(9.))
            .border_1()
            .border_color(color(theme::LINE))
            .text_size(px(13.))
            .when(chat, |button| button.tooltip("选一个项目，或保持不关联"))
            .child(h_flex().gap(px(6.))
                .child(Icon::new(if chat { Lucide::MessageCircle } else { Lucide::Folder }).size(px(14.)))
                .child(if chat { SharedString::from("不关联项目") } else { project.into() })
                .child(Icon::new(Lucide::ChevronDown).size(px(14.)).text_color(color(theme::FAINT))))
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                menu = menu.item(PopupMenuItem::element(|_, _| h_flex().gap(px(10.)).items_start()
                        .child(Icon::new(Lucide::MessageCircle).size(px(16.)).mt(px(2.)).text_color(color(theme::MUTED)))
                        .child(v_flex().child(div().text_size(px(13.5)).child("不关联项目"))
                            .child(div().text_size(px(12.)).text_color(color(theme::FAINT)).child("在独立的空目录里运行，适合问问题、讨论方案"))))
                    .accessibility_label("不关联项目，在独立的空目录里运行，适合问问题、讨论方案").checked(chat)
                    .on_click(move |_, window, cx| {
                        if chat { return; }
                        Workspace::with_global(window, cx, move |workspace, window, cx| workspace.new_tab_in(pane, Some(store::new_chat_dir()), window, cx));
                    }))
                    .separator();
                for (name, cwd) in &projects {
                    let cwd = cwd.clone();
                    menu = menu.item(PopupMenuItem::new(name.clone()).icon(Icon::new(Lucide::Folder)).checked(!chat && cwd == current).on_click(move |_, window, cx| {
                        let cwd = cwd.clone();
                        Workspace::with_global(window, cx, move |workspace, window, cx| workspace.new_tab_in(pane, Some(cwd), window, cx));
                    }));
                }
                if !projects.is_empty() { menu = menu.separator(); }
                menu.item(PopupMenuItem::new("打开文件夹…").icon(Icon::new(Lucide::FolderOpen)).on_click(move |_, window, cx| {
                    Workspace::with_global(window, cx, move |workspace, window, cx| workspace.open_project_into(pane, window, cx));
                })).min_w(px(300.))
            });
        let title = if group { "要讨论什么？" } else if chat { "要聊什么？" } else { "要做什么？" };
        let worktree = matches!(session.read(cx).work_target, WorkTarget::New | WorkTarget::Creating);
        let creating = session.read(cx).work_target == WorkTarget::Creating;
        let can_choose = switch && !group && !chat && branch.is_some()
            && !matches!(session.read(cx).work_target, WorkTarget::Linked(_));
        let place = if chat {
            h_flex()
                .gap(px(if compact { 5. } else { 8. }))
                .when(compact, |row| row.w_full().flex_wrap().justify_center())
                .text_size(px(13.5))
                .child(project_button)
                .child(div().text_color(color(theme::FAINT))
                    .child(if group { "成员只讨论，在独立的空目录里运行，不读写你的项目" } else { "在独立的空目录里运行，不读写你的项目" }))
        } else if can_choose {
            let owner = cx.entity().downgrade();
            let target = session.clone();
            let choice = Button::new("work-target").ghost().disabled(creating)
                .h(px(28.)).pl_0().pr(px(4.)).text_size(px(13.5))
                .child(h_flex().gap(px(7.)).min_w_0()
                    .child(branch_chip(branch.unwrap(), cx))
                    .child(if worktree { "分支创建 Worktree" } else { "分支上直接修改" })
                    .child(Icon::new(Lucide::ChevronDown).size(px(14.))))
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                    menu = menu.check_side(gpui_kit::component::Side::Right);
                    for (value, icon, title, hint) in [
                        (false, Lucide::Pencil, "直接改", "在当前项目里修改文件"),
                        (true, Lucide::GitFork, "Worktree", "从当前提交新建分支，在独立目录中修改"),
                    ] {
                        let (owner, target) = (owner.clone(), target.clone());
                        menu = menu.item(PopupMenuItem::element(move |_, _| {
                            h_flex().flex_1().min_w_0().items_center().gap(px(7.)).pl(px(4.)).py(px(3.5))
                                .child(Icon::new(icon).size(px(14.)).text_color(color(theme::TEXT_2)))
                                .child(v_flex().min_w_0()
                                    .child(div().text_size(px(13.)).line_height(px(17.)).child(title))
                                    .child(div().text_size(px(11.)).line_height(px(14.)).text_color(color(theme::FAINT)).child(hint)))
                        })
                            .accessibility_label(format!("{title}，{hint}")).checked(worktree == value)
                            .on_click(move |_, window, cx| {
                                let (owner, target) = (owner.clone(), target.clone());
                                window.defer(cx, move |window, cx| {
                                    let _ = owner.update(cx, |pane, cx| {
                                        if pane.active_session() != Some(&target) || !target.read(cx).can_pick_agent() { return; }
                                        target.update(cx, |state, cx| {
                                            if matches!(state.work_target, WorkTarget::Direct | WorkTarget::New) {
                                                state.work_target = if value { WorkTarget::New } else { WorkTarget::Direct };
                                                cx.notify();
                                            }
                                        });
                                        pane.focus_input(window, cx);
                                        cx.notify();
                                    });
                                });
                            }));
                    }
                    menu.min_w(px(266.))
                });
            h_flex().w_full().flex_wrap().justify_center().gap(px(8.))
                .text_size(px(13.5)).text_color(color(theme::MUTED))
                .child(h_flex().gap(px(8.)).child(if worktree { "从" } else { "在" }).child(project_button).child("的"))
                .child(choice)
        } else {
            let verb = if group { "讨论 · 成员只讨论" } else { "工作" };
            h_flex()
                .gap(px(if compact { 5. } else { 8. }))
                .when(compact, |row| row.w_full().flex_wrap().justify_center())
                .text_size(px(13.5))
                .text_color(color(theme::MUTED))
                .child("在")
                .child(project_button)
                .when_some(branch.clone(), |this, branch| {
                    this.child("的").child(branch_chip(branch, cx)).child(format!("分支上{verb}"))
                })
                .when(branch.is_none(), |this| this.child(format!("中{verb}")))
        };

        v_flex()
            .w_full()
            .items_center()
            .gap(px(if compact { 10. } else if group { 12. } else { 14. }))
            .child(gpui_kit::img(MARK).size(px(40.)).rounded(px(4.)).overflow_hidden())
            .child(div().text_size(px(28.)).font_weight(FontWeight::SEMIBOLD).text_color(color(theme::TEXT)).child(title))
            .when(switch, |hero| hero.child(self.render_mode_switch(session, window, cx)))
            .child(place)
            .into_any_element()
    }

    fn render_suggestions(&self, session: &Entity<Session>, cx: &mut Context<Self>) -> AnyElement {
        const PROJECT: [(Lucide, &str); 3] = [
            (Lucide::Gauge, "找出启动最慢的三个环节，给出优化方案"),
            (Lucide::CircleCheck, "给最近改动的模块补单元测试并跑通"),
            (Lucide::Pencil, "把 README 的安装步骤更新到最新版本"),
        ];
        const CHAT: [(Lucide, &str); 3] = [
            (Lucide::CircleQuestionMark, "解释 Rust 里 Pin 和 Unpin 的区别"),
            (Lucide::FileText, "帮我把这段需求整理成验收标准"),
            (Lucide::Sparkle, "列出本地优先应用常见的同步方案"),
        ];
        const GROUP: [(Lucide, &str); 3] = [
            (Lucide::ArrowLeftRight, "比较两种方案的取舍，给出推荐"),
            (Lucide::Target, "分析这个 bug 的根因，给修复方案"),
            (Lucide::Eye, "评审这份设计，指出风险和遗漏"),
        ];
        let suggestions = {
            let session = session.read(cx);
            if session.group.is_some() { GROUP } else if store::is_chat_dir(&session.cwd) { CHAT } else { PROJECT }
        };
        let compact = self.width <= COMPACT_WIDTH;
        h_flex()
            .when(compact, |list| list.flex_col())
            .w_full()
            .max_w(px(CHAT_WIDTH))
            .mx_auto()
            .gap(px(if compact { 6. } else { 10. }))
            .items_stretch()
            .children(suggestions.into_iter().enumerate().map(|(index, (glyph, text))| {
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
                    .bg(color(theme::LANE))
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

    fn render_agent_picker(&self, session: &Entity<Session>, cx: &Context<Self>) -> AnyElement {
        let owner=cx.entity().downgrade();
        let state = session.read(cx);
        let current = state.agent;
        let setup = current.setup();
        let unlocked = state.can_pick_agent();
        let host = cx.global::<AgentHost>();
        let default = host.default_agent();
        let width = self.width;
        let entries = AgentKind::all().into_iter().map(|agent| {
            let runtime = host.get(agent);
            let status = host.status(agent);
            let desc = if !host.enabled(agent) { "已停用".into() }
                else if let Some(entry) = agent.plugin() { format!("来自插件「{}」 · {}", entry.plugin_name, status.label()) }
                else if let Some(version) = &runtime.version { format!("{} · {}", status.label(), version) }
                else { status.label().into() };
            (agent, status, desc, host.usable(agent))
        }).collect::<Vec<_>>();
        let handoff = !current.is_plugin() && crate::plugins::worker::points::on(crate::plugins::worker::points::HANDOFF);
        let candidates: Vec<_> = host.candidates.iter().filter(|(setup, path)| setup.install.is_some() && path.is_none())
            .map(|(setup, _)| *setup).collect();
        let session = session.clone();
        let tip = if unlocked { "选择用哪个 Agent".to_owned() } else { format!("这个对话由 {} 运行", setup.name) };
        Button::new("agent-picker").custom(picker_variant(color(theme::TEXT_2), cx))
            .h(px(28.)).pl(px(6.)).pr(px(8.)).rounded(px(8.)).text_size(px(13.)).tooltip(tip)
            .child(h_flex().gap(px(6.)).child(agents::mark(setup, 16.))
                .when(width > 560., |r| r.child(setup.name))
                .child(Icon::new(Lucide::ChevronDown).size(px(14.)).text_color(color(theme::FAINT))))
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                menu = menu.check_side(gpui_kit::component::Side::Right);
                if unlocked {
                    menu = menu.label("用哪个 Agent");
                    let plugins = entries.iter().any(|(agent, status, _, _)| agent.is_plugin() && *status != AgentStatus::Missing);
                    let builtin = entries.iter().filter(|(agent, _, _, _)| !agent.is_plugin()).map(|entry| (false, entry));
                    let provided = entries.iter().filter(|(agent, _, _, _)| agent.is_plugin()).map(|entry| (true, entry));
                    let mut opened = false;
                    for (from_plugin, (agent, status, desc, enabled)) in builtin.chain(provided) {
                        let agent = *agent;
                        if *status == AgentStatus::Missing { continue; }
                        if from_plugin && plugins && !opened {
                            opened = true;
                            menu = menu.separator().label("插件提供");
                        }
                        let desc = desc.clone();
                        let target = session.clone();
                        let owner=owner.clone();
                        let setup = agent.setup();
                        let is_default = default == Some(agent) && current != agent;
                        let accessible = format!("{}，{}{}", setup.name, desc, if is_default { "，默认" } else { "" });
                        menu = menu.item(PopupMenuItem::element(move |_, _| h_flex().flex_1().min_w_0().items_center().py(px(5.)).gap(px(10.))
                            .child(agents::mark(setup, 16.).mt(px(2.)))
                            .child(v_flex().flex_1().gap(px(2.)).child(div().text_size(px(13.5)).child(setup.name))
                                .child(div().text_size(px(12.)).text_color(color(theme::FAINT)).child(desc.clone())))
                            .when(is_default, |r| r.child(div().text_size(px(12.)).text_color(color(theme::FAINT)).child("默认"))))
                            .accessibility_label(accessible).checked(agent == current).disabled(!*enabled)
                            .on_click(move |_, window, cx| {
                                if current!=agent && target.read(cx).model(cx).is_some_and(|m|
                                    m.provider.starts_with("native:")||cx.global::<AgentHost>().catalog.why(agent,&m).is_some()){
                                    let owner=owner.clone();
                                    window.defer(cx,move|w,cx|{owner.update(cx,|pane,cx|{
                                        pane.swap_agent=Some(agent);pane.set_model_picker_open(true,w,cx);
                                    }).ok();});return
                                }
                                match target.update(cx, |state, cx| state.pick_agent(agent, cx)) {
                                    Ok(Some(text)) | Err(text) => window.push_notification(text, cx),
                                    Ok(None) => {}
                                }
                            }));
                    }
                    let missing = entries.iter().filter(|(_, status, _, _)| *status == AgentStatus::Missing)
                        .map(|(agent, _, _, _)| agent.setup()).chain(candidates.iter().copied());
                    menu = menu.separator();
                    for setup in missing {
                        menu = menu.item(PopupMenuItem::element(move |_, _| h_flex().flex_1().min_w_0().py(px(5.)).gap(px(10.)).child(agents::mark(setup, 16.))
                            .child(div().flex_1().child(setup.name)).child(div().text_size(px(12.)).text_color(color(theme::FAINT)).child("未安装")))
                            .accessibility_label(format!("{}，未安装", setup.name)).disabled(true));
                    }
                } else if !handoff {
                    menu = menu.label(format!("这个对话由 {} 运行", setup.name));
                } else {
                    menu = menu.label(format!("这个对话由 {} 运行", setup.name));
                    let source = session.clone();
                    menu = menu.item(PopupMenuItem::new("交给其他 Agent…").icon(Icon::new(Lucide::ArrowRightLeft))
                        .on_click(move |_, window, cx| {
                            let source = source.clone();
                            Workspace::with_global(window, cx, move |workspace, window, cx| workspace.open_handoff(source, window, cx));
                        }));
                }
                menu.separator().item(PopupMenuItem::new("管理智能体…").icon(Icon::new(Lucide::Cog)).on_click(|_, window, cx|
                    Workspace::with_global(window, cx, |this, window, cx| this.open_agent_settings(window, cx))))
                    .min_w(px(220.)).max_w(px(320.))
            }).into_any_element()
    }

    fn render_composer(&self, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        use gpui_kit::TestSupportExt as _;

        let state = session.read(cx);
        let host = cx.global::<AgentHost>();
        let runtime = host.get(state.agent);
        let can_send = state.agent.provided() && (host.usable(state.agent) || (host.enabled(state.agent) && AgentFix::for_runtime(state.agent, host.get(state.agent)).is_some()));
        let agent_picker = self.render_agent_picker(session, cx);
        let busy = state.status() != Status::Idle;
        let empty_thread = state.items.is_empty();
        let model = state.model(cx);
        let model_name: SharedString = match &model {
            Some(model) if is_free_model(model) => format!("{}（免费）", model_display_name(model)).into(),
            Some(model) => model_display_name(model).into(),
            None if runtime.status == AgentStatus::Missing => "未安装".into(),
            None if host.status(state.agent) == AgentStatus::NeedsLogin => "需登录".into(),
            None if runtime.status == AgentStatus::Outdated => "版本过旧".into(),
            None if runtime.status != AgentStatus::Checking => "未配置模型".into(),
            None => "读取模型…".into(),
        };
        let model_source = model.as_ref().map(model_source);
        let thinking = state.effort(cx);
        let show_thinking = state.agent != AgentKind::Gemini
            || model.as_ref().is_some_and(|model| !model.supported_efforts.is_empty());
        let approval = state.mode();
        let descriptor = state.descriptor();
        let approval_label = state.descriptor().mode(approval).map_or("", |entry| entry.label);
        let reading_state = state.reading_state;
        let context_percent = if reading_state { None } else { state.context_percent() };
        let supports = attachments::supports_images(state.agent, model.as_ref());
        let can_send = can_send && state.work_target != WorkTarget::Creating && self.claude_check.is_none() && state.composer_job.is_none() && !state.draft_attachments.iter().any(|file| file.blocked(supports))
            && state.group.as_ref().is_none_or(|group| group.seats.len() >= crate::group::GROUP_MIN);
        let input = self.composer.read(cx);
        let task_ref = input.tokens().first().filter(|span| span.range().start == 0)
            .and_then(|span| slash::plugin_token(span.token()))
            .and_then(|(owner, alias)| crate::extensions::plugin_task::reference(owner, alias));
        let task_only = task_ref.is_some() && input.tokens().first()
            .is_some_and(|span| input.value()[span.range().end..].trim().is_empty());
        let has_text = (!task_only && !input.value().trim().is_empty()) || !state.draft_attachments.is_empty();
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
                    .when(!very_narrow, |this| this.child(approval_label))
                    .child(Icon::new(Lucide::ChevronDown).size(px(14.)).text_color(color(theme::FAINT))),
            )
            .dropdown_menu_with_anchor(Anchor::BottomLeft, {
                let label = state.descriptor().label;
                move |mut menu, _, _| {
                menu = menu.check_side(gpui_kit::component::Side::Right).label(format!("{label} 的权限模式"));
                for entry in descriptor.conversation_modes() {
                    let mode = entry.mode;
                    let session = mode_session.clone();
                    menu = menu.item(
                        PopupMenuItem::element(move |_, _| {
                            h_flex()
                                .gap(px(10.))
                                .items_start()
                                .child(Icon::new(mode_icon(mode)).size(px(16.)).mt(px(2.)).text_color(mode_color_of(mode)))
                                .child(
                                    v_flex()
                                        .child(div().text_size(px(13.5)).child(entry.label))
                                        .child(div().text_size(px(12.)).text_color(color(theme::FAINT)).child(entry.description)),
                                )
                        })
                        .accessibility_label(format!("{}，{}", entry.label, entry.description)).checked(mode == approval)
                        .on_click(move |_, window, cx| {
                            session.update(cx, |session, cx| session.set_approval(mode, cx));
                            window.push_notification(format!("权限模式：{}", entry.label), cx);
                        }),
                    );
                }
                menu.min_w(px(300.))
                }
            });

        let picker_session = session.clone();
        let picker_pane = cx.entity();
        let open_pane = cx.entity().downgrade();
        let picker_width = (self.width - 32.).clamp(370., 660.);
        let attachment_model = model_name.clone();
        let model_picker = if reading_state {
            h_flex()
                .id("model-picker-reading")
                .h(px(28.))
                .flex_none()
                .gap(px(6.))
                .px(px(8.))
                .rounded(px(8.))
                .text_size(px(13.))
                .text_color(color(theme::MUTED))
                .child(running_label("model-status-sweep", "读取中"))
                .into_any_element()
        } else {
            Popover::new("model-picker")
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
                        .id("model-picker-trigger").test_support()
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
                            this.when(show_thinking, |this| this.child(div().flex_none().text_color(color(theme::MUTED)).child(format!("· {}", effort_label(thinking)))))
                                .when_some(model_source, |this, source| {
                                    this.child(div().flex_none().text_size(px(12.)).text_color(color(theme::FAINT)).child(format!("· {source}")))
                                })
                        })
                        .child(Icon::new(if open { Lucide::ChevronUp } else { Lucide::ChevronDown }).size(px(14.)).ml(px(2.)).text_color(color(theme::FAINT)))
                        .into_any_element()
                }))
                .content(move |_, window, cx| model_picker_panel(&picker_session, &picker_pane, picker_width, window, cx))
                .into_any_element()
        };

        let group = state.group.is_some();
        let crew_chip = crate::workspace::crew_chip(&self.workspace, session, cx);
        let (agent_picker, mode_picker, model_picker) = match crew_chip.as_ref().and_then(|chip| chip.role.as_ref()) {
            Some(role) => {
                let (engine, locked, model) = crate::workspace::crew_locks(role, self.width <= 560., cx);
                let mode = if role.access == crate::crew::Access::Inherit { mode_picker.into_any_element() } else { locked };
                (engine, mode, model)
            }
            None => (agent_picker, mode_picker.into_any_element(), model_picker),
        };
        let (plugin_bar, plugin_menu) = composer_plugins::entries(self, state, cx);
        let offers_slash = !group && slash::available(state, cx);
        let attach = Button::new("attach")
            .custom(picker_variant(color(theme::MUTED), cx))
            .size(px(28.))
            .rounded(px(7.))
            .icon(Icon::new(Lucide::Plus))
            .dropdown_menu_with_anchor(Anchor::BottomLeft, {
                let pane = cx.entity_id();
                let target_session = session.entity_id();
                let owner = cx.entity().downgrade();
                let delegate = (!group).then(|| session.clone());
                move |menu, _, _| {
                    let file_owner = owner.clone();
                    let mention_owner = owner.clone();
                    let slash_owner = owner.clone();
                    let menu = match delegate.clone() {
                        Some(session) => menu.item(PopupMenuItem::new("委派给智能体…").icon(Icon::new(Lucide::Users)).on_click(move |_, window, cx| {
                            let session = session.clone();
                            Workspace::with_global(window, cx, move |workspace, window, cx| workspace.crew_picker(session, window, cx));
                        })),
                        None => menu,
                    };
                    let menu = menu.item(PopupMenuItem::new("添加图片或文件").icon(Icon::new(Lucide::Image)).on_click(move |_, window, cx| {
                        let owner = file_owner.clone();
                        window.defer(cx, move |window, cx| { owner.update(cx, |pane, cx| pane.pick_attachments(window, cx)).ok(); });
                    }))
                    .item(PopupMenuItem::new("引用文件").icon(Icon::new(Lucide::AtSign)).on_click(move |_, window, cx| {
                        mention_owner.update(cx, |this, cx| {
                            this.composer.update(cx, |composer, cx| {
                                let before = composer.value();
                                let prefix = if before[..composer.cursor()].ends_with(char::is_whitespace) || composer.cursor() == 0 { "@" } else { " @" };
                                composer.replace(prefix, window, cx);
                                composer.focus(window, cx);
                            });
                            this.update_mention(window, cx);
                        }).ok();
                    }));
                    let menu = if offers_slash {
                        menu.item(PopupMenuItem::new("斜杠命令").icon(Icon::new(Lucide::SquareSlash)).on_click(move |_, window, cx| {
                            let owner = slash_owner.clone();
                            window.defer(cx, move |window, cx| {
                            owner.update(cx, |pane, cx| {
                                pane.composer.update(cx, |composer, cx| {
                                    let end = composer.value().len();
                                    composer.set_selected_range(end..end, cx);
                                    composer.insert("/", window, cx);
                                    composer.focus(window, cx);
                                });
                                pane.update_suggestions(window, cx);
                            }).ok();
                        });
                        }))
                    } else { menu };
                    let menu = Self::composer_menu(menu, &plugin_menu, target_session, &owner);
                    menu.separator()
                    .item(PopupMenuItem::new("在其他项目里新建对话…").icon(Icon::new(Lucide::FolderOpen)).on_click(move |_, window, cx| {
                        Workspace::with_global(window, cx, move |workspace, window, cx| workspace.open_project_into(pane, window, cx));
                    }))
                }
            });

        let send: AnyElement = if busy && (!has_text || state.scheduled_text().is_some()) {
            div()
                .id("stop").test_support().role(Role::Button).aria_label("停止")
                .flex_none()
                .size(px(32.))
                .ml(px(2.))
                .rounded_full()
                .bg(color(theme::TEXT))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .child(div().size(px(10.)).rounded(px(2.)).bg(color(theme::MAIN)))
                .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                .into_any_element()
        } else {
            div()
                .id("send").test_support().role(Role::Button).aria_label(if busy { "加入队列" } else { "发送" })
                .flex_none()
                .size(px(32.))
                .ml(px(2.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(color(if has_text && can_send { theme::ACCENT } else { theme::SEND_DISABLED }))
                .text_color(color(if has_text && can_send { theme::ACCENT_INK } else { theme::SEND_DISABLED_ICON }))
                .when(has_text && can_send, |this| this.cursor_pointer())
                .child(Icon::new(Lucide::ArrowUp).size(px(16.)))
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(if busy { "加入队列 ⏎" } else { "发送 ⏎" }).build(window, cx))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.submit(if busy { Submission::FollowUp } else { Submission::Send }, window, cx);
                    this.focus_input(window, cx);
                }))
                .into_any_element()
        };

        let context = (!empty_thread && !narrow && !group).then(|| {
            let shown = context_percent.map_or(0., |percent| if percent > 0. { percent.max(3.) } else { percent });
            let label = context_label(context_percent);
            let pending = state.context_pending_text();
            let panel_session = session.clone();
            let pane = cx.entity();
            Popover::new("composer-context-panel")
                .anchor(Anchor::BottomRight)
                .appearance(false)
                .trigger_style(StyleRefinement::default().flex_none())
                .trigger(Trigger::new(move |open| {
                    h_flex()
                        .id("composer-context")
                        .flex_none()
                        .h(px(28.))
                        .gap(px(6.))
                        .px(px(6.))
                        .rounded(px(8.))
                        .text_size(px(12.))
                        .text_color(color(if open { theme::TEXT_2 } else { theme::FAINT }))
                        .when(open, |this| this.bg(color(theme::HOVER)))
                        .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT_2)))
                        .cursor_pointer()
                        .when(context_percent.is_none(), |this| {
                            let pending = pending.clone();
                            this.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(pending.clone()).build(window, cx))
                        })
                        .child(ring(shown))
                        .child(label.clone())
                        .into_any_element()
                }))
                .on_open_change({
                let pane = pane.downgrade();
                move |open, window, _| if !open {
                    let pane = pane.clone();
                    window.on_next_frame(move |window, cx| {
                        let _ = pane.update(cx, |pane, cx| {
                            pane.compact_open = false;
                            pane.compact_popover = None;
                            pane.compact_input.update(cx, |input, cx| input.set_value("", window, cx));
                            cx.notify();
                        });
                    });
                }
            })
            .content(move |_, window, cx| context_panel(&panel_session, &pane, window, cx))
        });

        let mono = cx.theme().mono_font_family.clone();
        let command_hint = if let Some((task, label, _)) = &task_ref {
            task_only.then(|| (px(32. + label.chars().map(|c| if c.is_ascii() { 7.1 } else { 14.5 }).sum::<f32>()),
                task.spec.placeholder.clone()))
        } else {
            let value = self.composer.read(cx).value();
            slash::leading(&value, slash::commands(state, cx))
                .filter(|(_, end)| value[*end..].trim().is_empty()
                    && self.composer.read(cx).tokens().first().is_some_and(|span| slash::token_name(span.token()).is_some()))
                .map(|(command, _)| {
                    let hint = match &command.hint {
                        Some(hint) if !command.description.is_empty() => format!("{hint} · {}", command.description),
                        Some(hint) => hint.clone(),
                        None => command.description.clone(),
                    };
                    (px(49. + command.name.chars().count() as f32 * 7.8), hint)
                })
        };
        let mention = self.render_slash(window, cx).or_else(|| self.render_mention(cx));
        let token_hover = self.slash_token_hover;
        let token_shown = self.slash_token_shown;
        let owner = cx.entity().downgrade();
        let hover_owner = owner.clone();
        v_flex()
            .id("project-composer")
            .test_support()
            .track_scroll(&self.composer_bounds)
            .relative()
            .when(self.mention.is_some() || self.slash.is_some(), |el| el.key_context("DolinaMention"))
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| this.move_mention(-1, cx)))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| this.move_mention(1, cx)))
            .capture_action(cx.listener(|this, _: &SuggestionEnter, window, cx| {
                if this.pick_suggestion(None, window, cx) { cx.stop_propagation(); } else { cx.propagate(); }
            }))
            .on_action(cx.listener(|this, _: &MentionAccept, window, cx| {
                if this.slash.as_ref().is_some_and(|menu| menu.selected.is_none()) {
                    cx.propagate();
                } else if !this.pick_suggestion(None, window, cx) {
                    cx.propagate();
                }
            }))
            .capture_action(cx.listener(|this, _: &InputEscape, _, cx| {
                if this.composer.read(cx).is_composing() { cx.propagate(); return; }
                if this.mention.take().is_some() || this.slash.take().is_some() {
                    cx.stop_propagation();
                    cx.notify();
                } else { cx.propagate(); }
            }))
            .w_full()
            .max_w(px(CHAT_WIDTH))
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
            .border_color(color(if composer_focused { theme::COMPOSER_FOCUSED } else { theme::LINE }))
            .when(composer_focused, |this| {
                this.shadow(vec![BoxShadow {
                    color: if theme::is_dark() { alpha(0xffffff, 0.025) } else { theme::shadow(0., 0.03) },
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(4.),
                    inset: false,
                }])
            })
            .on_drag_move(|event: &DragMoveEvent<ExternalPaths>, window, cx| {
                // GPUI's native FileDrop events preserve keyboard modality,
                // which suppresses hit testing for drag-over and drop.
                if window.last_input_was_keyboard() {
                    let movement = event.event.clone();
                    window.defer(cx, move |window, cx| {
                        if window.last_input_was_keyboard() && cx.has_active_drag() {
                            window.dispatch_event(gpui_kit::PlatformInput::MouseMove(movement), cx);
                        }
                    });
                }
            })
            .drag_over::<ExternalPaths>(|style, _, _, _| {
                style.border_color(color(theme::ACCENT)).shadow(vec![BoxShadow::new(
                    px(0.), px(0.), alpha(theme::ACCENT, 0.18),
                ).spread_radius(px(2.))])
            })
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                let Some(session) = this.active_session().map(Entity::downgrade) else { return; };
                cx.stop_propagation();
                Self::add_attachment_paths(session, paths.paths().to_vec(), window, cx);
                this.request_focus(window, cx);
                this.focus_input(window, cx);
            }))
            .children(crew_chip.as_ref().map(|chip| crate::workspace::crew_chip_element(chip, session)))
            .children(self.render_attachments(session, supports, attachment_model, window, cx))
            .children(self.composer_job_row(session, cx))
            .child(div().relative().child(Textarea::new(&self.composer).disabled(self.claude_check.as_ref().is_some_and(|check| &check.session == session)).appearance(false).xsmall()
                .text_size(px(14.5)).line_height(relative(1.6))
                .on_paste({
                    let session = session.downgrade();
                    move |item, window, cx| {
                        let paths = item.entries().iter().filter_map(|entry| match entry {
                            gpui_kit::ClipboardEntry::ExternalPaths(paths) => Some(paths.paths()),
                            _ => None,
                        }).flatten().cloned().collect::<Vec<_>>();
                        if !paths.is_empty() {
                            Self::add_attachment_paths(session.clone(), paths, window, cx);
                            return true;
                        }
                        let Some(image) = item.entries().iter().find_map(|entry| match entry {
                            gpui_kit::ClipboardEntry::Image(image) => Some(image.clone()),
                            _ => None,
                        }) else { return false; };
                        let session = session.clone();
                        window.spawn(cx, async move |cx| {
                            let file = cx.background_spawn(async move { attachments::load_pasted_image(image) }).await;
                            cx.update(|window, cx| match file {
                                Ok(file) => {
                                    let _ = session.update(cx, |session, cx| Self::append_draft_attachments(session, [file], cx));
                                }
                                Err(error) => window.push_notification(format!("无法添加截图：{error}"), cx),
                            }).ok();
                        }).detach();
                        true
                    }
                })
                .token(move |context, window, cx| {
                    let Some(name) = slash::token_name(context.token()) else { return file_reference_label(context).into_any_element(); };
                    if let Some((task, label, icon)) = &task_ref
                        && slash::plugin_token(context.token()) == Some((&task.owner, &task.alias))
                    {
                        return slash::plugin_label(label.clone(), icon.as_deref(), token_hover, context.is_selected())
                            .h(context.line_height()).max_w(context.available_width())
                            .id("composer-plugin-reference").test_support().into_any_element();
                    }
                    let progress = entrance(token_shown, Duration::from_millis(320), window, cx);
                    let cap = (context.available_width() - px(8.)).max(px(24.));
                    h_flex().relative().h(context.line_height()).pr(px(7.)).max_w(context.available_width())
                        .child(slash::chip(name, mono.clone(), true, false, context.is_selected(), token_hover)
                            .max_w(cap).relative().top(px(-14. * (1. - progress))).opacity(progress)
                            .id("composer-command-chip").test_support())
                        .into_any_element()
                })
                .on_token_hover(move |event, _, cx| {
                    if slash::token_name(event.token()).is_some() {
                        let _ = hover_owner.update(cx, |pane, cx| {
                            pane.slash_token_hover = event.is_hovered();
                            cx.notify();
                        });
                    }
                })
                .on_token_click(move |event, window, cx| {
                    if slash::token_name(event.token()).is_none() || event.click().modifiers() != gpui_kit::Modifiers::default() { return; }
                    let remove = event.click().mouse_position().is_some_and(|point| point.x <= event.bounds().origin.x + px(22.));
                    let _ = owner.update(cx, |pane, cx| {
                        let range = event.range();
                        pane.composer.update(cx, |input, cx| {
                            let value = input.value();
                            if remove {
                                let start = value[..range.start].encode_utf16().count();
                                let end = start + value[range].encode_utf16().count();
                                input.replace_text_in_range(Some(start..end), "", window, cx);
                            } else {
                                let before = &value[..range.end];
                                let row = before.bytes().filter(|byte| *byte == b'\n').count() as u32;
                                let column = before.rsplit('\n').next().unwrap_or_default().encode_utf16().count() as u32;
                                input.set_cursor_position(Position::new(row, column), window, cx);
                            }
                            input.focus(window, cx);
                        });
                        if remove { pane.slash_token_hover = false; }
                        cx.notify();
                    });
                }))
                .when_some(command_hint, |editor, (offset, hint)| editor.child(
                    div().absolute().top(px(0.)).h(px(23.2)).left(offset).right(px(4.))
                        .min_w_0().truncate().text_size(px(14.5)).line_height(px(23.2))
                        .text_color(color(theme::FAINT)).child(hint))))
            .child(
                h_flex()
                    .mt(px(4.))
                    .ml(px(-6.))
                    .gap(px(6.))
                    .child(attach)
                    .when(!very_narrow && !group, |bar| bar.child(crate::extensions::settings::session_menu(session, cx)))
                    .child(if group { self.render_members_button(session, cx) } else { agent_picker })
                    .child(if group { self.render_read_only_button(cx) } else { mode_picker })
                    .when(group, |bar| bar.child(crate::extensions::settings::group_session_menu(session, self.width >= 640., window, cx)))
                    .child(div().flex_1().min_w_0())
                    .children(context)
                    .when(!group, |bar| bar.child(model_picker))
                    .children(plugin_bar.into_iter().map(|entry| self.composer_button(session, entry, cx)).collect::<Vec<_>>())
                    .child(send),
            )
            .children(mention)
            .children(self.render_composer_picker(session, window, cx))
            .into_any_element()
    }

    fn render_slash(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.slash.as_ref()?;
        let setup = self.active_session()?.read(cx).agent.setup();
        let name = setup.name;
        let mono = cx.theme().mono_font_family.clone();
        let dark = theme::is_dark();
        let composer = self.composer_bounds.bounds();
        let available_width = if composer.size.width > px(0.) { f32::from(composer.size.width) } else { self.width - 28. };
        let width = (available_width - 16.).clamp(0., 580.);
        let body_height = if composer.top() > px(0.) { (f32::from(composer.top()) - 82.).clamp(54., 300.) } else { 300. };
        let solo = width < 500.;
        let row_height = if solo { 50. } else { 38. };
        let motion = !cx.reduce_motion();
        let entry = entrance(Some(menu.shown).filter(|_| motion), Duration::from_millis(200), window, cx);
        let change = entrance(menu.changed.filter(|_| motion), Duration::from_millis(240), window, cx);
        let selected = menu.selected.and_then(|index| menu.results.get(index));
        let look = slash::look(selected.map_or("", |command| command.name.as_str()));
        let count = menu.results.len();
        let preview_height = body_height.min(238_f32.max(12. + row_height * count as f32));
        let key = |key: &'static str| h_flex().h(px(18.)).min_w(px(18.)).px(px(4.)).justify_center()
            .rounded(px(5.)).bg(color(if dark { 0x2b2b2f } else { 0xececef }))
            .font_family(mono.clone()).text_size(px(11.)).text_color(color(theme::TEXT_2)).child(key);
        let tag = |text: String| div().h(px(21.)).px(px(7.)).rounded(px(6.)).border_1()
            .border_color(if dark { alpha(0xffffff, 0.07) } else { color(0xe6e6ea) })
            .bg(if dark { alpha(0xffffff, 0.05) } else { color(0xf4f4f6) })
            .font_family(mono.clone()).text_size(px(11.5)).text_color(color(theme::TEXT_2)).child(text);
        let header = h_flex().flex_none().h(px(34.)).px(px(14.)).gap(px(8.)).border_b_1()
            .border_color(color(theme::LINE_SOFT)).text_size(px(12.)).text_color(color(theme::MUTED))
            .child(agents::mark(setup, 14.)).child(format!("{name} 的命令"))
            .child(div().flex_1())
            .when(count > 0, |row| row.child(div().text_color(color(theme::FAINT))
                .child(if menu.query.is_empty() { format!("{count} 个") } else { format!("匹配 {count} 个") })));
        let list = v_flex().id("slash-command-items").relative().min_w_0().min_h_0().flex_shrink_0()
            .when(solo, |list| list.w_full()).when(!solo, |list| list.w(px(264.))).max_h(px(body_height))
            .p(px(6.)).overflow_y_scroll().track_scroll(&menu.scroll)
            .child(div().absolute().left(px(6.)).right(px(6.))
                .top(px(6. + row_height * menu.position(change).unwrap_or_default())).h(px(row_height))
                .rounded(px(9.)).border_1().border_color(alpha(look.hue, 0.22)).bg(alpha(look.hue, 0.12))
                .opacity(if selected.is_none() { 0. } else if menu.from.is_none() { change } else { 1. })
                .child(div().absolute().left(px(0.)).top(px(8.)).bottom(px(8.)).w(px(2.5))
                    .rounded_full().bg(look.ink)))
            .when(count == 0, |list| list.child(div().py(px(22.)).px(px(12.)).text_center().text_size(px(13.))
                .text_color(color(theme::FAINT)).child(format!("没有匹配 /{} 的命令", menu.query))))
            .children(menu.results.iter().enumerate().map(|(index, command)| {
                let picked = menu.selected == Some(index);
                let look = slash::look(&command.name);
                let row_entry = entrance(Some(menu.shown + Duration::from_millis(50 + 24 * index.min(12) as u64))
                    .filter(|_| motion), Duration::from_millis(340), window, cx).max(0.);
                let hot = if picked { change } else { 0. };
                let highlight = (!menu.query.is_empty()).then(|| command.name.to_lowercase().find(&menu.query)).flatten()
                    .map(|at| at..at + menu.query.len()).filter(|range| command.name.get(range.clone()).is_some());
                let title = gpui_kit::StyledText::new(command.name.clone()).with_highlights(highlight.map(|range| (
                    range, gpui_kit::HighlightStyle { color: Some(color(theme::ACCENT_TEXT)), ..Default::default() },
                )));
                h_flex().id(("slash-command", index)).test_support().role(Role::Button)
                    .aria_label(format!("/{}：{}", command.name, command.description))
                    .relative().top(px(8. * (1. - row_entry))).opacity(row_entry)
                    .h(px(row_height)).flex_none().pl(px(10.)).pr(px(8.)).gap(px(10.)).rounded(px(9.)).cursor_pointer()
                    .on_mouse_move(cx.listener(move |this, event: &gpui_kit::MouseMoveEvent, _, cx| {
                        if let Some(menu) = &mut this.slash && menu.pointer != Some(event.position) {
                            menu.pointer = Some(event.position);
                            if menu.selected != Some(index) {
                                menu.select(index, false);
                                cx.notify();
                            }
                        }
                    }))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(move |this, _, window, cx| { this.pick_suggestion(Some(index), window, cx); }))
                    .child(h_flex().flex_none().size(px(26.)).justify_center()
                        .rounded(px(8.)).border_1().border_color(alpha(look.hue, 0.16 + 0.22 * hot))
                        .bg(alpha(look.hue, 0.12 + 0.12 * hot)).text_color(look.ink)
                        .when(hot > 0., |tile| tile.shadow(vec![BoxShadow { color: alpha(look.hue, 0.28 * hot),
                            offset: point(px(0.), px(4.)), blur_radius: px(14.), spread_radius: px(0.), inset: false }]))
                        .child(Icon::new(look.icon).size(px(14. + hot))))
                    .child(v_flex().flex_1().min_w_0().gap(px(1.))
                        .child(h_flex().min_w_0().gap(px(7.)).font_family(mono.clone())
                            .child(div().min_w_0().truncate().text_size(px(13.))
                                .text_color(color(if picked { theme::TEXT } else { theme::TEXT_2 })).child(title))
                            .when_some(command.hint.clone(), |row, hint| row.child(
                                div().min_w_0().truncate().text_size(px(11.)).text_color(color(theme::FAINT)).child(hint))))
                        .when(solo, |column| column.child(div().truncate().text_size(px(12.))
                            .text_color(color(theme::MUTED)).child(command.description.clone()))))
            }));
        let preview = v_flex().id("slash-preview").test_support().flex_1().min_w_0().h(px(preview_height)).overflow_y_scroll().border_l_1()
            .border_color(color(theme::LINE_SOFT)).px(px(18.)).pt(px(18.)).pb(px(16.))
            .child(v_flex().flex_none().relative().top(px(5. * (1. - change))).opacity(change)
                .child(h_flex().size(px(42.)).justify_center().rounded(px(12.)).border_1()
                    .border_color(alpha(look.hue, 0.36)).text_color(look.ink)
                    .bg(linear_gradient(145., linear_color_stop(alpha(look.hue, 0.38), 0.),
                        linear_color_stop(alpha(look.hue, 0.1), 1.)))
                    .shadow(vec![BoxShadow { color: alpha(look.hue, 0.22), offset: point(px(0.), px(10.)),
                        blur_radius: px(26.), spread_radius: px(0.), inset: false }])
                    .child(Icon::new(look.icon).size(px(20.))))
                .when_some(selected, |column, command| {
                    let kind = if command.name.starts_with("skill:") { "技能" } else { "命令" };
                    let hint = command.hint.as_deref().unwrap_or_default();
                    let args: Vec<_> = hint.trim_matches(['[', ']']).split('|').map(str::trim).filter(|arg| !arg.is_empty()).collect();
                    column.child(h_flex().mt(px(12.)).gap(px(8.))
                        .child(div().min_w_0().truncate().font_family(mono.clone()).text_size(px(15.)).font_weight(FontWeight::MEDIUM)
                            .text_color(color(theme::TEXT)).child(command.name.clone()))
                        .child(h_flex().flex_none().h(px(18.)).px(px(6.)).rounded(px(5.)).text_size(px(11.))
                            .bg(alpha(look.hue, 0.12)).text_color(look.ink).child(kind)))
                    .child(div().mt(px(6.)).text_size(px(12.5)).line_height(relative(1.55))
                        .text_color(color(theme::TEXT_2)).child(command.description.clone()))
                    .when(!args.is_empty(), |column| column
                        .child(div().mt(px(14.)).text_size(px(11.5)).text_color(color(theme::FAINT))
                            .child(if hint.starts_with('[') { "可选参数" } else { "参数" }))
                        .child(h_flex().flex_wrap().mt(px(6.)).gap(px(5.)).children(args.into_iter().map(|arg| tag(arg.to_owned())))))
                    .child(h_flex().mt(px(14.)).px(px(10.)).py(px(7.)).gap(px(7.)).rounded(px(8.))
                        .bg(if dark { alpha(0, 0.22) } else { color(0xf6f6f8) })
                        .font_family(mono.clone()).text_size(px(12.))
                        .child(div().min_w_0().truncate().text_color(look.ink).child(format!("/{}", command.name)))
                        .when(!hint.is_empty(), |row| row.child(div().min_w_0().truncate().text_color(color(theme::MUTED)).child(hint.to_owned()))))
                })
                .when(selected.is_none(), |column| column
                    .child(div().mt(px(12.)).text_size(px(13.)).text_color(color(theme::TEXT_2))
                        .child(if count > 0 { format!("{name} 提供 {count} 个命令") } else { "换个关键词试试".into() }))
                    .child(div().mt(px(6.)).text_size(px(12.5)).line_height(relative(1.55)).text_color(color(theme::MUTED))
                        .child("用方向键或鼠标挑一个，回车填入草稿。命令在你发送时才运行。"))));
        let footer = h_flex().flex_none().h(px(32.)).px(px(14.)).gap(px(12.)).border_t_1()
            .border_color(color(theme::LINE_SOFT)).text_size(px(11.5)).text_color(color(theme::FAINT))
            .when(count > 0, |row| row
                .child(h_flex().flex_none().gap(px(5.)).child(key("↑")).child(key("↓")).child("选择"))
                .child(h_flex().flex_none().gap(px(5.)).child(key("↵")).child("填入")))
            .child(h_flex().flex_none().gap(px(5.)).child(key("esc")).child("关闭"))
            .child(div().flex_1().min_w_0().truncate().text_right().child("只填入草稿，发送时才运行"));
        let body = v_flex().id("slash-command-menu").test_support().relative()
            .top(px(8. * (1. - entry))).opacity(entry).w(px(width)).max_w_full()
            .rounded(px(14.)).border_1().border_color(color(if dark { 0x38383e } else { 0xe3e3e8 })).overflow_hidden()
            .bg(linear_gradient(180., linear_color_stop(color(if dark { 0x262629 } else { 0xffffff }), 0.),
                linear_color_stop(color(if dark { 0x1f1f22 } else { 0xffffff }), 1.)))
            .shadow(vec![BoxShadow { color: theme::shadow(0.55, 0.14), offset: point(px(0.), px(24.)),
                blur_radius: px(60.), spread_radius: px(0.), inset: false }])
            .child(gpui_kit::svg().path(crate::assets::COMMAND_GLOW).absolute()
                .top(px(0.)).right(px(0.)).w(px(190.)).h(px(150.)).text_color(alpha(look.hue, 0.22)))
            .child(header)
            .child(h_flex().items_start().child(list).when(!solo, |row| row.child(preview.self_stretch())))
            .child(footer);
        Some(div().absolute().left(px(8.)).right(px(8.)).bottom(relative(1.)).mb(px(6.)).child(body).into_any_element())
    }

    /// 「正在操作 · 应用」 with 「停止控制」, while the agent is using an app.
    fn render_computer_bar(&self, session: &Entity<Session>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = session.read(cx);
        if state.status() == Status::Idle {
            return None;
        }
        let app = state.computer_app()?.to_owned();
        let stop = session.clone();
        Some(h_flex().id("computer-bar").test_support().w_full().max_w(px(CHAT_WIDTH)).mx_auto().mb(px(8.))
            .h(px(36.)).gap(px(8.)).pl(px(12.)).pr(px(5.)).rounded(px(11.))
            .bg(color(theme::QUEUE)).border_1().border_color(color(theme::LINE_SOFT))
            .text_size(px(13.)).text_color(color(theme::TEXT_2))
            .child(div().size(px(7.)).flex_none().rounded_full().bg(color(theme::ACCENT)))
            .child(div().flex_none().child("正在操作"))
            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis()
                .text_color(color(theme::TEXT)).child(app))
            .child(Button::new("stop-computer").small().icon(Lucide::Square).label("停止控制")
                .on_click(move |_, _, cx| stop.update(cx, |session, cx| session.stop_computer(cx))))
            .into_any_element())
    }

    fn render_plan_bar(&self, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let plan = session.read(cx).plan.as_ref()?;
        let exit = plan.leaving.map_or(0., |time| entrance(Some(time), Duration::from_millis(240), window, cx));
        if exit >= 1. { return None; }
        let entry = entrance(Some(plan.shown), Duration::from_millis(250), window, cx);
        let expanded = entrance(plan.toggled, Duration::from_millis(260), window, cx);
        let height = if plan.opened { expanded } else { 1. - expanded };
        let row_motion = entrance(plan.changed, Duration::from_millis(220), window, cx);
        let progress = entrance(plan.changed, Duration::from_millis(450), window, cx);
        let count = plan.todos.iter().filter(|todo| todo.status == TodoStatus::Done).count();
        let total = plan.todos.len();
        let share = (plan.previous_count as f32 + (count as f32 - plan.previous_count as f32) * progress) / total as f32;
        let now = plan.todos.iter().find(|todo| todo.status == TodoStatus::InProgress)
            .or_else(|| plan.todos.iter().find(|todo| todo.status == TodoStatus::Pending))
            .map_or("全部完成", |todo| todo.text.as_str()).to_owned();
        let target = session.clone();
        let key_target = session.clone();
        let cap = f32::from(window.viewport_size().height) * 0.38;
        Some(v_flex().w_full().max_w(px(CHAT_WIDTH)).mx_auto().mb(px(8.)).relative()
            .top(px(8. * (1. - entry) + 6. * exit)).opacity(entry * (1. - exit))
            .bg(color(theme::QUEUE)).rounded(px(11.)).border_1().border_color(color(theme::LINE_SOFT)).overflow_hidden()
            .when(height > 0., |row| row.child(div().id("plan-todos").max_h(px(cap.min(16. + total as f32 * 32.) * height))
                .overflow_y_scroll().opacity(height).border_b_1().border_color(color(theme::LINE_SOFT))
                .px(px(11.)).pt(px(9.)).pb(px(6.)).child(timeline::todo_list(&plan.todos, &plan.changed_rows, row_motion))))
            .child(h_flex().id("plan-bar").test_support().role(Role::Button)
                .aria_label(format!("计划 {count}/{total} · {now}，{}", if plan.opened { "收起计划" } else { "展开计划" }))
                .track_focus(&self.plan_focus).tab_index(if plan.leaving.is_some() { -1 } else { 0 })
                .h(px(32.)).gap(px(8.)).pl(px(12.)).pr(px(10.)).rounded(px(10.)).text_size(px(13.)).cursor_pointer()
                .text_color(color(theme::TEXT_2))
                .focus_visible(|row| row.bg(color(theme::HOVER)))
                .on_click(move |_, _, cx| target.update(cx, |session, cx| session.toggle_plan_bar(cx)))
                .on_key_down(move |event, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        key_target.update(cx, |session, cx| session.toggle_plan_bar(cx));
                        cx.stop_propagation();
                    }
                })
                .child(progress_ring(share, 12., color(if count == total { theme::GREEN } else { theme::ACCENT }), true))
                .child("计划")
                .child(div().flex_none().text_size(px(12.)).text_color(color(theme::FAINT)).child(format!("{count}/{total}")))
                .child(div().flex_none().text_size(px(12.)).text_color(color(theme::FAINT)).child("·"))
                .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis()
                    .relative().top(px((1. - row_motion) * 5.)).opacity(row_motion).text_color(color(theme::TEXT)).child(now))
                .child(Icon::new(if plan.opened { Lucide::ChevronDown } else { Lucide::ChevronUp }).size(px(14.)).text_color(color(theme::FAINT))))
            .into_any_element())
    }

    fn render_mention(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.mention.as_ref()?;
        let directories = self.mention_roots.len();
        let people = menu.members.len();
        let header = |text: String| div().px(px(10.)).pt(px(6.)).pb(px(4.)).text_size(px(12.)).text_color(color(theme::FAINT)).child(text);
        let body = v_flex().id("file-mention-menu").w(px(480.)).max_w(relative(1.)).p(px(6.)).rounded(px(12.))
            .bg(color(theme::MENU)).border_1().border_color(color(theme::MENU_BORDER))
            .shadow(vec![BoxShadow { color: theme::shadow(0.45, 0.12), offset: point(px(0.), px(18.)), blur_radius: px(40.), spread_radius: px(0.), inset: false }])
            .text_color(color(theme::TEXT_2))
            .when(people > 0, |body| body.child(header("单独聊 · 在右侧打开这一位".into()))
                .children(menu.members.iter().enumerate().map(|(i, who)| {
                    let mark = match who.kind() {
                        Some(agent) => agents::mark(agent.setup(), 16.),
                        None => div().size(px(16.)).flex_none().rounded(px(5.)).bg(color(theme::RAISED_2)),
                    };
                    h_flex().id(("mention-member", i)).role(Role::Button).aria_label(format!("单独聊：{}", who.label()))
                        .min_h(px(32.)).flex_none().px(px(10.)).gap(px(10.)).rounded(px(8.))
                        .text_size(px(13.5)).cursor_pointer().hover(|row| row.bg(color(theme::MENU_HOVER)))
                        .when(i == menu.selected, |row| row.bg(color(theme::MENU_HOVER)))
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |this, _, window, cx| { this.pick_mention(Some(i), window, cx); }))
                        .child(mark)
                        .child(div().flex_none().text_color(color(theme::TEXT)).child(who.agent_name().to_owned()))
                        .child(div().flex_1())
                        .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(12.)).text_color(color(theme::FAINT))
                            .child(who.name.clone()))
                })))
            .when(!menu.crew.is_empty(), |body| body.child(header("交给智能体 · 结果回到这里".into()))
                .children(menu.crew.iter().enumerate().map(|(index, hit)| {
                    let index = index + people;
                    h_flex().id(("mention-crew", index)).role(Role::Button).aria_label(format!("交给 {}", hit.name))
                        .min_h(px(32.)).flex_none().px(px(10.)).gap(px(10.)).rounded(px(8.))
                        .text_size(px(13.5)).cursor_pointer().hover(|row| row.bg(color(theme::MENU_HOVER)))
                        .when(index == menu.selected, |row| row.bg(color(theme::MENU_HOVER)))
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |this, _, window, cx| { this.pick_mention(Some(index), window, cx); }))
                        .child(crate::workspace::crew_mark(&hit.mark))
                        .child(div().flex_none().text_color(color(theme::TEXT)).child(hit.name.clone()))
                        .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(12.)).text_color(color(theme::FAINT))
                            .child(hit.sub.clone()))
                })))
            .when(!menu.knowledge.is_empty(), |body| body.child(header("引用知识库".into()))
                .children(menu.knowledge.iter().enumerate().map(|(index, base)| {
                    let index = index + people + menu.crew.len();
                    h_flex().id(("mention-knowledge", index)).role(Role::Button).aria_label(format!("引用知识库 {}", base.name))
                        .min_h(px(32.)).gap(px(9.)).px(px(10.)).rounded(px(8.)).cursor_pointer()
                        .hover(|row| row.bg(color(theme::MENU_HOVER)))
                        .when(index == menu.selected, |row| row.bg(color(theme::MENU_HOVER)))
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |this, _, window, cx| { this.pick_mention(Some(index), window, cx); }))
                        .child(Icon::new(Lucide::FileText).size(px(14.))).child(base.name.clone())
                })))
            .when(menu.knowledge.is_empty() && people == 0 || directories > 0, |body| body.child(header(format!("引用文件 · 在 {directories} 个目录里找"))))
            .when(menu.results.is_empty() && menu.knowledge.is_empty() && (people == 0 || directories > 0), |body| body.child(div().p(px(10.)).text_size(px(13.)).text_color(color(theme::FAINT))
                .child(if directories == 0 { "这个对话还没关联项目，先选一个项目" }
                    else if self.mention_scan.is_some() { "正在查找文件…" } else { "没有匹配的文件" })))
            .child(v_flex().id("file-mention-items").max_h(px(256.)).overflow_y_scroll().children(menu.results.iter().enumerate().map(|(i, file)| {
                let i = i + menu.before();
                h_flex().id(("mention-file", i)).role(Role::Button)
                    .aria_label(format!("{}, {}", file.relative.display(), file.root.display()))
                    .min_h(px(32.)).flex_none().px(px(10.)).gap(px(10.)).rounded(px(8.))
                    .text_size(px(13.5)).cursor_pointer().hover(|row| row.bg(color(theme::MENU_HOVER)))
                    .when(i == menu.selected, |row| row.bg(color(theme::MENU_HOVER)))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(move |this, _, window, cx| { this.pick_mention(Some(i), window, cx); }))
                    .child(Icon::new(Lucide::File).size(px(14.)).text_color(color(theme::MUTED)))
                    .child(div().max_w(relative(0.50)).overflow_hidden().whitespace_nowrap().text_ellipsis()
                        .text_color(color(theme::TEXT)).child(file.name()))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis()
                        .font_family("IBM Plex Mono").text_size(px(12.)).text_color(color(theme::FAINT))
                        .child(file.relative.parent().map(|p| p.display().to_string()).unwrap_or_default()))
                    .child(h_flex().gap(px(5.)).min_w_0().max_w(relative(0.40)).text_size(px(12.)).text_color(color(theme::MUTED))
                        .child(Icon::new(Lucide::Folder).size(px(12.)).flex_none())
                        .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(store::project_name(&file.root))))
            })));
        Some(div().absolute().left(px(8.)).right(px(8.)).bottom(relative(1.)).mb(px(6.))
            .child(body.with_animation("mention-enter",
                gpui_kit::Animation::new(Duration::from_millis(160)), |body, t| body.opacity(t).relative().top(px(-4. * (1. - t)))))
            .into_any_element())
    }

    fn render_queue(&self, session: &Entity<Session>, tuck: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        use gpui_kit::TestSupportExt as _;

        let state = session.read(cx);
        let queue = &state.state().queue;
        let cancelable = state.cancelable_follow_ups();
        let paused = state.follow_ups_paused();
        let recovered = state.restored_queue();
        let can_steer = state.can_steer() && !recovered;
        let resumed = session.clone();
        let can_edit = self.composer.read(cx).value().trim().is_empty() && state.draft_attachments.is_empty();
        let owned_head = state.follow_ups().next().map(|(id, _)| id);
        let queued: Vec<_> = state.scheduled_text().map(|text| (text, None, false, false, true)).into_iter()
            .chain(queue.steering.iter().map(|text| (text.as_str(), None, false, true, false)))
            .chain(queue.follow_up.iter().enumerate().map(|(index, text)| (text.as_str(), cancelable.get(index).copied(), false, false, false)))
            .chain(state.follow_ups().map(|(id, text)| (text, Some(id), true, false, false)))
            .collect();
        if queued.is_empty() { return None; }
        let owner = cx.entity().downgrade();
        let reduce_motion = cx.reduce_motion();
        Some(div().w_full().max_w(px(CHAT_WIDTH)).mx_auto().px(px(14.)).mb(px(if tuck { -14. } else { 8. }))
            .child(v_flex().id("queue-tray").test_support()
                .px(px(6.)).pt(px(4.)).pb(px(if tuck { 18. } else { 4. }))
                .rounded_t(px(16.)).when(!tuck, |tray| tray.rounded_b(px(12.)))
                .border_1().when(tuck, |tray| tray.border_b_0()).border_color(color(theme::LINE))
                .bg(color(theme::QUEUE_TRAY))
                .when(recovered, |tray| tray.child(h_flex().id("recovered-queue").test_support()
                    .flex_wrap().min_h(px(30.)).px(px(8.)).gap(px(8.))
                    .text_size(px(12.)).text_color(color(theme::TEXT_2))
                    .child(Icon::new(Lucide::Pause).size(px(12.)))
                    .child(div().flex_1().child(format!("已恢复 {} 条未发消息 · 不会自动发送", state.follow_ups().count())))
                    .child(Button::new("resume-recovered-queue").small().label("继续发送")
                        .disabled(!state.has_sendable_follow_up())
                        .on_click(move |_, _, cx| resumed.update(cx, |state, cx| state.set_follow_ups_paused(false, cx))))))
                .when(paused && !recovered, |tray| tray.child(h_flex().h(px(26.)).px(px(8.)).gap(px(6.))
                    .text_size(px(12.)).text_color(color(theme::FAINT))
                    .child(Icon::new(Lucide::Pause).size(px(12.)))
                    .child("已暂停排队 · 这一轮结束后不会自动发送")))
                .children(queued.into_iter().enumerate().map(|(index, (text, cancel_id, owned, steer, global))| {
                    let uncertain = owned && cancel_id.is_some_and(|id| state.uncertain_message(id));
                    let cancel_session = session.clone();
                    let steer_session = session.clone();
                    let owner = owner.clone();
                    let menu_session = session.clone();
                    let (body, files) = attachments::split(text);
                    let has_files = !files.is_empty();
                    let row_id = (if owned { "own-queued" } else { "driver-queued" }, cancel_id.unwrap_or(index as u64) as usize);
                    let row = h_flex().id(row_id).test_support().min_h(px(34.)).gap(px(8.)).pl(px(8.)).pr(px(2.))
                        .when(has_files, |row| row.py(px(5.)))
                        .when(index > 0, |row| row.border_t_1().border_color(color(theme::LINE)))
                        .text_size(px(13.)).text_color(color(theme::MUTED))
                        .child(Icon::new(if steer { Lucide::Zap } else if global { Lucide::Clock } else { Lucide::ListEnd })
                            .size(px(14.)).flex_none().text_color(color(theme::FAINT)))
                        .when(global || steer, |row| row.child(if global { "等待并发名额" } else { "引导中" }))
                        .child(v_flex().flex_1().min_w_0().gap(px(4.))
                            .text_color(color(if paused && owned { theme::MUTED } else { theme::TEXT }))
                            .when(uncertain, |column| column.child(div().text_size(px(11.)).text_color(color(theme::ACCENT_TEXT))
                                .child("发送结果未知 · 先核对对话，可编辑后重发")))
                            .when(!body.trim().is_empty(), |column| column.child(
                                crate::message_refs::body(body, state.extension_overrides.task.as_ref(), &state.cwd, &self.mention_files, true,
                                    slash::commands(state, cx), cx.theme().mono_font_family.clone())))
                            .when(has_files, |column| column.child(attachments::queue_tiles(files))))
                        .when_some(cancel_id.filter(|_| owned && can_steer && !uncertain), |row, id| row.child(
                            h_flex().id(("queue-steer", id)).test_support().h(px(26.)).px(px(8.)).gap(px(5.)).rounded(px(7.)).flex_none()
                                .role(Role::Button).aria_label("引导").tab_index(0).cursor_pointer()
                                .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT)))
                                .focus_visible(|style| style.bg(color(theme::MENU_HOVER)).text_color(color(theme::TEXT)))
                                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("立即发给正在运行的 Agent").build(window, cx))
                                .child(Icon::new(Lucide::CornerDownRight).size(px(14.))).child("引导")
                                .on_click(move |_, _, cx| steer_session.update(cx, |state, cx| state.steer_follow_up(id, cx))),
                        ))
                        .when_some(cancel_id, |row, id| row.child(
                            icon_button((if owned { "cancel-follow-up" } else { "cancel-queued" }, id), if owned { Lucide::Trash } else { Lucide::X }, 26.)
                                .test_support().role(Role::Button).aria_label(if owned { "删除排队消息" } else { "取消排队" }).tab_index(0)
                                .focus_visible(|style| style.bg(color(theme::MENU_HOVER)).text_color(color(theme::TEXT)))
                                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(if owned { "删除" } else { "取消排队" }).build(window, cx))
                                .on_click(move |_, _, cx| cancel_session.update(cx, |state, cx| {
                                    if owned { state.cancel_follow_up(id, cx); } else { state.cancel_queued(id, cx); }
                                })),
                        ))
                        .when_some(cancel_id.filter(|_| owned), |row, id| row.child(
                            div().id(("queue-more", id)).test_support().flex_none().child(
                            Button::new(("queue-menu-trigger", id)).ghost().size(px(26.)).rounded(px(7.))
                                .icon(Icon::new(Lucide::Ellipsis)).tooltip("更多操作")
                                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                                    let edit_owner = owner.clone();
                                    let edit_session = menu_session.clone();
                                    let priority_session = menu_session.clone();
                                    let pause_session = menu_session.clone();
                                    let edit_item = if can_edit { PopupMenuItem::new("编辑消息") }
                                        else { queue_menu_item("编辑消息", "先发送或清空输入框") };
                                    let mut menu = menu.min_w(px(220.)).item(edit_item
                                        .icon(Icon::new(Lucide::Pencil)).disabled(!can_edit).on_click(move |_, window, cx| {
                                            let owner = edit_owner.clone();
                                            let session = edit_session.clone();
                                            window.defer(cx, move |window, cx| {
                                                owner.update(cx, |pane, cx| {
                                                    if pane.active_session() != Some(&session) || !pane.composer.read(cx).value().trim().is_empty()
                                                        || !session.read(cx).draft_attachments.is_empty() { return; }
                                                    if let Some(text) = session.update(cx, |state, cx| state.take_follow_up(id, cx)) {
                                                        pane.restore_draft(&text, window, cx);
                                                        pane.composer.update(cx, |composer, cx| {
                                                            let value = composer.value();
                                                            let line = value.bytes().filter(|byte| *byte == b'\n').count() as u32;
                                                            let column = value.rsplit('\n').next().unwrap_or("").encode_utf16().count() as u32;
                                                            composer.set_cursor_position(Position::new(line, column), window, cx);
                                                        });
                                                        pane.focus_input(window, cx);
                                                    }
                                                }).ok();
                                            });
                                        }));
                                    if owned_head != Some(id) {
                                        menu = menu.item(PopupMenuItem::new("移到最前").icon(Icon::new(Lucide::ArrowUpToLine))
                                            .on_click(move |_, _, cx| priority_session.update(cx, |state, cx| state.prioritize_follow_up(id, cx))));
                                    }
                                    let pause = if paused { queue_menu_item("恢复排队", "按队列顺序继续发送") }
                                        else { queue_menu_item("暂停排队", "这一轮结束后先不发送") };
                                    if recovered { menu } else { menu.separator().item(pause
                                        .icon(Icon::new(if paused { Lucide::ListEnd } else { Lucide::Pause }))
                                        .on_click(move |_, _, cx| pause_session.update(cx, |state, cx| state.set_follow_ups_paused(!paused, cx)))) }
                                })),
                        ));
                    if owned && !reduce_motion {
                        row.with_animation(("queued-enter", row_id.1), gpui_kit::Animation::new(Duration::from_millis(250)), |row, t| {
                            let shown = 1. - (1. - t).powi(4);
                            row.relative().top(px(8. * (1. - shown))).opacity(shown)
                        }).into_any_element()
                    } else { row.into_any_element() }
                })))
            .into_any_element())
    }

    fn render_dock(&self, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let delegate = session.read(cx).request_owner();
        let state = delegate.map_or(session, |(_, member)| member).read(cx);
        let extension = state.extension_prompt().cloned();
        let pending = state.pending().filter(|_| extension.is_none());
        if extension.is_none() && pending.is_none() {
            return None;
        }
        let options = self.dock_options(cx);
        let command_offer = match &pending {
            Some(Pending::Approval { tool, .. }) => state.command_offer(tool),
            _ => None,
        };
        let scope_hint: Option<SharedString> = if extension.as_ref().is_some_and(|p| p.member_tests.is_some()) {
            Some("仅限本项目的隔离目录。测试命令变化时再询问，可随时撤回。".into())
        } else if let Some(offer) = &command_offer {
            Some(match offer.names() {
                Some(names) => format!("仅限本对话和当前目录。以 {names} 开头的命令都会直接运行，参数和脚本不同也不再询问，可随时撤回。").into(),
                None => "仅限当前目录。参数或脚本内容变化时再询问，可随时撤回。".into(),
            })
        } else { None };
        let mono = cx.theme().mono_font_family.clone();
        let saying = self.dock.saying;
        let selected = self.dock.selected;

        let (glyph, title, body, method, deadline): (Lucide, SharedString, Option<AnyElement>, Option<QuestionKind>, Option<Instant>) = match (&extension, &pending) {
            (Some(prompt), _) if prompt.app.is_some() => {
                let app = prompt.app.as_ref().unwrap();
                let setup = state.agent.setup();
                let via = h_flex().flex_wrap().gap(px(6.)).ml(px(4.)).mb(px(2.)).text_size(px(12.)).text_color(color(theme::MUTED))
                    .child(agents::mark(setup, 16.))
                    .child(format!("{} 想在这段对话里使用你电脑上的应用", setup.name));
                let card = h_flex().id("computer-app-request").test_support().mt(px(12.)).gap(px(12.)).px(px(12.)).py(px(10.))
                    .rounded(px(11.)).bg(color(theme::FIELD)).border_1().border_color(color(theme::LINE_SOFT))
                    .child(crate::extensions::settings::app_icon(&app.bundle_id, 32.))
                    .child(v_flex().min_w_0().gap(px(2.))
                        .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).text_color(color(theme::TEXT)).child(app.name.clone()))
                        .child(div().text_size(px(12.5)).line_height(relative(1.5)).text_color(color(theme::MUTED))
                            .child(format!("允许后，{} 能看到「{}」的窗口内容，并在里面点击和输入。随时可以停止控制。", setup.name, app.name))));
                let body = v_flex().mt(px(4.)).child(via).child(card);
                (Lucide::Monitor, format!("允许操作「{}」吗？", app.name).into(), Some(body.into_any_element()), None, None)
            }
            (Some(prompt), _) => {
                let setup = state.agent.setup();
                let single = prompt.member_tests.is_none() && state.agent == AgentKind::Pi && !state.mcp_prompt_asked_by_agent(prompt.id);
                let via = h_flex().flex_wrap().gap(px(6.)).ml(px(4.)).mb(px(2.)).text_size(px(12.)).text_color(color(theme::MUTED))
                    .child(agents::mark(setup, 16.))
                    .child(match prompt.source.as_deref().filter(|_| prompt.category.is_some()) {
                        Some(plugin) => format!("{} 要调用插件 {plugin} 的", setup.name),
                        None => format!("{} 要调用本机 MCP 服务", setup.name),
                    })
                    .child(div().font_family(mono.clone()).text_color(color(theme::TEXT_2))
                        .child(if prompt.category.is_some() && prompt.source.is_some() { prompt.tool.clone() } else { prompt.server.clone() }))
                    .child(if let Some(cat)=&prompt.category { cat.explanation() }else if single { format!("· 会改动数据 · 选一次就好，{} 不会再单独问你", setup.name) } else { "· 会改动数据".to_owned() });
                let target = div().id("mcp-approval-preview").test_support().mt(px(12.)).px(px(12.)).py(px(9.)).rounded(px(11.))
                    .max_h(px(145.)).overflow_y_scroll().bg(color(theme::FIELD)).border_1().border_color(color(theme::LINE_SOFT))
                    .font_family(mono.clone()).text_size(px(13.)).child(prompt.preview.clone());
                let body = v_flex().mt(px(4.)).child(via).child(target);
                let title = prompt.title.clone().unwrap_or_else(|| format!("允许 {} 执行 {}？",prompt.server,prompt.tool));
                (Lucide::ShieldCheck, title.into(), Some(body.into_any_element()), None, None)
            }
            (None, None) => return None,
            (None, Some(pending)) => match pending {
            Pending::Approval { tool, .. } if tool.approval_prompt.is_some() => {
                let prompt = tool.approval_prompt.as_ref().unwrap();
                let command = tool.name == "bash" && !prompt.target.is_empty();
                let target = if prompt.target.is_empty() && tool.name == "fileChange" {
                    tool.input["paths"].as_array().into_iter().flatten().filter_map(|path| path.as_str()).collect::<Vec<_>>().join("
")
                } else { prompt.target.clone() };
                let multiline = command && scope_hint.is_some() && target.contains('\n');
                let body = v_flex().when(multiline, |r| r.child(h_flex().id("approval-script").test_support()
                    .mt(px(12.)).gap(px(8.)).px(px(12.)).py(px(9.)).rounded(px(11.)).bg(color(theme::FIELD))
                    .items_start().max_h(px(130.)).overflow_y_scroll().border_1().border_color(color(theme::LINE_SOFT))
                    .font_family(mono.clone()).text_size(px(13.)).line_height(relative(1.6))
                    .child(div().text_color(color(theme::ACCENT)).child("$"))
                    .child(div().flex_1().min_w_0().child(target.clone()))))
                    .when(!multiline && !target.is_empty(), |r| r.child(h_flex()
                    .mt(px(12.)).gap(px(8.)).px(px(12.)).py(px(9.)).rounded(px(11.)).bg(color(theme::FIELD))
                    .border_1().border_color(color(theme::LINE_SOFT)).font_family(mono.clone()).text_size(px(13.))
                    .when(command, |r| r.child(div().text_color(color(theme::ACCENT)).child("$"))
                        .child(div().flex_1().min_w_0().child(Input::new(&self.dock_command).readonly(true).appearance(false))))
                    .when(!command, |r| r.child(div().min_w_0().max_h(px(100.)).overflow_hidden().child(target)))))
                    .when(!prompt.detail.is_empty(), |r| r.child(div().mt(px(4.)).ml(px(4.))
                        .text_size(px(13.)).line_height(relative(1.55)).text_color(color(theme::MUTED)).child(prompt.detail.clone())));
                (Lucide::ShieldCheck, prompt.title.clone().into(), Some(body.into_any_element()), None, None)
            }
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
                (Lucide::ShieldCheck, "运行这条命令？".into(), Some(command.into_any_element()), None, None)
            }
            Pending::Approval { tool, .. } => {
                let detail = div()
                    .mt(px(4.))
                    .ml(px(27.))
                    .text_size(px(13.))
                    .text_color(color(theme::MUTED))
                    .font_family(mono.clone())
                    .child(timeline::tool_activity(tool));
                (Lucide::ShieldCheck, format!("允许调用 {}？", tool.name).into(), Some(detail.into_any_element()), None, None)
            }
            Pending::Dialog { question, deadline, .. } => {
                let mut parts: Vec<AnyElement> = Vec::new();
                if let Some(message) = question.message.clone().filter(|message| !message.is_empty()) {
                    parts.push(div().mt(px(4.)).ml(px(27.)).text_size(px(13.)).line_height(relative(1.55)).text_color(color(theme::MUTED)).child(message).into_any_element());
                }
                if matches!(question.kind, QuestionKind::Input | QuestionKind::Editor) {
                    let field = div()
                        .mt(px(12.))
                        .px(px(12.))
                        .py(px(6.))
                        .rounded(px(10.))
                        .bg(color(theme::FIELD))
                        .border_1()
                        .border_color(color(theme::LINE))
                        .text_size(px(13.5))
                        .when(question.kind == QuestionKind::Editor, |this| this.font_family(mono.clone()).text_size(px(12.5)))
                        .child(Textarea::new(&self.dock_field).appearance(false));
                    parts.push(field.into_any_element());
                }
                let glyph = match question.kind {
                    QuestionKind::Input => Lucide::TextAlignStart,
                    QuestionKind::Editor => Lucide::Pencil,
                    QuestionKind::Select | QuestionKind::Confirm => Lucide::CircleQuestionMark,
                };
                let body = (!parts.is_empty()).then(|| v_flex().children(parts).into_any_element());
                (glyph, question.title.clone().into(), body, Some(question.kind), *deadline)
            }
            },
        };

        let option_rows: Vec<AnyElement> = options
            .iter()
            .enumerate()
            .map(|(index, (label, is_no))| {
                let is_selected = Some(index) == selected;
                let number_bg = match (is_selected, is_no) {
                    (true, true) => color(theme::RED),
                    (true, false) => color(theme::ACCENT),
                    _ => color(theme::BADGE_TILE),
                };
                let number_fg = match (is_selected, is_no) {
                    (true, true) => color(theme::DENY_INK),
                    (true, false) => color(theme::ACCENT_INK),
                    _ => color(theme::MUTED),
                };
                h_flex()
                    .id(("dock-option", index)).test_support().role(Role::Button).aria_label(label.clone()).tab_index(0)
                    .w_full()
                    .min_h(px(38.))
                    .gap(px(12.))
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(11.))
                    .text_size(px(14.))
                    .text_color(color(if is_selected { theme::TEXT } else { theme::TEXT_2 }))
                    .when(is_selected, |this| this.bg(color(theme::DOCK_SELECTED)))
                    .when(!is_selected, |this| this.hover(|style| style.bg(color(theme::DOCK_HOVER))))
                    .focus_visible(|style| style.bg(color(theme::DOCK_HOVER)).text_color(color(theme::TEXT)))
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
                    .map(|row| match scope_hint.clone().filter(|_| index == 1) {
                        Some(hint) => row.child(v_flex().flex_1().min_w_0().gap(px(3.)).child(label.clone())
                            .child(div().text_size(px(12.)).line_height(relative(1.5)).text_color(color(theme::MUTED)).child(hint))),
                        None => row.child(label.clone()),
                    })
                    .when(extension.as_ref().is_some_and(|prompt| prompt.project_rule.is_some() && index == if prompt.category.is_some(){2}else{1}), |this| {
                        this.child(div().ml_auto().flex_none().text_size(px(11.5)).text_color(color(theme::FAINT)).child("可在设置里撤回"))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| this.dock_pick(index, window, cx)))
                    .on_action(cx.listener(move |this, _: &DockConfirm, window, cx| this.dock_pick(index, window, cx)))
                    .into_any_element()
            })
            .collect();

        let inline = method == Some(QuestionKind::Select)
            && self.dock.item_id.is_some_and(|id| state.host_dialog(id));
        let field = self.dock_field.read(cx);
        let editing = inline && field.focus_handle(cx).is_focused(window);
        let mut keys: Vec<&str> = Vec::new();
        if !options.is_empty() {
            keys.push(if saying { "⏎ 拒绝并发送" } else { "↑↓ 选择" });
            keys.push(if saying { "Esc 返回" } else { "⏎ 确认" });
        }
        if matches!(method, Some(QuestionKind::Input | QuestionKind::Editor)) {
            keys.push("⏎ 提交");
        }
        if !saying {
            keys.push("Esc 停止");
        }

        if editing { keys = vec!["⏎ 发送", "Esc 退出输入"]; }
        let timer = deadline.map(|deadline| {
            let left = deadline.saturating_duration_since(Instant::now()).as_secs() + 1;
            let suffix = if method == Some(QuestionKind::Confirm) { "秒后按「否」继续" } else { "秒后自动跳过" };
            format!("{left} {suffix}")
        });

        let title = match delegate {
            Some((name, _)) if title == "运行这条命令？" => format!("允许「{name}」运行这条命令？").into(),
            Some((name, _)) => format!("「{name}」 · {title}").into(),
            None => title,
        };
        let handoff = (delegate.is_none() && state.can_handoff() && crate::plugins::worker::points::on(crate::plugins::worker::points::HANDOFF)).then(|| {
            h_flex().id("dock-handoff").test_support().role(Role::Button).aria_label("交给其他 Agent…").tab_index(0)
                .flex_none().h(px(30.)).px(px(10.)).gap(px(6.)).rounded(px(9.)).border_1()
                .border_color(gpui_kit::transparent_black()).whitespace_nowrap().cursor_pointer()
                .text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(color(theme::MUTED))
                .child(Icon::new(Lucide::ArrowRightLeft).size(px(15.)))
                .child("交给其他 Agent…")
                .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT_2)))
                .focus_visible(|style| style.border_color(color(theme::ACCENT)))
                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("写交接说明；确认前不处理当前请求").build(window, cx))
                .on_click(cx.listener(|this, _, window, cx| this.dock_handoff(window, cx)))
                .on_action(cx.listener(|this, _: &DockConfirm, window, cx| this.dock_handoff(window, cx)))
        });
        let skip = matches!(method, Some(QuestionKind::Select | QuestionKind::Input | QuestionKind::Editor)).then(|| {
            ghost_button("dock-skip", "跳过").role(Role::Button).tab_index(0).h(px(30.))
                .focus_visible(|style| style.border_color(color(theme::ACCENT)))
                .on_click(cx.listener(|this, _, _, cx| this.dock_skip(cx)))
                .on_action(cx.listener(|this, _: &DockConfirm, _, cx| this.dock_skip(cx)))
        });
        let submit = (inline || matches!(method, Some(QuestionKind::Input | QuestionKind::Editor))).then(|| {
            let disabled = inline && (field.value().trim().is_empty() || field.value().len() > 16384);
            primary_button("dock-submit", if inline { "发送" } else { "提交" }).test_support().role(Role::Button).h(px(30.))
                .when(disabled, |button| button.opacity(0.45).cursor_default())
                .when(!disabled, |button| button.tab_index(0)
                    .focus_visible(|style| style.border_color(color(theme::TEXT)))
                    .on_click(cx.listener(|this, _, window, cx| this.dock_submit_text(window, cx)))
                    .on_action(cx.listener(|this, _: &DockConfirm, window, cx| this.dock_submit_text(window, cx))))
        });

        Some(
            v_flex()
                .id("dock").key_context(if editing { "DolinaReply" } else { DOCK_CONTEXT }).track_focus(&self.dock_focus).tab_group().tab_stop(false)
                .on_action(cx.listener(|this, _: &DockUp, _, cx| this.dock_move(-1, cx)))
                .on_action(cx.listener(|this, _: &DockDown, _, cx| this.dock_move(1, cx)))
                .on_action(cx.listener(|this, _: &DockConfirm, window, cx| this.dock_confirm(window, cx)))
                .on_action(cx.listener(|this, _: &DockPick1, window, cx| this.dock_pick(0, window, cx)))
                .on_action(cx.listener(|this, _: &DockPick2, window, cx| this.dock_pick(1, window, cx)))
                .on_action(cx.listener(|this, _: &DockPick3, window, cx| this.dock_pick(2, window, cx)))
                .on_action(cx.listener(|this, _: &DockPick4, window, cx| this.dock_pick(3, window, cx)))
                .on_action(cx.listener(|this, _: &DockPick5, window, cx| this.dock_pick(4, window, cx)))
                .on_action(cx.listener(|this, _: &DockPick6, window, cx| this.dock_pick(5, window, cx)))
                .on_action(cx.listener(|this, _: &DockPick7, window, cx| this.dock_pick(6, window, cx)))
                .on_action(cx.listener(|this, _: &DockPick8, window, cx| this.dock_pick(7, window, cx)))
                .on_action(cx.listener(|this, _: &DockPick9, window, cx| this.dock_pick(8, window, cx)))
                .relative()
                .w_full()
                .max_w(px(CHAT_WIDTH))
                .mx_auto()
                // Let the 2px countdown cover the border, including straight edges.
                .when(deadline.is_none(), |this| this.overflow_hidden())
                .rounded(px(22.))
                .bg(color(theme::RAISED))
                .border_1()
                .border_color(alpha(theme::ACCENT, 0.42))
                .shadow(vec![
                    BoxShadow { color:alpha(theme::ACCENT, 0.045), offset:point(px(0.), px(0.)), blur_radius:px(0.), spread_radius:px(4.), inset:false },
                    BoxShadow { color:theme::shadow(0.25, 0.08), offset:point(px(0.), px(-12.)), blur_radius:px(40.), spread_radius:px(0.), inset:false },
                ])
                .pt(px(14.))
                .px(px(14.))
                .pb(px(10.))
                .when_some(deadline.zip(match &pending {
                    Some(Pending::Dialog { question, .. }) => question.timeout_ms,
                    _ => None,
                }), |this, (deadline, timeout)| {
                    if !cx.reduce_motion() { window.request_animation_frame(); }
                    let fraction = deadline.saturating_duration_since(Instant::now()).as_secs_f32() * 1000. / timeout.max(1) as f32;
                    this.child(dock_countdown(fraction))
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
                            .mt(px(10.)).gap(px(2.))
                            .children(option_rows),
                    )
                })
                .when(inline, |this| this.child(
                    // Mirror the 10px inset, 22px icon column and 12px gap of an option.
                    // The border and Textarea's built-in padding already occupy part of these.
                    h_flex().id("dock-other").test_support().mt(px(4.)).min_h(px(42.)).px(px(9.))
                        .gap(px(12.) - gpui_kit::component::Size::Medium.input_px())
                        .rounded(px(12.)).border_1().border_color(if editing { color(theme::ACCENT) } else { gpui_kit::transparent_black() })
                        .cursor_text().text_size(px(14.))
                        .on_click(cx.listener(|this, _, w, cx| this.dock_field.update(cx, |input, cx| input.focus(w, cx))))
                        .capture_action(cx.listener(|this, _: &InputEscape, w, cx| {
                            if this.dock_field.read(cx).is_composing() { cx.propagate(); return; }
                            cx.stop_propagation();
                            w.focus(&this.dock_focus, cx);
                            cx.notify();
                        }))
                        .child(h_flex().flex_none().size(px(22.)).justify_center()
                            .child(Icon::new(Lucide::Pencil).size(px(16.)).text_color(color(theme::FAINT))))
                        .child(div().flex_1().min_w_0().child(Textarea::new(&self.dock_field)
                            .with_size(gpui_kit::component::Size::Medium).appearance(false).text_size(px(14.))))
                ))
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
                        .flex_wrap()
                        .child(h_flex().flex_wrap().gap(px(12.)).text_size(px(12.)).text_color(color(theme::FAINT)).children(keys.into_iter().map(|key| div().child(key))))
                        .child(h_flex().ml_auto().max_w_full().flex_wrap().justify_end().gap(px(6.))
                            .children(handoff).children(skip).children(submit)),
                )
                .into_any_element(),
        )
    }

    fn render_status(&mut self, session: &Entity<Session>, window:&mut Window, cx: &mut Context<Self>) -> AnyElement {
        let state = session.read(cx);
        let turns = state.turns();
        let branch = state.branch.clone();
        let width = self.width;
        let running = state.status() == Status::Running;
        let live = state.state().live.as_ref();
        let (elapsed, first, rate) = if let Some(live) = live {
            let now = agent_core::now_ms();
            (Some(live.elapsed(now)), live.first_token(), live.tokens_per_second(now))
        } else if let Some(last) = state.state().last_turn {
            (Some(last.total), last.first_token, last.tokens_per_second)
        } else {
            (None, None, None)
        };
        let in_turn = live.is_some();
        let stats = state.context_stats();
        let usage = UsageLabels::new(stats.as_ref(), state.context_cost(stats.as_ref()));
        let (time_width, count_width, scope_width) = if width <= 320. {
            (66., 50., 36.)
        } else if width <= 455. {
            (78., 55., 39.)
        } else {
            (91., 62., 39.)
        };
        let show_round = width > 455.;
        let panel_session = session.clone();
        let pane = cx.entity();
        let stats = Popover::new("context-panel")
            .anchor(Anchor::BottomRight)
            .appearance(false)
            .trigger_style(StyleRefinement::default().flex_none())
            .trigger(Trigger::new(move |open| {
                let tint = color(if open { theme::TEXT_2 } else { theme::MUTED });
                let detail = if in_turn {
                    if running { "运行中 · Esc 停止" } else { "等你处理" }
                } else {
                    "上轮耗时"
                };
                h_flex()
                    .id("status-stats")
                    .flex_none()
                    .h(px(22.))
                    .gap(px(8.))
                    .px(px(6.))
                    .rounded(px(7.))
                    .text_color(color(if open { theme::MUTED } else { theme::FAINT }))
                    .when(open, |this| this.bg(color(theme::HOVER)))
                    .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::MUTED)))
                    .cursor_pointer()
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(format!("{detail}；输入、输出、命中率与花费均为本会话累计"))
                            .build(window, cx)
                    })
                    .when(show_round, |this| {
                        this.child(h_flex().flex_none().w(px(51.)).gap(px(4.)).overflow_hidden()
                            .child(h_flex().flex_none().w(px(11.)).justify_center()
                                .when(in_turn && running, |this| this.child(running_mark(11.)))
                                .when(in_turn && !running, |this| this.child(div().size(px(6.)).rounded_full().bg(color(theme::ACCENT)))))
                            .child(if turns == 0 { "– 轮".to_string() } else { format!("{turns} 轮") }))
                    })
                    .child(
                        h_flex().flex_none().gap(px(5.))
                            .when(show_round, |this| this.pl(px(8.)).border_l_1().border_color(color(theme::LINE)))
                            .child(status_metric(if in_turn { "本轮" } else { "上轮" }, status_time(elapsed), time_width,
                                if in_turn { color(theme::TEXT_2) } else { tint }))
                            .when(width > 790., |this| {
                                this.child(status_metric("首 token", status_time(first), 77., tint))
                                    .child(status_metric("流式", rate.map_or_else(|| "–".into(), |rate| format!("{rate:.0} tok/s")), 83., tint))
                            }),
                    )
                    .child(
                        h_flex().flex_none()
                            .gap(px(if width <= 320. { 3. } else { 5. }))
                            .pl(px(if width <= 320. { 6. } else { 8. }))
                            .border_l_1().border_color(color(theme::LINE))
                            .child(div().flex_none().w(px(scope_width)).child("本会话"))
                            .child(status_metric("输入", usage.input.clone(), count_width, tint))
                            .child(status_metric("输出", usage.output.clone(), count_width, tint))
                            .when(width > 560., |this| {
                                this.child(status_metric("命中", usage.hit.clone(), 59., tint))
                                    .child(div().flex_none().w(px(49.)).overflow_hidden().text_ellipsis().text_right()
                                        .font_features(STATUS_DIGITS.clone()).text_color(tint).child(usage.cost.clone()))
                            }),
                    )
                    .into_any_element()
            }))
            .on_open_change({
                let pane = pane.downgrade();
                move |open, window, _| if !open {
                    let pane = pane.clone();
                    window.on_next_frame(move |window, cx| {
                        let _ = pane.update(cx, |pane, cx| {
                            pane.compact_open = false;
                            pane.compact_popover = None;
                            pane.compact_input.update(cx, |input, cx| input.set_value("", window, cx));
                            cx.notify();
                        });
                    });
                }
            })
            .content(move |_, window, cx| context_panel(&panel_session, &pane, window, cx));

        h_flex()
            .w_full()
            .max_w(px(CHAT_WIDTH))
            .mx_auto()
            .mt(px(7.))
            .h(px(22.))
            .gap(px(10.))
            .pl(px(10.))
            .pr(px(4.))
            .text_size(px(12.))
            .text_color(color(theme::FAINT))
            .whitespace_nowrap()
            .when(width > 640., |this| {
                this.child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .gap(px(6.))
                        .text_color(color(theme::MUTED))
                        .map(|this| match branch {
                            Some(branch) => this
                                .child(Icon::new(Lucide::GitBranch).size(px(12.)))
                                .child(div().overflow_hidden().text_ellipsis().font_family(cx.theme().mono_font_family.clone()).text_size(px(11.5)).child(branch)),
                            None if store::is_chat_dir(&session.read(cx).cwd) => this.child(Icon::new(Lucide::MessageCircle).size(px(12.))).child("不关联项目"),
                            None => this.child(Icon::new(Lucide::Folder).size(px(12.))).child(store::project_name(&session.read(cx).cwd)),
                        }),
                )
            })
            .when(width <= 640., |this| this.child(div().flex_1()))
            .when(self.focused && width>320.,|el|el.child(crate::workspace::plugin_surface::status_indicator(session.read(cx).project().to_owned().as_path(),width<=790.,window,cx)))
            .children(self.render_plugin_status(&session.read(cx).project().to_owned(), cx))
            .child(stats)
            .into_any_element()
    }

    fn render_card(&self, session: &Entity<Session>, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.is_last || self.review_open || self.width <= 1180. {
            return None;
        }
        let state = session.read(cx);
        if state.items.is_empty() {
            return None;
        }
        let review = self.review.read(cx);
        let agents = crate::workspace::subagents::card(session, cx);
        let show_changes = state.branch.is_some() && review.cwd() == Some(state.cwd.as_path())
            && crate::plugins::worker::points::on(crate::plugins::worker::points::CHANGES);
        if !show_changes && agents.is_none() { return None; }
        let branch = state.branch.clone().unwrap_or_default();
        let scope = crate::session::ChangeScope::Session;
        let (history, _) = state.review_source(scope);
        let recorded = !state.review_sources().is_empty();
        let changes = review.changes();
        let card_files = if recorded { history } else { &changes.files };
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
        let files: Vec<AnyElement> = card_files
            .iter()
            .take(3)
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
        let more = card_files.len().saturating_sub(3);
        let has_files = !card_files.is_empty();
        let (add, del) = card_files.iter().fold((0, 0), |(add, del), file| (add + file.additions, del + file.deletions));
        let source = session.downgrade();

        Some(
            v_flex()
                .absolute()
                .top(px(56.))
                .right(px(14.))
                .w(px(248.))
                .p(px(12.))
                .rounded(px(14.))
                .bg(color(theme::SUGGESTION))
                .border_1()
                .border_color(color(theme::LINE))
                .shadow_lg()
                // The design's text lines use the browser's normal line height, about 1.3.
                .line_height(relative(1.3))
                .when(show_changes, |card| card.child(
                    h_flex()
                        .mb(px(8.))
                        .text_size(px(12.5))
                        .text_color(color(theme::MUTED))
                        .child("改动")
                        .child(div().flex_1())
                        .child(counts(add, del)),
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
                            .child(plain_button("card-review", "审查").test_support().flex_1().h(px(28.)).px(px(10.)).text_size(px(12.5)).justify_center().on_click(cx.listener(move |this, _, window, cx| {
                                let source = source.clone();
                                this.with_workspace(window, cx, move |workspace, window, cx| {
                                    if recorded { workspace.open_history_review(source, scope, None, window, cx); }
                                    else { workspace.open_review(false, cx); }
                                });
                            })))
                            .child(primary_button("card-commit", "提交…").flex_1().h(px(28.)).px(px(10.)).text_size(px(12.5)).justify_center().on_click(cx.listener(|this, _, window, cx| {
                                this.review.update(cx, |review, cx| review.open_commit_dialog(window, cx));
                            }))),
                    )
                })
                .when(!has_files, |this| this.child(div().py(px(4.)).text_size(px(12.5)).text_color(color(theme::FAINT)).child("还没有改动")))
                )
                .when_some(agents, |card, agents| card.when(show_changes, |card| card.child(divider())).child(agents))
                .when_some(last_run.filter(|_| show_changes), |this, run| {
                    let status: AnyElement = match run.status {
                        ToolStatus::Running => running_mark(13.),
                        ToolStatus::Pending => div().w(px(13.)).h(px(3.)).rounded(px(2.)).bg(color(theme::FAINT)).into_any_element(),
                        ToolStatus::Done => Icon::new(Lucide::Check).size(px(14.)).text_color(color(theme::GREEN)).into_any_element(),
                        ToolStatus::AwaitingApproval => Icon::new(Lucide::ShieldCheck).size(px(14.)).text_color(color(theme::ACCENT)).into_any_element(),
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
                        .bg(color(theme::MODEL_OPEN))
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
        let (group, started, debate) = {
            let group = session.read(cx).group.as_ref();
            (group.is_some(), group.is_some_and(|group| group.started()), group.is_some_and(|group| group.debate))
        };
        let crew_only = !group && session.read(cx).items.is_empty() && !session.read(cx).loading
            && crate::workspace::crew_has_cards(&self.workspace, &session, cx);
        #[cfg(target_os = "macos")]
        let isolated_only = session.read(cx).items.is_empty() && !session.read(cx).loading
            && session.read(cx).isolated.is_some();
        #[cfg(not(target_os = "macos"))]
        let isolated_only = false;
        let empty = {
            let session = session.read(cx);
            if group { !started && !session.loading } else { session.items.is_empty() && !session.loading && !session.gate
                && !session.launch_row() && !crew_only && !isolated_only }
        };
        let chat = store::is_chat_dir(&session.read(cx).cwd);
        let compact = self.width <= COMPACT_WIDTH;
        let offers_slash = !group && slash::available(session.read(cx), cx);
        let placeholder = match session.read(cx).status() {
            _ if session.read(cx).scheduled_text().is_some() => "排队中，等待并发名额",
            Status::Running if group && compact => "运行中，回车把消息\n加入队列",
            Status::Running if group => "运行中，回车把消息加入队列",
            _ if group && !started && debate => "描述要讨论的方案或问题，成员会各自回答、互相回应，再由主持人总结",
            _ if group && !started => "描述要讨论的方案或问题，成员会各自回答，再由主持人总结",
            _ if group => "继续问答题成员 · 点「查看全文」或 @ 某位，可以单独聊",
            _ if empty && chat => "随便问点什么",
            _ if empty && !offers_slash => "描述任务，@ 引用文件",
            _ if empty && compact => "描述任务，@ 引用文件，\n/ 调用命令",
            _ if empty => EMPTY_PLACEHOLDER,
            Status::Running if compact => "运行中，回车把消息\n加入队列",
            Status::Running => "运行中，回车把消息加入队列",
            _ if !offers_slash => "补充要求，@ 引用文件",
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
        let (side_amount, side_key) = if group { self.side_state(&session, window, cx) } else { (0., None) };
        if let Some(key) = &side_key { self.prepare_side(&session, key, window, cx); }
        let side_inset = if side_key.is_some() && self.width >= group_view::SIDE_OVERLAY { group_view::side_width(self.width) * side_amount } else { 0. };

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
            .pl(gutter)
            .pr(gutter + px(side_inset))
            .pb(px(if empty && compact { 10. } else { 16. }))
            .children(self.render_computer_bar(&session, cx))
            .children(self.render_plan_bar(&session, window, cx))
            .children(self.render_queue(&session, dock.is_none() && !asking, cx))
            .children(self.render_claude_check(&session, window, cx))
            .children(dock.map(|dock| {
                // The panel rises 10px into the composer's place.
                let shown = entrance(self.dock.shown, Duration::from_millis(340), window, cx);
                let leaving = if self.dock.leaving.is_some() {
                    entrance(self.dock.leaving, Duration::from_millis(200), window, cx)
                } else { 0. };
                let scale = 1. - 0.015 * (1. - shown) - 0.01 * leaving;
                div().w(relative(scale)).max_w(px(CHAT_WIDTH * scale)).mx_auto()
                    .relative().top(px((1. - shown) * 10. + leaving * 6.)).opacity(shown * (1. - leaving)).child(dock)
            }))
            .when(!asking && session.read(cx).automation_id().is_none(), |this| this.child(self.render_composer(&session, window, cx)))
            .when(!empty, |this| this.child(self.render_status(&session, window, cx)));

        let body = if empty {
            let space = if compact {
                div().h(px((f32::from(window.viewport_size().height) * 0.07).clamp(16., 48.) + 8.))
            } else if group {
                div().h(px((f32::from(window.viewport_size().height) * 0.07).max(28.)))
            } else {
                div().h(relative(0.2)).min_h(px(80.))
            };
            v_flex()
                .id("empty-body")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(space.flex_none())
                .child(div().flex_none().px(gutter).pb(px(if compact { 14. } else { 28. })).child(self.render_hero(&session, window, cx))
                    .children(session.read(cx).fork_origin().filter(|origin| origin.from_message && origin.inherited_turns == 0)
                        .map(|origin| h_flex().justify_center().gap(px(8.)).mt(px(14.)).text_size(px(12.5))
                            .text_color(color(theme::MUTED)).child(Icon::new(Lucide::GitFork).size(px(14.)))
                            .child(format!("从「{}」分叉，原对话保持不变", origin.title))))
                    .when(group, |hero| hero.child(div().w_full().max_w(px(CHAT_WIDTH)).mx_auto().mt(px(16.))
                        .child(self.render_board(&session, false, window, cx)))))
                .child(composer_area)
                .child(div().flex_none().px(gutter).pt(px(if compact { 0. } else { 10. })).child(self.render_suggestions(&session, cx)))
                .child(div().flex_1())
                .into_any_element()
        } else {
            v_flex()
                .flex_1()
                .min_h_0()
                .child(if crew_only || isolated_only {
                    let thread = v_flex().w_full().max_w(px(CHAT_WIDTH)).mx_auto().pt(px(6.)).pb(px(24.))
                        .children(crate::workspace::crew_cards(&self.workspace, &session, usize::MAX, false, cx));
                    #[cfg(target_os = "macos")]
                    let thread = thread.children(crate::workspace::delivery::card(&session, 0, true, cx));
                    div().id("crew-thread").flex_1().min_h_0().overflow_y_scroll().mr(px(side_inset)).px(gutter)
                        .child(thread)
                        .into_any_element()
                } else { self.render_thread(&session, gutter, side_inset, cx) })
                .child(composer_area)
                .into_any_element()
        };
        let side = side_key.map(|key| self.render_side(&session, side_amount, &key, window, cx));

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
            .when(!group, |pane| pane.children(self.render_card(&session, cx)))
            .children(side)
            .children(self.render_drop_overlay(cx))
            .into_any_element()
    }
}

fn render_gate(session: &Entity<Session>, workspace: &WeakEntity<Workspace>, pane: &WeakEntity<Pane>, cx: &mut App) -> AnyElement {
    let agent = session.read(cx).agent;
    let host = cx.global::<AgentHost>();
    let runtime = host.get(agent);
    let checking = host.checking;
    let fix = (agent.provided() && host.enabled(agent)).then(|| AgentFix::for_runtime(agent, runtime)).flatten();
    let status = if !agent.provided() { crate::agents::PLUGIN_OFF } else if host.enabled(agent) { runtime.status.label() } else { "已停用" };
    let Some(fix) = fix else {
        let ready = host.usable(agent);
        return h_flex().pb(px(20.)).gap(px(8.)).text_size(px(12.5)).text_color(color(theme::FAINT))
            .child(div().flex_1().border_t_1().border_color(color(theme::LINE)))
            .child(Icon::new(if ready { Lucide::CircleCheck } else { Lucide::Lock }).size(px(13.)))
            .child(if ready { format!("{} 已就绪，可以继续发送", agent.setup().name) } else if !agent.provided() { format!("{} · {status}", agent.setup().name) } else { format!("{} {status}", agent.setup().name) })
            .child(div().flex_1().border_t_1().border_color(color(theme::LINE))).into_any_element();
    };
    let owner = workspace.clone();
    let pane = pane.clone();
    let session_id = session.entity_id();
    div().pb(px(20.)).child(v_flex().w_full().px(px(14.)).py(px(12.)).rounded(px(12.))
        .border_1().border_color(alpha(theme::ACCENT, 0.26)).bg(alpha(theme::ACCENT, 0.05))
        .child(h_flex().gap(px(8.)).text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(color(theme::TEXT))
            .child(Icon::new(Lucide::Lock).size(px(14.)).text_color(color(theme::ACCENT_TEXT))).child(fix.title))
        .child(div().mt(px(4.)).text_size(px(12.5)).text_color(color(theme::MUTED))
            .child(format!("{}刚才的消息还在输入框里。", fix.detail)))
        .child(h_flex().flex_wrap().mt(px(10.)).gap(px(8.))
            .child(crate::settings::fix_command(fix.command, cx))
            .child(div().flex_1())
            .child(crate::settings::fix_action(&fix))
            .child(Button::new("gate-recheck").outline().h(px(28.)).text_size(px(12.)).disabled(checking)
                .when(checking, |button| button.accessibility_label("正在检测…").child(running_label("agent-recheck-sweep", "正在检测…")))
                .when(!checking, |button| button.icon(Icon::new(Lucide::RefreshCw)).label("重新检测"))
                .on_click(move |_, window, cx| {
                    pane.update(cx, |pane, _| pane.gate_recheck = Some(session_id)).ok();
                    window.defer(cx, {
                        let owner = owner.clone();
                        move |window, cx| { owner.update(cx, |workspace, cx| workspace.probe_agents(window, cx)).ok(); }
                    });
                }))))
        .into_any_element()
}

fn status_metric(label: &'static str, value: String, width: f32, tint: Hsla) -> impl IntoElement {
    h_flex()
        .flex_none()
        .w(px(width))
        .items_baseline()
        .gap(px(4.))
        .child(div().flex_none().child(label))
        .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().text_right()
            .font_features(STATUS_DIGITS.clone()).text_color(tint).child(value))
}

fn status_time(duration: Option<Duration>) -> String {
    let Some(duration) = duration else {
        return "–".into();
    };
    match duration.as_secs() {
        0..10 => format!("{:.1}s", duration.as_secs_f64()),
        seconds @ 10..60 => format!("{seconds}s"),
        seconds @ 60..3600 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        seconds => format!("{}h {:02}m", seconds / 3600, seconds / 60 % 60),
    }
}

struct UsageLabels {
    input: String,
    output: String,
    hit: String,
    cost: String,
}

impl UsageLabels {
    fn new(stats: Option<&Stats>, cost: Option<(f64, crate::context_usage::CostSource)>) -> Self {
        let tokens = stats.map(|s| &s.tokens);
        let hit = tokens.and_then(|tokens| tokens.input.zip(tokens.cache_read)).and_then(|(input, read)| {
            let sent = input as f64 + read as f64 + tokens.and_then(|tokens| tokens.cache_write).unwrap_or_default() as f64;
            (sent > 0.).then(|| format!("{:.0}%", read as f64 / sent * 100.))
        });
        Self {
            input: shown_tokens(tokens.and_then(|tokens| tokens.input)),
            output: shown_tokens(tokens.and_then(|tokens| tokens.output)),
            hit: hit.unwrap_or_else(|| "–".into()),
            cost: cost.map_or_else(|| "–".into(), |(value, source)| {
                let prefix = if source == crate::context_usage::CostSource::Native { "" } else { "≈" };
                if value > 0. && value < 0.0001 { format!("{prefix}<$0.0001") }
                else if value > 0. && value < 0.01 { format!("{prefix}${value:.4}") }
                else { format!("{prefix}${value:.2}") }
            }),
        }
    }
}

fn stats_hint(stats: Option<&Stats>, field: impl FnOnce(&Stats) -> u64) -> String {
    stats.map_or_else(|| "–".into(), |stats| field(stats).to_string())
}

fn shown_tokens(count: Option<u64>) -> String {
    count.map_or_else(|| "–".into(), format_usage_tokens)
}

fn format_usage_tokens(count: u64) -> String {
    match count {
        0..1000 => count.to_string(),
        1000..10_000 => {
            let rounded = (count as f64 / 100.).round() / 10.;
            format!("{rounded}k")
        }
        10_000..1_000_000 => format!("{:.0}k", (count as f64 / 1000.).round()),
        _ => {
            let rounded = (count as f64 / 10_000.).round() / 100.;
            format!("{rounded}M")
        }
    }
}

#[cfg(test)]
mod status_tests {
    use super::*;
    use agent_core::TokenTotals;

    #[test]
    fn session_usage_keeps_uncached_input_separate_from_cache_reads() {
        let usage = UsageLabels::new(Some(&Stats {
            tokens: TokenTotals { input: Some(2900), output: Some(1400), cache_read: Some(24_700), ..TokenTotals::default() },
            ..Stats::default()
        }), Some((0.12, crate::context_usage::CostSource::Native)));
        assert_eq!((usage.input.as_str(), usage.output.as_str(), usage.hit.as_str(), usage.cost.as_str()),
            ("2.9k", "1.4k", "89%", "$0.12"));
    }

    #[test]
    fn missing_usage_is_not_zero_usage() {
        let missing = UsageLabels::new(None, None);
        assert_eq!((missing.input.as_str(), missing.output.as_str(), missing.hit.as_str(), missing.cost.as_str()),
            ("–", "–", "–", "–"));
        let empty = UsageLabels::new(Some(&Stats::default()), None);
        assert_eq!((empty.input.as_str(), empty.output.as_str(), empty.hit.as_str(), empty.cost.as_str()),
            ("–", "–", "–", "–"));
    }

    #[test]
    fn status_formats_stay_compact_across_units() {
        assert_eq!(status_time(None), "–");
        assert_eq!(status_time(Some(Duration::from_millis(59_990))), "59s");
        assert_eq!(status_time(Some(Duration::from_secs(61))), "1m 01s");
        assert_eq!(status_time(Some(Duration::from_secs(3661))), "1h 01m");
        assert_eq!([999, 1_000, 28_900, 1_000_000].map(format_usage_tokens), ["999", "1k", "29k", "1M"]);
    }
}

fn context_panel(session: &Entity<Session>, pane: &Entity<Pane>, window: &mut Window, cx: &mut Context<PopoverState>) -> AnyElement {
    let popover = cx.entity().downgrade();
    let state = session.read(cx);
    let busy = state.status() != Status::Idle;
    let model = state.model(cx);
    let session_stats = state.context_stats();
    let known_stats = session_stats.as_ref();
    let cost = state.context_cost(known_stats);
    let labels = UsageLabels::new(known_stats, cost);
    let (users, replies, tools) = if matches!(state.agent, AgentKind::Pi | AgentKind::Claude) {
        (stats_hint(known_stats, |s| s.user_messages), stats_hint(known_stats, |s| s.assistant_messages), stats_hint(known_stats, |s| s.tool_calls))
    } else {
        let counts = state.items.iter().fold((0, 0, 0), |(u, a, t), item| match item.kind {
            ItemKind::User { .. } => (u+1,a,t),
            ItemKind::Assistant { streaming: false, .. } => (u,a+1,t),
            ItemKind::Tool(_) => (u,a,t+1),
            _ => (u,a,t),
        });
        (counts.0.to_string(), counts.1.to_string(), counts.2.to_string())
    };
    let cost_tip = cost.and_then(|(_, source)| match source {
        crate::context_usage::CostSource::Native => None,
        crate::context_usage::CostSource::Magpie => Some("magpie 按请求折算的估计值，不是订阅扣费"),
        crate::context_usage::CostSource::Estimate => Some("按单价折算的估计值，不是订阅扣费"),
    });
    let placeholder = Stats::default();
    let stats = known_stats.unwrap_or(&placeholder);
    let usage = stats.context_usage.clone().unwrap_or_default();
    let window_size = if usage.context_window > 0 { usage.context_window }
        else { model.as_ref().map_or(0, |model| model.context_window) };
    let used = usage.tokens;
    let percent = usage.percent.or_else(|| used.filter(|_| window_size > 0).map(|n| 100. * n as f64 / window_size as f64));
    let auto = state.state().auto_compaction;
    let compact_supported = state.descriptor().capabilities.compact;
    let compact_with_note = matches!(state.agent, AgentKind::Pi | AgentKind::Claude);
    let auto_supported = state.descriptor().capabilities.auto_compaction;
    let compacting = state.state().compacting;
    let native_auto = state.state().reported_auto_compaction;
    let auto_at = if auto_supported && auto && window_size > RESERVE_TOKENS { Some(window_size - RESERVE_TOKENS) }
        else { native_auto.and_then(|(on, threshold)| on.then_some(threshold).flatten()) };
    let (auto_label, auto_description) = match state.agent {
        AgentKind::Codex | AgentKind::OpenCode => (Some(format!("自动压缩由 {} 管理", state.descriptor().label)), "按它自己的配置触发，完成后在对话里记一条".to_string()),
        AgentKind::Claude => {
            let label = native_auto.map_or("自动压缩由 Claude Code 管理", |(on, _)| if on { "自动压缩已开启" } else { "自动压缩已关闭" });
            (Some(label.into()), auto_at.map_or_else(|| "跟随 Claude Code 自己的设置".into(), |at| format!("用到 {} 时压缩 · 跟随 Claude Code 自己的设置", format_tokens(at))))
        }
        AgentKind::Gemini => (Some("Gemini CLI 没有提供压缩".into()), "它的 ACP 接口不能手动压缩，自己压缩时也不会通知 Dolina".into()),
        AgentKind::Plugin(_) => (Some(format!("{} 没有提供压缩", state.descriptor().label)), "标准 ACP 接口不能手动压缩".into()),
        AgentKind::Pi => (None, String::new()),
    };
    let file = state.context_file();
    let compact_open = pane.read(cx).compact_open;
    let compact_input = pane.read(cx).compact_input.clone();
    let mono = cx.theme().mono_font_family.clone();
    let model_label = model.as_ref().map(|model| {
        let name = if model.name.is_empty() { &model.id } else { &model.name };
        let provider = if model.provider == "gemini" { "Gemini CLI" } else { &model.provider };
        if provider.is_empty() || provider == "unknown" { name.clone() } else { format!("{name} · {provider}") }
    }).unwrap_or_else(|| "未选模型".into());

    let padding_y = if window.viewport_size().height <= px(600.) { 8. } else { 13. };
    let section = || v_flex().px(px(16.)).py(px(padding_y)).border_t_1().border_color(color(theme::LINE));
    if state.reading_state {
        return v_flex()
            .w(px(400.))
            .rounded(px(12.))
            .bg(color(theme::MENU))
            .border_1()
            .border_color(color(theme::MENU_BORDER))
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
                            .child("上下文占用")
                            .child(div().flex_1())
                            .child(div().text_color(color(theme::MUTED)).child("读取中")),
                    )
                    .child(div().text_size(px(26.)).font_weight(FontWeight::SEMIBOLD).text_color(color(theme::TEXT)).child("–"))
                    .child(div().h(px(8.)).mt(px(10.)).mb(px(8.)).rounded(px(4.)).bg(color(theme::COVER_TRACK)))
                    .child(div().text_size(px(12.5)).text_color(color(theme::MUTED)).child("正在读取这个会话保存的模型和用量")),
            )
            .into_any_element();
    }
    let kv = |label: &str, value: AnyElement| {
        h_flex().gap(px(8.)).text_size(px(12.5)).text_color(color(theme::MUTED)).child(label.to_string()).child(div().flex_1()).child(value)
    };
    let value = |text: String| div().text_color(color(theme::TEXT_2)).child(text).into_any_element();

    let status_text = match (used, window_size) {
        (Some(used), size) if size > 0 => {
            let left = size.saturating_sub(used);
            let until = auto_at.map_or(0, |at| at.saturating_sub(used));
            if until > 0 {
                format!("还剩 {}，再用 {} 会自动压缩", format_tokens(left), format_tokens(until))
            } else {
                format!("还剩 {}", format_tokens(left))
            }
        }
        _ => state.context_pending_text(),
    };
    let reserve_fraction = auto_at.filter(|_| window_size > 0).map_or(0., |at| window_size.saturating_sub(at) as f32 / window_size as f32);
    let fill = percent.unwrap_or(0.) as f32 / 100.;

    let tokens = &stats.tokens;
    let shown_count = shown_tokens;
    let parts = [
        ("输入", tokens.input, color(theme::SLATE), labels.input),
        ("输出", tokens.output, color(theme::ACCENT), labels.output),
        ("缓存读取", tokens.cache_read, color(theme::GREEN), shown_count(tokens.cache_read)),
        ("缓存写入", tokens.cache_write, color(theme::Tone::new(0xb58cf0, 0x8a3fd1)), shown_count(tokens.cache_write)),
    ];
    let total = parts.iter().fold(0u64, |sum, part| sum.saturating_add(part.1.unwrap_or_default()));
    let price = model.as_ref().map(|model| model.cost).filter(|cost| cost.input > 0. || cost.output > 0.);

    let gauge = div()
        .relative()
        .h(px(8.))
        .mt(px(10.))
        .mb(px(8.))
        .rounded(px(4.))
        .bg(color(theme::COVER_TRACK))
        .when(reserve_fraction > 0., |this| this.child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .w(relative(reserve_fraction))
                .rounded_r(px(4.))
                .border_l_2()
                .border_color(color(theme::MUTED))
                .bg(if theme::is_dark() { alpha(0xffffff, 0.12) } else { theme::shadow(0., 0.08) }),
        ))
        .child(div().absolute().top_0().bottom_0().left_0().w(relative(fill.clamp(0., 1.))).rounded(px(4.)).bg(color(theme::ACCENT)));

    let stack = h_flex()
        .h(px(6.))
        .mt(px(2.))
        .mb(px(10.))
        .gap(px(2.))
        .rounded(px(3.))
        .overflow_hidden()
        .children(parts.iter().filter_map(|(_, count, tint, _)| count.filter(|n| *n > 0).map(|count| div().h_full().flex_basis(relative(count as f32 / total.max(1) as f32)).bg(*tint))));

    let legend = v_flex().gap(px(6.)).children([&parts[0..2], &parts[2..4]].map(|row| {
        h_flex().gap(px(16.)).children(row.iter().map(|(label, _, tint, shown)| {
            h_flex()
                .flex_1()
                .gap(px(7.))
                .text_size(px(12.5))
                .text_color(color(theme::MUTED))
                .child(div().size(px(8.)).rounded(px(2.)).bg(*tint))
                .child(label.to_string())
                .child(div().flex_1())
                .child(div().id(*label).font_family(mono.clone()).text_size(px(12.))
                    .text_color(color(if shown == "–" { theme::FAINT } else { theme::TEXT_2 }))
                    .when(shown == "–", |this| this.tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("这个会话尚未上报此数据").build(window, cx)))
                    .when(state.agent == AgentKind::Gemini && *label == "缓存写入" && tokens.cache_write == Some(0),
                        |this| this.tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("Google Gemini 的用量没有独立的缓存写入计数").build(window, cx)))
                    .child(shown.clone()))
        }))
    }));

    let variant = ButtonCustomVariant::new(cx).color(color(theme::RAISED)).foreground(color(theme::TEXT_2))
        .hover(color(theme::RAISED_2)).active(color(theme::RAISED_2));
    let action = |id: &'static str, glyph: Lucide, label: &'static str| {
        Button::new(id).custom(variant.clone()).outline().icon(glyph).label(label)
            .h(px(30.)).px(px(10.)).text_size(px(12.5)).rounded(px(8.)).border_1().border_color(color(theme::LINE))
    };
    let compact_pane = pane.clone();
    let compact_session = session.clone();
    let auto_session = session.clone();
    let clone_session = session.clone();
    let can_copy_session = session.read(cx).can_copy_session();
    let export_session = session.clone();
    let submit_pane = pane.clone();

    v_flex()
        .w(px(400.))
        .rounded(px(12.))
        .bg(color(theme::MENU))
        .border_1()
        .border_color(color(theme::MENU_BORDER))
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
                        .child("上下文占用")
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
                        .child(div().text_size(px(26.)).font_weight(FontWeight::SEMIBOLD).text_color(color(theme::TEXT)).child(context_label(percent)))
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
                        .child("本会话累计")
                        .child(div().flex_1())
                        .child(div().text_color(color(theme::MUTED)).child(tokens.total.map_or_else(
                            || "–".into(),
                            |total| format!("合计 · {} token", format_usage_tokens(total)),
                        ))),
                )
                .child(stack)
                .child(legend)
                .child(div().mt(px(10.)).child(kv("缓存命中率", value(labels.hit)))),
        )
        .child(
            section()
                .gap(px(7.))
                .child(kv("花费", div().id("context-cost").text_size(px(15.)).text_color(color(if labels.cost == "–" { theme::FAINT } else { theme::TEXT }))
                    .when_some(cost_tip, |this, tip| this.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx)))
                    .child(labels.cost).into_any_element()))
                .child(kv(
                    "单价",
                    value(match price {
                        Some(price) => format!("输入 ${} · 输出 ${} / 百万 token", price.input, price.output),
                        None if state.agent == AgentKind::Gemini && model.as_ref().is_some_and(|model| model.id.to_ascii_lowercase().contains("auto")) => "Auto 按每条回复实际用的模型计价".into(),
                        None if state.agent == AgentKind::Gemini && cost.is_some() => "按每条回复实际用的模型计价".into(),
                        None => "暂无定价".to_string(),
                    }),
                ))
                .child(kv(
                    "消息",
                    value(format!("你 {users} 条 · 回复 {replies} 条 · 工具 {tools} 次")),
                ))
                .when_some(file, |this, file| {
                    let shown = file.file_name().map(|name| {
                        let root = match state.agent {
                            AgentKind::Pi => "~/.pi/agent/sessions",
                            AgentKind::Codex => "~/.codex/sessions",
                            AgentKind::Claude => "~/.claude/projects",
                            AgentKind::Gemini if file.starts_with(agent_acp::GeminiAdapter::managed_home(&agent_core::data_dir())) => "…/gemini-managed/.gemini/tmp",
                            AgentKind::Gemini => "~/.gemini/tmp",
                            AgentKind::OpenCode | AgentKind::Plugin(_) => "",
                        };
                        format!("{root}/…/{}", name.to_string_lossy())
                    }).unwrap_or_default();
                    let session = session.clone();
                    this.child(
                        h_flex()
                            .mt(px(1.))
                            .gap(px(6.))
                            .py(px(6.))
                            .pl(px(10.))
                            .pr(px(6.))
                            .rounded(px(8.))
                            .bg(color(theme::LANE))
                            .font_family(mono.clone())
                            .text_size(px(11.5))
                            .text_color(color(theme::MUTED))
                            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(shown))
                            .child(icon_button("copy-session-path", Lucide::Copy, 22.).on_click(move |_, window, cx| {
                                if let Some(path) = session.read(cx).context_file() {
                                    cx.write_to_clipboard(ClipboardItem::new_string(path.to_string_lossy().into_owned()));
                                    window.refresh();
                                }
                            })),
                    )
                }),
        )
        .child(
            section()
                .when(auto_supported, |this| this.child(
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
                ))
                .when_some(auto_label.clone(), |this, label| this.child(
                    h_flex().items_start().gap(px(10.))
                        .child(Icon::new(Lucide::ChevronsDownUp).size(px(14.)).mt(px(2.)).text_color(color(theme::MUTED)))
                        .child(v_flex()
                            .child(div().text_size(px(13.)).text_color(color(theme::TEXT_2)).child(label))
                            .child(div().mt(px(2.)).text_size(px(12.)).text_color(color(theme::FAINT)).child(auto_description))),
                ))
                .child(
                    h_flex()
                        .when(auto_supported || auto_label.is_some(), |this| this.mt(px(if auto_supported { 12. } else { 10. })))
                        .gap(px(6.))
                        .flex_wrap()
                        .when(compact_supported, |this| this.child(
                            action("compact-open", Lucide::ChevronsDownUp, if compacting { "正在压缩…" } else if compact_with_note { "压缩上下文…" } else { "压缩上下文" })
                                .h(px(30.))
                                .px(px(11.))
                                .text_size(px(12.5))
                                .disabled(busy)
                                .when(!busy && compact_supported, |this| {
                                    this.on_click(move |_, window, cx| {
                                        if !compact_with_note {
                                            let _ = popover.update(cx, |state, cx| state.dismiss(window, cx));
                                            compact_session.update(cx, |session, cx| session.compact(String::new(), cx));
                                            return;
                                        }
                                        compact_pane.update(cx, |pane, cx| {
                                            pane.compact_open = !pane.compact_open;
                                            pane.compact_popover = Some(popover.clone());
                                            pane.compact_input.update(cx, |input, cx| input.focus(window, cx));
                                            cx.notify();
                                        })
                                    })
                                }),
                        ))
                        .child(action("clone-session", Lucide::Copy, "复制一份会话")
                            .disabled(!can_copy_session)
                            .when(!can_copy_session, |button| button.tooltip("只支持尚未交接的 Pi 会话"))
                            .when(can_copy_session, |button| button.on_click(move |_, _, cx| {
                                clone_session.update(cx, |session, cx| session.clone_session(cx));
                            })))
                        .child(action("export-html", Lucide::Download, "导出 HTML").on_click(move |_, _, cx| {
                            export_session.update(cx, |session, cx| session.export_html(cx));
                        })),
                )
                .when(compact_open && compact_with_note, |this| {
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
/// Context use as shown to the user: `–` until known, `<1%` for a sliver, else a whole percent.
fn context_label(percent: Option<f64>) -> String {
    match percent {
        None => "–".to_string(),
        Some(percent) if percent > 0. && percent < 1. => "<1%".to_string(),
        Some(percent) => format!("{percent:.0}%"),
    }
}

fn ring(percent: f64) -> AnyElement {
    let tint = if percent > 80. { color(theme::ACCENT) } else { color(theme::MUTED) };
    progress_ring((percent / 100.).clamp(0., 1.) as f32, 14., tint, false)
}

fn progress_ring(share: f32, diameter: f32, tint: Hsla, hollow: bool) -> AnyElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let radius = bounds.size.width.min(bounds.size.height) / 2.;
            let center = bounds.center();
            window.paint_quad(fill(Bounds::centered_at(center, size(radius * 2., radius * 2.)), color(theme::TRACK)).corner_radii(radius));
            if share >= 1. {
                window.paint_quad(fill(Bounds::centered_at(center, size(radius * 2., radius * 2.)), tint).corner_radii(radius));
            } else if share > 0. {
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
            }
            if hollow {
                let inner = px(3.5);
                window.paint_quad(fill(Bounds::centered_at(center, size(inner * 2., inner * 2.)), color(theme::QUEUE)).corner_radii(inner));
            }
        },
    )
    .flex_none()
    .size(px(diameter))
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
        .min_w_0().max_w(px(164.))
        .child(div().min_w_0().truncate().child(branch))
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

fn queue_menu_item(label: &'static str, description: &'static str) -> PopupMenuItem {
    PopupMenuItem::element(move |_, _| v_flex().gap(px(2.))
        .child(div().text_size(px(13.)).child(label))
        .child(div().text_size(px(11.)).text_color(color(theme::FAINT)).child(description)))
        .accessibility_label(format!("{label}，{description}"))
}

fn picker_variant(foreground: Hsla, cx: &App) -> ButtonCustomVariant {
    ButtonCustomVariant::new(cx)
        .color(gpui_kit::transparent_black())
        .foreground(foreground)
        .hover(color(theme::HOVER))
        .active(color(theme::HOVER))
        .hover_foreground(foreground)
}

/// The models a chat's picker lists: its agent's catalog without the ones hidden in
/// Settings → 模型. The chat's current model always stays so the checkmark has a row.
fn session_models(session: &Entity<Session>, agent:AgentKind,cx: &App) -> Vec<Model> {
    let state = session.read(cx);
    let current = state.model(cx).map(|model| model_key(&model));
    cx.global::<AgentHost>().choices(agent,current.as_ref())
}

pub(crate) fn listed_models(models: &[Model], hidden: &std::collections::BTreeSet<String>, current: Option<&(String, String)>) -> Vec<Model> {
    models.iter().filter(|model| !hidden.contains(&model.id) || current == Some(&model_key(model))).cloned().collect()
}

/// Gateway ids like `qoder/dfmodel` are grouped by their prefix, other models by provider.
pub(crate) fn model_group(model: &Model) -> String {
    if model.provider.starts_with("pg-"){return model.provider.clone()}
    if let Some(s)=model.provider.strip_prefix("native:"){return format!("native:{}",s.split(':').next().unwrap_or_default())}
    if model.provider == "gemini" { return "gemini".into(); }
    match model.id.split_once('/') {
        Some((prefix, _)) => prefix.to_string(),
        None => model.provider.clone(),
    }
}

/// Gateway names read `Hy4 flash (FREE) · WorkBuddy`: the model, then where it comes from.
pub(crate) fn model_display_name(model: &Model) -> String {
    if model.name.is_empty() {
        return model.id.clone();
    }
    let name = model.name.split(" · ").next().unwrap_or(&model.name);
    name.replace(" (FREE)", "").replace("(FREE)", "").trim().to_string()
}

pub(crate) fn model_source(model: &Model) -> String {
    if let Some(id)=model.provider.strip_prefix("pg-"){return if id=="magpie"{"Magpie".into()}else{id.into()}}
    if let Some(id)=model.provider.strip_prefix("native:").and_then(|s|s.split(':').next()){
        return if id=="codex"{"ChatGPT".into()}else{AgentKind::from_id(id).map_or(id,|a|a.setup().name).into()}
    }
    if model.provider == "gemini" { return "Gemini CLI".into(); }
    if model_group(model) == "auto" {
        return "自动路由".into();
    }
    match model.name.rsplit_once(" · ") {
        Some((_, source)) => source.to_string(),
        None => model_group(model),
    }
}

/// Magpie supplies "model · [upstream ·] provider". Its route prefix is
/// still available when the user hides provider names in Magpie.
fn magpie_group(model: &Model) -> Option<&str> {
    if model.provider != "pg-magpie" {
        return None;
    }
    let prefix = model.id.split_once('/').map(|(group, _)| group);
    let label = model.name.rsplit_once(" · ").map(|(_, label)| label.trim()).filter(|s| !s.is_empty());
    match label.or(prefix) {
        Some(s) if s.eq_ignore_ascii_case("routing group") || (label.is_none() && s == "auto") => Some("路由组"),
        group => group,
    }
}

fn picker_detail(model: &Model, models: &[Model], name: &str) -> Option<String> {
    let group = magpie_group(model);
    let duplicate = models.iter().any(|other| {
        other.id != model.id && model_group(other) == model_group(model) && magpie_group(other) == group
            && model_display_name(other) == name && is_free_model(other) == is_free_model(model)
    });
    match (group, duplicate) {
        (Some(group), true) => Some(format!("{group} · {}", model.id)),
        (Some(group), false) => Some(group.to_owned()),
        (None, true) => Some(model.id.rsplit('/').next().unwrap_or(&model.id).to_owned()),
        (None, false) => None,
    }
}

pub(crate) fn is_free_model(model: &Model) -> bool {
    model.name.to_uppercase().contains("(FREE)") || model.id.ends_with("-free")
}

pub(crate) fn format_context_window(tokens: u64) -> String {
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
pub(crate) fn group_badge(group: &str, label: &str) -> (String, theme::Tone, theme::Tone) {
    match group {
        "workbuddy" => ("W".into(), theme::Tone::new(0x21463e, 0xd8f0e8), theme::Tone::new(0x8fe4c5, 0x28634e)),
        "trae-cn" => ("T".into(), theme::Tone::new(0x3e3d53, 0xe9e7f7), theme::Tone::new(0xd2d0f5, 0x51487e)),
        "qoder" => ("Q".into(), theme::Tone::new(0x373b40, 0xe7eaf0), theme::Tone::new(0xd6dce3, 0x474d56)),
        "codex" => ("C".into(), theme::Tone::new(0x31433b, 0xe2ede5), theme::Tone::new(0xbbd8c8, 0x3b5e4b)),
        "gemini" => ("G".into(), theme::Tone::new(0x2d3450, 0xe9ecf9), theme::Tone::new(0xb3c3f5, 0x3f4e80)),
        "yyh" => ("Y".into(), theme::Tone::new(0x4b3431, 0xfae6df), theme::Tone::new(0xedb6a7, 0x89483b)),
        "auto" => ("A".into(), theme::Tone::new(0x373b50, 0xe5eafb), theme::Tone::new(0xbdcafa, 0x405b97)),
        _ => {
            let letter = label.chars().next().map(|letter| letter.to_uppercase().to_string()).unwrap_or_default();
            (letter, theme::RAISED_2, theme::TEXT_2)
        }
    }
}

/// Models the picker lists, kept together by group.
pub(crate) fn picker_models(models: &[Model], group: Option<&str>, query: &str) -> Vec<Model> {
    let query = query.trim().to_lowercase();
    model_groups(models)
        .into_iter()
        .filter(|candidate| group.is_none_or(|group| group == candidate))
        .flat_map(|group| models.iter().filter(move |model| model_group(model) == group))
        .filter(|model| {
            let free = if is_free_model(model) { " 免费" } else { "" };
            format!("{} {}{free}", model.id, model.name).to_lowercase().contains(&query)
                || magpie_group(model).is_some_and(|label| label.to_lowercase().contains(&query))
        })
        .cloned()
        .collect()
}

pub(crate) fn model_key(model: &Model) -> (String, String) {
    (model.provider.clone(), model.id.clone())
}

pub(crate) fn highlighted_position(visible: &[Model], highlight: Option<&(String, String)>) -> Option<usize> {
    highlight.and_then(|key| visible.iter().position(|model| &model_key(model) == key))
}

pub(crate) fn move_selection(current: Option<usize>, delta: isize, count: usize) -> usize {
    current.map_or(if delta < 0 { count - 1 } else { 0 }, |i| (i as isize + delta).rem_euclid(count as isize) as usize)
}

/// Resolve the target against the rows actually rendered, including captions
/// and disabled models. A normal redraw must not interrupt manual scrolling.
#[derive(Clone, Default)]
pub(crate) struct PickerScroll {
    handle: ScrollHandle,
    pending: Rc<Cell<bool>>,
}

impl PickerScroll {
    pub(crate) fn reset(&self) {
        self.handle.set_offset(point(px(0.), px(0.)));
        self.reveal();
    }

    pub(crate) fn reveal(&self) {
        self.pending.set(true);
    }
}

fn model_picker_panel(session: &Entity<Session>, pane: &Entity<Pane>, width: f32, window: &Window, cx: &mut App) -> AnyElement {
    let state = session.read(cx);
    let swap=pane.read(cx).swap_agent;
    let agent = swap.unwrap_or(state.agent);
    let models = session_models(session,agent, cx);
    let current = state.model(cx).map(|model| model_key(&model));
    let effort = state.effort(cx);
    let efforts = if swap.is_some() {vec![]} else if agent == AgentKind::Pi {
        vec![Effort::Off, Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh]
    } else {
        state.state().model.as_ref().map(|model| model.supported_efforts.clone()).filter(|efforts| !efforts.is_empty())
            .or_else(|| state.model(cx).map(|model| model.supported_efforts)).unwrap_or_default()
    };
    let note=swap.and_then(|a|{
        let model=state.model(cx)?;
        let reason=cx.global::<AgentHost>().catalog.why(a,&model).unwrap_or("仅限原生账号所属智能体");
        Some(h_flex().gap(px(7.)).mx(px(14.)).mb(px(10.)).text_size(px(12.5)).text_color(color(theme::ACCENT_TEXT))
            .child(Icon::new(Lucide::TriangleAlert).size(px(14.)))
            .child(format!("{} 在 {} 中不可用（{}），选一个兼容模型后切换",model_display_name(&model),a.setup().name,reason)).into_any_element())
    });
    let pane_state = pane.read(cx);
    let (group_pane, model_pane, effort_pane, move_pane) = (pane.clone(), pane.clone(), pane.clone(), pane.clone());
    picker_panel(PickerView {
        agent,swap:swap.is_some(),settings:false,follow:None,
        models,
        current,
        effort,
        efforts,
        note,
        search: pane_state.model_search.clone(),
        search_focused: pane_state.model_search.read(cx).focus_handle(cx).is_focused(window),
        group: pane_state.model_group_filter.clone(),
        scroll: pane_state.model_rows_scroll.clone(),
        highlight: pane_state.model_highlight.clone(),
        width,
        on_group: Rc::new(move |group, window, cx| group_pane.update(cx, |pane, cx| {
            pane.model_group_filter = group;
            pane.reset_model_highlight();
            pane.model_search.update(cx, |search, cx| {
                search.set_value("", window, cx);
                search.focus(window, cx);
            });
            cx.notify();
        })),
        on_model: Rc::new(move |model, _, cx| model_pane.update(cx, |pane, cx| pane.choose_model(model, cx))),
        on_effort: Rc::new(move |level, _, cx| effort_pane.update(cx, |pane, cx| {
            pane.model_picker_effort = Some(level);
            if let Some(session) = pane.active_session() {
                session.update(cx, |session, cx| session.set_thinking(level, cx));
            }
        })),
        on_move: Rc::new(move |delta, cx| move_pane.update(cx, |pane, cx| pane.move_model_highlight(delta, cx))),
    }, cx)
}

/// What the model picker lists and where its choices go. Chats and Settings → 模型 share the panel.
pub(crate) struct PickerView {
    pub agent:AgentKind,pub swap:bool,pub settings:bool,
    pub follow:Option<Rc<dyn Fn(&mut Window,&mut App)>>,
    pub models: Vec<Model>,
    pub current: Option<(String, String)>,
    pub effort: Effort,
    pub efforts: Vec<Effort>,
    /// Shown after the title, e.g. which Agent and file a choice applies to.
    pub note: Option<AnyElement>,
    pub search: Entity<InputState>,
    pub search_focused: bool,
    pub group: Option<String>,
    pub scroll: PickerScroll,
    pub highlight: Option<(String, String)>,
    pub width: f32,
    pub on_group: Rc<dyn Fn(Option<String>, &mut Window, &mut App)>,
    pub on_model: Rc<dyn Fn(Model, &mut Window, &mut App)>,
    pub on_effort: Rc<dyn Fn(Effort, &mut Window, &mut App)>,
    pub on_move: Rc<dyn Fn(isize, &mut App)>,
}

const PICKER_SEARCH_FOCUS: theme::Tone = theme::Tone::new(0xab8646, 0xd9a441);

pub(crate) fn picker_panel(view: PickerView, cx: &mut App) -> AnyElement {
    let PickerView { agent,swap,settings,follow,models, current, effort: thinking, efforts, note, search, search_focused, group: group_filter, scroll: rows_scroll, highlight, width,
        on_group, on_model, on_effort, on_move } = view;
    let query = search.read(cx).value();
    let mono = cx.theme().mono_font_family.clone();
    let catalog=&cx.global::<AgentHost>().catalog;
    let label_for=|m:&Model| catalog.provider(m.provider.trim_start_matches("pg-")).map(|p|p.name.clone()).unwrap_or_else(||model_source(m));
    let available=|m:&Model|catalog.why(agent,m).is_none();
    let visible:Vec<_> = picker_models(&models, group_filter.as_deref(), &query).into_iter().filter(|m| group_filter.is_some()||!query.trim().is_empty()||available(m)).collect();
    let highlighted = highlighted_position(&visible, highlight.as_ref());
    let reveal = rows_scroll.pending.take();
    let group_button = |index: usize, group: Option<String>, label: String, count: usize, leading: AnyElement| {
        let active = group == group_filter;
        let on_group = on_group.clone();
        h_flex()
            .id(("model-group", index)).test_support()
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
            .on_click(move |_, window, cx| on_group(group.clone(), window, cx))
    };
    let groups = model_groups(&models);
    let nav = v_flex()
        .id("model-groups").test_support()
        .w(px(158.))
        .flex_none()
        .p(px(8.))
        .gap(px(2.))
        .overflow_y_scroll()
        .border_r_1()
        .border_color(color(theme::LINE))
        .bg(color(theme::PANEL))
        .child(div().px(px(9.)).pt(px(2.)).pb(px(6.)).text_size(px(11.)).text_color(color(theme::FAINT)).child("供应商"))
        .child(group_button(
            0,
            None,
            "全部供应商".into(),
            models.iter().filter(|m|available(m)).count(),
            Icon::new(Lucide::LayoutPanelLeft).size(px(15.)).text_color(color(theme::TEXT_2)).into_any_element(),
        ))
        .child(div().h(px(1.)).mx(px(6.)).my(px(6.)).bg(color(theme::LINE)))
        .children(groups.iter().enumerate().map(|(index, group)| {
            let group_models: Vec<&Model> = models.iter().filter(|model| &model_group(model) == group).collect();
            let label = group_models.first().map(|model| label_for(model)).unwrap_or_else(|| group.clone());
            if let Some(id)=group.strip_prefix("pg-"){
                return group_button(index+1,Some(group.clone()),label,group_models.iter().filter(|m|available(m)).count(),crate::model_settings::logo(id,21.))
            }
            if let Some(kind)=group.strip_prefix("native:").and_then(AgentKind::from_id){
                return group_button(index+1,Some(group.clone()),format!("{label} · 原生"),group_models.iter().filter(|m|available(m)).count(),agents::mark(kind.setup(),19.).into_any_element())
            }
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
            group_button(index + 1, Some(group.clone()), label, group_models.iter().filter(|m|available(m)).count(), badge)
        }));

    let mut rows: Vec<AnyElement> = Vec::new();
    let mut last_group: Option<String> = None;
    for (index, model) in visible.iter().enumerate() {
        let group = model_group(model);
        if last_group.as_ref() != Some(&group) {
            rows.push(
                div()
                    .px(px(10.))
                    .pt(px(if rows.is_empty() { 4. } else { 12. }))
                    .pb(px(4.))
                    .text_size(px(11.))
                    .text_color(color(theme::FAINT))
                    .child(h_flex().child(label_for(model)).child(div().flex_1())
                        .when_some(follow.clone().filter(|_|group=="pg-magpie"&&available(model)),|row,f|row.child(
                            div().id("follow-magpie").cursor_pointer().rounded(px(6.)).px(px(8.)).py(px(2.)).bg(alpha(theme::ACCENT,0.12)).text_color(color(theme::ACCENT_TEXT))
                            .child(if catalog.follow_magpie{"已跟随 Magpie"}else{"跟随 Magpie"}).on_click(move|_,w,cx|f(w,cx)))))
                    .into_any_element(),
            );
        }
        last_group = Some(group.clone());
        let name = model_display_name(model);
        let detail = picker_detail(model, &models, &name);
        let checked = current.as_ref() == Some(&model_key(model));
        if reveal && (highlighted == Some(index) || (highlight.is_none() && query.trim().is_empty() && checked)) {
            rows_scroll.handle.scroll_to_item(rows.len());
        }
        let border = if Some(index) == highlighted {
            alpha(theme::ACCENT, 0.6)
        } else if checked {
            alpha(theme::ACCENT, 0.32)
        } else {
            gpui_kit::transparent_black()
        };
        let on_model = on_model.clone();
        let chosen = model.clone();
        let reason=catalog.why(agent,model);
        let last=swap && catalog.last.get(agent.descriptor().id)==Some(&model_key(model));
        rows.push(
            h_flex()
                .id(("model-row", index)).test_support()
                .role(Role::Button)
                .aria_label(detail.as_ref().map_or_else(|| name.clone(), |label| format!("{name} · {label}")))
                .h(px(36.))
                .flex_none()
                .gap(px(10.))
                .px(px(10.))
                .rounded(px(7.))
                .border_1()
                .border_color(border)
                .when(Some(index) == highlighted, |this| this.bg(color(theme::HOVER)))
                .when(checked, |this| this.bg(alpha(theme::ACCENT, 0.12)))
                .when(reason.is_some(),|r|r.opacity(0.5))
                .when(reason.is_none(),|r|r.cursor_pointer().hover(|style|style.bg(color(theme::HOVER))))
                .child(
                    h_flex().flex_1().min_w_0().gap(px(7.))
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
                        .when_some(detail, |this, text| {
                            this.child(div().min_w_0().max_w(px(170.)).overflow_hidden().text_ellipsis().whitespace_nowrap()
                                .when(group != "pg-magpie", |d| d.font_family(mono.clone()))
                                .text_size(px(11.5)).text_color(color(theme::MUTED)).child(text))
                        }),
                )
                .when_some(magpie_group(model), |row, source| {
                    let tip = format!("{} · {source}\n{}", model_display_name(model), model.id);
                    row.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                })
                .when_some(reason,|row,msg|row.child(div().text_size(px(11.)).child(msg)))
                .when(last,|r|r.child(div().text_size(px(11.)).text_color(color(theme::ACCENT_TEXT)).child("上次使用")))
                .when(reason.is_none() && model.context_window > 0, |this| {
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
                .when(reason.is_none(),|r|r.on_click(move |_, window, cx| on_model(chosen.clone(), window, cx)))
                .into_any_element(),
        );
    }
    if rows.is_empty() {
        rows.push(div().p(px(16.)).text_size(px(13.)).text_color(color(theme::MUTED)).child("没有匹配的模型").into_any_element());
    }

    let effort_buttons = efforts.into_iter().map(|level| {
        let selected = level == thinking;
        let on_effort = on_effort.clone();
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
            .on_click(move |_, window, cx| on_effort(level, window, cx))
    });

    let up = on_move.clone();
    let down = on_move;
    v_flex()
        .w(px(width))
        .on_action(move |_: &MoveUp, _, cx| up(-1, cx))
        .on_action(move |_: &MoveDown, _, cx| down(1, cx))
        .rounded(px(14.))
        .overflow_hidden()
        .bg(color(theme::MENU))
        .border_1()
        .border_color(color(theme::MODEL_OPEN_BORDER))
        .shadow(vec![BoxShadow {
            color: theme::shadow(0.45, 0.12),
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
                .child(if swap { format!("为 {} 选择模型",agent.setup().name) } else if settings {"新对话默认模型".to_owned()} else {"选择模型".to_owned()})
                .when(!swap && width>480.,|r|r.child(h_flex().gap(px(5.)).text_size(px(12.)).font_weight(FontWeight::NORMAL).text_color(color(theme::MUTED))
                    .child(agents::mark(agent.setup(),15.))
                    .child(if settings {format!("按默认智能体 {} 过滤",agent.setup().name)}else{format!("{} 可用模型",agent.setup().name)})))
                .child(div().flex_1())
                .child(div().px(px(5.)).rounded(px(4.)).border_1().border_color(color(theme::LINE)).font_family(mono.clone()).text_size(px(10.5)).text_color(color(theme::FAINT)).child("esc")),
        )
        .children(note)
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
                .border_color(color(if search_focused { PICKER_SEARCH_FOCUS } else { theme::LINE }))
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
                                .id("model-rows").test_support()
                                .flex_1()
                                .min_h_0()
                                .px(px(8.))
                                .pb(px(8.))
                                .overflow_y_scroll()
                                .track_scroll(&rows_scroll.handle)
                                .children(rows),
                        ),
                ),
        )
        .when(!settings && !swap && agent != AgentKind::Gemini,|r|r.child(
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
        ))
        .into_any_element()
}

pub(crate) fn mode_icon(mode: PermissionMode) -> Lucide {
    match mode {
        PermissionMode::ReadOnly => Lucide::Lock,
        PermissionMode::Plan => Lucide::ListChecks,
        PermissionMode::Ask => Lucide::CircleCheck,
        PermissionMode::AcceptEdits => Lucide::Shield,
        PermissionMode::Auto => Lucide::Sparkles,
        PermissionMode::Bypass => Lucide::Zap,
    }
}

pub(crate) fn mode_color_of(mode: PermissionMode) -> Hsla {
    match mode {
        PermissionMode::ReadOnly | PermissionMode::Plan => color(theme::SLATE),
        PermissionMode::Ask | PermissionMode::AcceptEdits | PermissionMode::Auto => color(theme::ACCENT_TEXT),
        PermissionMode::Bypass => color(theme::ORANGE),
    }
}

fn mode_color(mode: PermissionMode) -> Hsla {
    mode_color_of(mode)
}

pub fn effort_label(level: Effort) -> &'static str {
    match level {
        Effort::Off => "关闭",
        Effort::Minimal => "最低",
        Effort::Low => "低",
        Effort::Medium => "中",
        Effort::High => "高",
        Effort::Xhigh => "极高",
        Effort::Max => "最高",
    }
}


#[cfg(test)]
mod selection_tests {
    use super::*;

    #[test]
    fn dock_countdown_follows_every_edge_and_corner_at_any_size() {
        for (w,h) in [(760_f32,224_f32),(348.,316.),(488.,153.)] {
            let r = 21.;
            let perimeter = 2. * (w + h - 4. * r) + std::f32::consts::TAU * r;
            for i in 0..=1000 {
                let fraction = i as f32 / 1000.;
                let mut last = (r,0.);
                let mut length = 0.;
                super::trace_countdown(w,h,fraction,|x,y| {
                    let dx = x - x.clamp(r,w-r);
                    let dy = y - y.clamp(r,h-r);
                    assert!((dx.hypot(dy) - r).abs() < 0.01, "{fraction} at {x},{y}");
                    length += (last.0-x).hypot(last.1-y);
                    last = (x,y);
                });
                assert!((length - fraction * perimeter).abs() < 0.1);
            }
        }
    }

    #[test]
    fn explicit_navigation_selects_first_or_last_from_an_unselected_dock() {
        assert_eq!(move_selection(None, 1, 3), 0);
        assert_eq!(move_selection(None, -1, 3), 2);
        assert_eq!(move_selection(Some(2), 1, 3), 0);
    }

    #[test]
    fn magpie_labels_disambiguate_routes_without_changing_the_composer_or_key() {
        let route = |id: &str, name: &str| Model {
            provider: "pg-magpie".into(), id: id.into(), name: name.into(), ..Default::default()
        };
        let models = [
            route("auto/flash", "Flash · routing group"),
            route("a/flash", "Flash · 公司 claude"),
            route("b/flash", "Flash · 青蛙"),
            route("litongxin/codex/gpt", "GPT · ChatGPT · litongxin"),
            route("workbuddy/deepseek", "DeepSeek"),
        ];
        for (model, group) in models.iter().zip(["路由组", "公司 claude", "青蛙", "litongxin", "workbuddy"]) {
            assert_eq!(picker_detail(model, &models, &model_display_name(model)).as_deref(), Some(group));
            assert_eq!(model_source(model), "Magpie");
            let found = picker_models(&models, Some("pg-magpie"), group);
            assert_eq!(found.len(), 1);
            assert_eq!(model_key(&found[0]), model_key(model));
        }
        assert_eq!(model_display_name(&models[2]), "Flash");
        assert_eq!(picker_models(&models, None, "a/flash").len(), 1);
        let same = [route("x/1", "M · X"), route("x/2", "M · X")];
        assert_eq!(picker_detail(&same[1], &same, "M").as_deref(), Some("X · x/2"));
        let native = Model { provider: "native:pi".into(), ..models[1].clone() };
        assert_eq!(picker_detail(&native, &models, "Flash"), None);
    }

    #[test]
    fn model_highlight_is_not_the_saved_model_or_an_automatic_first_row() {
        let a = Model { id:"one".into(), provider:"codex".into(), ..Default::default() };
        let b = Model { id:"two".into(), provider:"codex".into(), ..Default::default() };
        let models = [a, b.clone()];
        assert_eq!(highlighted_position(&models, None), None);
        assert_eq!(highlighted_position(&models, Some(&model_key(&b))), Some(1));
        assert_eq!(highlighted_position(&models[..1], Some(&model_key(&b))), None);
    }
}
