//! The window: an icon rail, the session sidebar, up to three panes of tabs
//! side by side, and the review panel on the right.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::{ActiveTheme as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, App, AppContext as _, BoxShadow, Context, Entity, EntityId, FocusHandle, Focusable, FontWeight,
    Global, InteractiveElement as _, IntoElement, KeyBinding, MouseButton, ParentElement as _, PathPromptOptions, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, actions, div, point, px, relative,
};

use crate::assets::MARK;
use crate::host::{self, PiHost};
use crate::pane::{Pane, Side};
use crate::review::{ReviewEvent, ReviewPanel};
use crate::session::{ItemKind, Pending, Session, SessionEvent, Status};
use crate::store::{self, Project, SessionSummary};
use crate::theme::{self, alpha, color};
use crate::timeline::{self, StepKind, command_of, step_kind};
use crate::widgets::{Reveal, entrance, icon_button, spinner, window_drag_area};

const CONTEXT: &str = "Workspace";
const RAIL_WIDTH: f32 = 56.;
const SIDEBAR_WIDTH: f32 = 288.;
const MIN_REVIEW_WIDTH: f32 = 360.;
const MIN_PANE_WIDTH: f32 = 380.;
const COMPACT_PANE_WIDTH: f32 = 280.;
const MAX_PANES: usize = 3;
/// Lines of command output kept in the terminal tab, per command.
const TERMINAL_TAIL: usize = 400;
const NEW_CHAT_KEY: &str = if cfg!(target_os = "macos") { "⌘N" } else { "Ctrl+N" };

actions!(
    peregrine,
    [
        Quit,
        NewChat,
        OpenProject,
        CloseTab,
        SplitRight,
        PreviousTab,
        NextTab,
        FocusPaneLeft,
        FocusPaneRight,
        ToggleSidebar,
        ToggleReview,
        ActivateTab1,
        ActivateTab2,
        ActivateTab3,
        ActivateTab4,
        ActivateTab5,
        ActivateTab6,
        ActivateTab7,
        ActivateTab8,
        ActivateTab9
    ]
);

pub fn key_bindings() -> Vec<KeyBinding> {
    // Cmd on macOS, Ctrl elsewhere.
    let key = |mac: &'static str, other: &'static str| if cfg!(target_os = "macos") { mac } else { other };
    let workspace = Some(CONTEXT);
    vec![
        KeyBinding::new(key("cmd-q", "ctrl-q"), Quit, None),
        KeyBinding::new(key("cmd-n", "ctrl-n"), NewChat, workspace),
        KeyBinding::new(key("cmd-t", "ctrl-t"), NewChat, workspace),
        KeyBinding::new(key("cmd-o", "ctrl-o"), OpenProject, workspace),
        KeyBinding::new(key("cmd-w", "ctrl-w"), CloseTab, workspace),
        KeyBinding::new(key("cmd-d", "ctrl-d"), SplitRight, workspace),
        KeyBinding::new(key("cmd-{", "ctrl-pageup"), PreviousTab, workspace),
        KeyBinding::new(key("cmd-}", "ctrl-pagedown"), NextTab, workspace),
        KeyBinding::new(key("alt-cmd-left", "ctrl-alt-left"), FocusPaneLeft, workspace),
        KeyBinding::new(key("alt-cmd-right", "ctrl-alt-right"), FocusPaneRight, workspace),
        KeyBinding::new(key("cmd-b", "ctrl-b"), ToggleSidebar, workspace),
        KeyBinding::new(key("cmd-\\", "ctrl-\\"), ToggleReview, workspace),
        KeyBinding::new(key("cmd-1", "ctrl-1"), ActivateTab1, workspace),
        KeyBinding::new(key("cmd-2", "ctrl-2"), ActivateTab2, workspace),
        KeyBinding::new(key("cmd-3", "ctrl-3"), ActivateTab3, workspace),
        KeyBinding::new(key("cmd-4", "ctrl-4"), ActivateTab4, workspace),
        KeyBinding::new(key("cmd-5", "ctrl-5"), ActivateTab5, workspace),
        KeyBinding::new(key("cmd-6", "ctrl-6"), ActivateTab6, workspace),
        KeyBinding::new(key("cmd-7", "ctrl-7"), ActivateTab7, workspace),
        KeyBinding::new(key("cmd-8", "ctrl-8"), ActivateTab8, workspace),
        KeyBinding::new(key("cmd-9", "ctrl-9"), ActivateTab9, workspace),
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewTab {
    Changes,
    Terminal,
}

fn pane_widths(available: f32, shares: &[f32]) -> Vec<f32> {
    let minimum = MIN_PANE_WIDTH.min(available / shares.len() as f32);
    let mut ordered: Vec<_> = shares.iter().copied().enumerate().collect();
    ordered.sort_by(|(_, left), (_, right)| left.total_cmp(right));
    let mut room = available;
    let mut remaining_share: f32 = shares.iter().sum();
    let mut widths = vec![0.; shares.len()];
    for (position, (index, share)) in ordered.into_iter().enumerate() {
        let remaining = shares.len() - position - 1;
        let width = if remaining == 0 {
            room
        } else {
            let maximum = room - minimum * remaining as f32;
            (room * share / remaining_share).max(minimum).min(maximum)
        };
        widths[index] = width;
        room -= width;
        remaining_share -= share;
    }
    widths
}

/// Lets closures without a workspace handle (menus, popovers) reach it.
struct CurrentWorkspace(WeakEntity<Workspace>);

impl Global for CurrentWorkspace {}

pub struct Workspace {
    focus_handle: FocusHandle,
    /// Session files on disk, grouped by project, plus folders opened this run.
    projects: Vec<Project>,
    /// Sessions with a timeline in memory: every open tab, plus closed tabs still running.
    open_sessions: Vec<Entity<Session>>,
    panes: Vec<Entity<Pane>>,
    /// Each pane's share of the width available to panes. They sum to 1.
    pane_shares: Vec<f32>,
    focused: usize,
    /// The first pane's session started without a project and may move into the first one found.
    initial_session: Option<Entity<Session>>,
    sidebar_open: bool,
    sidebar_peek: bool,
    review_open: bool,
    sidebar_reveal: Reveal,
    sidebar_overlay_reveal: Reveal,
    review_reveal: Reveal,
    /// When a conversation first showed up in the sidebar, for its row's entrance.
    row_added: HashMap<EntityId, Instant>,
    review_tab: ReviewTab,
    review: Entity<ReviewPanel>,
    dragging_divider: Option<usize>,
    /// A timer redraws elapsed times and expires dialogs while anything runs.
    ticking: bool,
    session_subscriptions: HashMap<EntityId, Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let handle = cx.entity().downgrade();
        cx.set_global(CurrentWorkspace(handle));
        let review = cx.new(|_| ReviewPanel::new());
        let review_subscription = cx.subscribe_in(&review, window, |_, _, event, window, cx| match event {
            ReviewEvent::Message(message) => window.push_notification(message.clone(), cx),
        });

        // A folder passed on the command line becomes the first project.
        let argument = std::env::args_os().nth(1).map(PathBuf::from).and_then(|path| path.canonicalize().ok());
        let mut workspace = Workspace {
            focus_handle: cx.focus_handle(),
            projects: Vec::new(),
            open_sessions: Vec::new(),
            panes: Vec::new(),
            pane_shares: Vec::new(),
            focused: 0,
            initial_session: None,
            sidebar_open: true,
            sidebar_peek: false,
            review_open: false,
            sidebar_reveal: Reveal::new(true),
            sidebar_overlay_reveal: Reveal::new(false),
            review_reveal: Reveal::new(false),
            row_added: HashMap::new(),
            review_tab: ReviewTab::Changes,
            review,
            dragging_divider: None,
            ticking: false,
            session_subscriptions: HashMap::new(),
            _subscriptions: vec![review_subscription],
        };
        let cwd = argument.clone().unwrap_or_else(store::home_dir);
        if let Some(cwd) = &argument {
            workspace.add_project(cwd.clone());
        }
        let session = cx.new(|cx| Session::new(cwd, cx));
        if argument.is_none() {
            workspace.initial_session = Some(session.clone());
        }
        let pane = workspace.make_pane(session, window, cx);
        workspace.panes.push(pane);
        workspace.pane_shares.push(1.);
        workspace.load_projects(cx);
        workspace.probe_pi(window, cx);
        let first = workspace.panes[0].clone();
        window.defer(cx, move |window, cx| first.update(cx, |pane, cx| pane.focus_input(window, cx)));
        workspace
    }

    /// Run `f` on the window's workspace once the current update has finished.
    pub fn with_global(
        window: &mut Window,
        cx: &mut App,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) {
        let Some(workspace) = cx.try_global::<CurrentWorkspace>().map(|current| current.0.clone()) else {
            return;
        };
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| f(workspace, window, cx)).ok();
        });
    }

    fn load_projects(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let scanned = cx.background_spawn(async { store::scan_projects() }).await;
            this.update(cx, |this, cx| {
                let opened: Vec<PathBuf> = this.projects.iter().map(|project| project.cwd.clone()).collect();
                this.projects = scanned;
                for cwd in opened {
                    this.add_project(cwd);
                }
                // A first chat started without a folder moves into the most recent project.
                let home = store::home_dir();
                let recent = this.projects.iter().map(|project| project.cwd.clone()).find(|cwd| *cwd != home);
                if let (Some(session), Some(cwd)) = (this.initial_session.take(), recent) {
                    session.update(cx, |session, cx| {
                        if session.items.is_empty() && session.file.is_none() {
                            session.cwd = cwd;
                            session.refresh_branch(cx);
                            cx.notify();
                        }
                    });
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Ask pi which models are configured, then fill in defaults.
    fn probe_pi(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(binary) = cx.global::<PiHost>().binary.clone() else {
            window.push_notification("找不到 pi。运行 script/fetch-pi.sh 下载，或设置 PEREGRINE_PI_BIN。", cx);
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(host::probe(binary)).await;
            this.update_in(cx, |this, window, cx| {
                let host = cx.global_mut::<PiHost>();
                host.probed = true;
                match result {
                    Ok(probe) => {
                        host.models = probe.models;
                        let current = probe.state.as_ref().and_then(|state| state.model.clone()).filter(|model| model.is_configured());
                        host.default_model = current.or_else(|| host.models.first().cloned());
                        if let Some(state) = probe.state {
                            host.default_thinking = state.thinking_level;
                        }
                    }
                    Err(error) => log::error!("probing pi failed: {error}"),
                }
                let default_model = host.default_model.clone();
                let default_thinking = host.default_thinking;
                if default_model.is_none() {
                    window.push_notification("pi 还没有可用的模型。在终端运行 pi 并执行 /login，或配置 models.json。", cx);
                }
                for session in &this.open_sessions {
                    session.update(cx, |session, cx| {
                        if session.model.is_none() {
                            session.model = default_model.clone();
                            session.thinking = default_thinking;
                            cx.notify();
                        }
                    });
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn add_project(&mut self, cwd: PathBuf) {
        if !self.projects.iter().any(|project| project.cwd == cwd) {
            self.projects.insert(0, Project { cwd, sessions: Vec::new() });
        }
    }

    pub fn project_dirs(&self) -> Vec<PathBuf> {
        let home = store::home_dir();
        self.projects.iter().map(|project| project.cwd.clone()).filter(|cwd| *cwd != home).collect()
    }

    pub fn can_split(&self) -> bool {
        self.panes.len() < MAX_PANES
    }

    // -----------------------------------------------------------------------
    // Sessions
    // -----------------------------------------------------------------------

    fn make_pane(&mut self, session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Entity<Pane> {
        self.track(&session, window, cx);
        let workspace = cx.entity().downgrade();
        let review = self.review.clone();
        cx.new(|cx| Pane::new(workspace, review, session, window, cx))
    }

    fn track(&mut self, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_sessions.contains(session) {
            return;
        }
        let subscription = cx.subscribe_in(session, window, Self::on_session_event);
        self.session_subscriptions.insert(session.entity_id(), subscription);
        self.open_sessions.push(session.clone());
    }

    fn pane_index(&self, id: EntityId) -> Option<usize> {
        self.panes.iter().position(|pane| pane.entity_id() == id)
    }

    fn pane_of(&self, session: &Entity<Session>, cx: &App) -> Option<usize> {
        self.panes.iter().position(|pane| pane.read(cx).contains(session))
    }

    /// Shown as the active tab of some pane.
    fn is_visible(&self, session: &Entity<Session>, cx: &App) -> bool {
        self.panes.iter().any(|pane| pane.read(cx).active_session() == Some(session))
    }

    fn focused_session(&self, cx: &App) -> Option<Entity<Session>> {
        self.panes.get(self.focused).and_then(|pane| pane.read(cx).active_session().cloned())
    }

    fn focus_pane(&mut self, index: usize, focus_input: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.panes.get(index).cloned() else {
            return;
        };
        self.focused = index;
        if focus_input {
            pane.update(cx, |pane, cx| pane.focus_input(window, cx));
        }
        cx.notify();
    }

    pub fn focus_pane_by_id(&mut self, id: EntityId, focus_input: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.pane_index(id) {
            self.focus_pane(index, focus_input, window, cx);
        }
    }

    /// Show `session`: focus its tab if it is open anywhere, otherwise open it next to the focused tab.
    fn open_session(&mut self, session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        let index = match self.pane_of(&session, cx) {
            Some(index) => index,
            None => {
                self.track(&session, window, cx);
                self.focused.min(self.panes.len() - 1)
            }
        };
        let pane = self.panes[index].clone();
        // An untouched new chat gives its place to the conversation being opened.
        let replaced = pane.read(cx).active_session().cloned().filter(|current| *current != session && pane.read(cx).is_untouched(cx));
        pane.update(cx, |pane, cx| {
            if pane.contains(&session) {
                pane.activate_session(&session, window, cx);
            } else {
                pane.insert_tab(pane.active + 1, session.clone(), window, cx);
            }
            if let Some(replaced) = &replaced {
                pane.remove_tab(replaced, window, cx);
            }
        });
        if let Some(replaced) = replaced {
            self.retire(&replaced, cx);
        }
        self.focus_pane(index, true, window, cx);
    }

    fn open_stored(&mut self, summary: &SessionSummary, window: &mut Window, cx: &mut Context<Self>) {
        let existing = self.open_sessions.iter().find(|session| session.read(cx).file.as_ref() == Some(&summary.path)).cloned();
        let session = existing.unwrap_or_else(|| cx.new(|cx| Session::open(summary, cx)));
        self.open_session(session, window, cx);
    }

    /// A new chat in the pane, reusing its active tab when that is an untouched new chat.
    pub fn new_tab_in(&mut self, pane_id: EntityId, cwd: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.pane_index(pane_id) else {
            return;
        };
        let pane = self.panes[index].clone();
        let current = pane.read(cx).active_session().cloned();
        let cwd = cwd
            .or_else(|| current.as_ref().map(|session| session.read(cx).cwd.clone()))
            .or_else(|| self.project_dirs().into_iter().next())
            .unwrap_or_else(store::home_dir);
        match current.filter(|_| pane.read(cx).is_untouched(cx)) {
            Some(session) => session.update(cx, |session, cx| {
                if session.cwd != cwd {
                    session.cwd = cwd;
                    session.refresh_branch(cx);
                }
                cx.notify();
            }),
            None => {
                let session = cx.new(|cx| Session::new(cwd, cx));
                self.track(&session, window, cx);
                pane.update(cx, |pane, cx| pane.insert_tab(pane.active + 1, session, window, cx));
            }
        }
        self.focus_pane(index, true, window, cx);
    }

    fn new_chat(&mut self, cwd: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pane) = self.panes.get(self.focused) {
            let id = pane.entity_id();
            self.new_tab_in(id, cwd, window, cx);
        }
    }

    /// Called after a pane sent a prompt: the session now belongs in the sidebar.
    pub fn session_started(&mut self, pane_id: EntityId, cx: &mut Context<Self>) {
        if let Some(session) = self.pane_index(pane_id).and_then(|index| self.panes[index].read(cx).active_session().cloned()) {
            let cwd = session.read(cx).cwd.clone();
            if session.read(cx).turns() <= 1 {
                self.row_added.insert(session.entity_id(), Instant::now());
            }
            self.add_project(cwd);
            if self.initial_session.as_ref() == Some(&session) {
                self.initial_session = None;
            }
        }
        self.ensure_ticking(cx);
        cx.notify();
    }

    fn open_project(&mut self, pane_id: Option<EntityId>, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("打开项目".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = paths.await else {
                return;
            };
            let Some(cwd) = paths.pop() else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                this.add_project(cwd.clone());
                match pane_id {
                    Some(id) => this.new_tab_in(id, Some(cwd), window, cx),
                    None => this.new_chat(Some(cwd), window, cx),
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn open_project_into(&mut self, pane_id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        self.open_project(Some(pane_id), window, cx);
    }

    // -----------------------------------------------------------------------
    // Tabs and panes
    // -----------------------------------------------------------------------

    pub fn close_tab(&mut self, pane_id: EntityId, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.pane_index(pane_id) else {
            return;
        };
        let pane = self.panes[index].clone();
        let (busy, title, cwd) = {
            let session = session.read(cx);
            (session.status() != Status::Idle, session.title.clone(), session.cwd.clone())
        };
        if !pane.update(cx, |pane, cx| pane.remove_tab(session, window, cx)) {
            return;
        }
        if busy {
            window.push_notification(format!("「{title}」仍在后台运行，侧栏里随时能打开"), cx);
        }
        if pane.read(cx).tabs.is_empty() {
            if self.panes.len() > 1 {
                self.remove_pane(index);
            } else {
                let fresh = cx.new(|cx| Session::new(cwd, cx));
                self.track(&fresh, window, cx);
                pane.update(cx, |pane, cx| pane.insert_tab(0, fresh, window, cx));
            }
        }
        self.retire(session, cx);
        let focused = self.focused;
        self.focus_pane(focused, true, window, cx);
    }

    pub fn close_other_tabs(&mut self, pane_id: EntityId, keep: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.pane_index(pane_id) else {
            return;
        };
        let others: Vec<Entity<Session>> = self.panes[index].read(cx).tabs.iter().filter(|tab| *tab != keep).cloned().collect();
        for session in &others {
            self.close_tab(pane_id, session, window, cx);
        }
        self.panes[index].clone().update(cx, |pane, cx| pane.activate_session(keep, window, cx));
    }

    fn close_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.panes.get(self.focused).cloned() else {
            return;
        };
        if let Some(session) = pane.read(cx).active_session().cloned() {
            self.close_tab(pane.entity_id(), &session, window, cx);
        }
    }

    fn remove_pane(&mut self, index: usize) {
        self.panes.remove(index);
        let share = self.pane_shares.remove(index);
        // The neighbour on the left takes the space, or the one on the right for the first pane.
        let heir = index.saturating_sub(1).min(self.pane_shares.len().saturating_sub(1));
        if let Some(heir_share) = self.pane_shares.get_mut(heir) {
            *heir_share += share;
        }
        if self.focused >= index && self.focused > 0 {
            self.focused -= 1;
        }
        self.focused = self.focused.min(self.panes.len().saturating_sub(1));
    }

    /// Move `session` from pane `from` to pane `to` at `index`, where it becomes the active tab.
    pub fn move_tab(&mut self, from: EntityId, to: EntityId, session: Entity<Session>, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(from_index), Some(to_index)) = (self.pane_index(from), self.pane_index(to)) else {
            return;
        };
        let source = self.panes[from_index].clone();
        let target = self.panes[to_index].clone();
        let Some(at) = source.read(cx).tabs.iter().position(|tab| *tab == session) else {
            return;
        };
        if from_index == to_index {
            let index = if at < index { index - 1 } else { index };
            source.update(cx, |pane, cx| {
                if index != at {
                    pane.remove_tab(&session, window, cx);
                    pane.insert_tab(index, session.clone(), window, cx);
                } else {
                    pane.activate(at, window, cx);
                }
            });
            self.focus_pane(to_index, true, window, cx);
            return;
        }
        source.update(cx, |pane, cx| pane.remove_tab(&session, window, cx));
        target.update(cx, |pane, cx| pane.insert_tab(index, session.clone(), window, cx));
        let mut to_index = to_index;
        if source.read(cx).tabs.is_empty() {
            self.remove_pane(from_index);
            if from_index < to_index {
                to_index -= 1;
            }
        }
        self.focus_pane(to_index, true, window, cx);
    }

    /// Open a new pane beside `pane_id`. The tab moves there, or a new chat
    /// starts there when the tab is the only one in its pane.
    pub fn split(&mut self, pane_id: EntityId, session: Entity<Session>, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_split() {
            window.push_notification("最多并排 3 个窗格", cx);
            return;
        }
        let Some(target) = self.pane_index(pane_id) else {
            return;
        };
        let source = self.pane_of(&session, cx);
        let source_tabs = source.map(|index| self.panes[index].read(cx).tabs.len()).unwrap_or(0);
        let moving = source.is_some() && (source_tabs > 1 || source != Some(target));
        let content = if moving {
            if let Some(source) = source {
                self.panes[source].clone().update(cx, |pane, cx| pane.remove_tab(&session, window, cx));
            }
            session
        } else {
            let cwd = session.read(cx).cwd.clone();
            cx.new(|cx| Session::new(cwd, cx))
        };
        let pane = self.make_pane(content, window, cx);
        let insert_at = if side == Side::Right { target + 1 } else { target };
        let half = self.pane_shares[target] / 2.;
        self.pane_shares[target] = half;
        self.panes.insert(insert_at, pane);
        self.pane_shares.insert(insert_at, half);

        let mut new_index = insert_at;
        if let Some(source) = source.map(|index| if index >= insert_at { index + 1 } else { index })
            && self.panes[source].read(cx).tabs.is_empty()
        {
            self.remove_pane(source);
            if source < new_index {
                new_index -= 1;
            }
        }
        self.focus_pane(new_index, true, window, cx);
    }

    pub fn move_to_other_pane(&mut self, pane_id: EntityId, session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.pane_index(pane_id) else {
            return;
        };
        if self.panes.len() == 1 {
            self.split(pane_id, session, Side::Right, window, cx);
            return;
        }
        let target = self.panes[(index + 1) % self.panes.len()].clone();
        let end = target.read(cx).tabs.len();
        self.move_tab(pane_id, target.entity_id(), session, end, window, cx);
    }

    fn split_focused(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.panes.get(self.focused).cloned() else {
            return;
        };
        if let Some(session) = pane.read(cx).active_session().cloned() {
            self.split(pane.entity_id(), session, Side::Right, window, cx);
        }
    }

    fn cycle_tab(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.panes.get(self.focused).cloned() else {
            return;
        };
        pane.update(cx, |pane, cx| {
            let count = pane.tabs.len() as isize;
            let next = (pane.active as isize + delta).rem_euclid(count.max(1)) as usize;
            pane.activate(next, window, cx);
            pane.focus_input(window, cx);
        });
        cx.notify();
    }

    fn activate_tab_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.panes.get(self.focused).cloned() else {
            return;
        };
        pane.update(cx, |pane, cx| {
            if index < pane.tabs.len() {
                pane.activate(index, window, cx);
                pane.focus_input(window, cx);
            }
        });
        cx.notify();
    }

    fn focus_neighbour(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let next = (self.focused as isize + delta).clamp(0, self.panes.len() as isize - 1) as usize;
        self.focus_pane(next, true, window, cx);
    }

    pub fn open_review(&mut self, terminal: bool, cx: &mut Context<Self>) {
        self.review_open = true;
        self.sidebar_peek = false;
        self.review_tab = if terminal { ReviewTab::Terminal } else { ReviewTab::Changes };
        cx.notify();
    }

    /// Open the changes tab and scroll it to one file's diff.
    pub fn jump_to_file(&mut self, path: &str, cx: &mut Context<Self>) {
        self.open_review(false, cx);
        self.review.update(cx, |review, cx| review.jump_to(path, cx));
    }

    pub fn toggle_review(&mut self, cx: &mut Context<Self>) {
        self.review_open = !self.review_open;
        self.sidebar_peek = false;
        cx.notify();
    }

    fn pane_room(&self, viewport: f32) -> f32 {
        viewport - RAIL_WIDTH - self.panes.len().saturating_sub(1) as f32
    }

    fn review_overlays(&self, room: f32) -> bool {
        room < self.panes.len() as f32 * COMPACT_PANE_WIDTH + MIN_REVIEW_WIDTH
    }

    fn sidebar_fits(&self, room: f32) -> bool {
        let review = if self.review_open && !self.review_overlays(room) { MIN_REVIEW_WIDTH } else { 0. };
        room - SIDEBAR_WIDTH - review >= self.panes.len() as f32 * MIN_PANE_WIDTH
    }

    fn toggle_sidebar(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.sidebar_fits(self.pane_room(f32::from(window.viewport_size().width))) {
            self.sidebar_open = !self.sidebar_open;
        } else {
            self.sidebar_peek = !self.sidebar_peek;
        }
        cx.notify();
    }

    fn resize_divider(&mut self, x: f32, total: f32, cx: &mut Context<Self>) {
        let Some(index) = self.dragging_divider.filter(|&index| index < self.panes.len()) else {
            return;
        };
        let count = self.panes.len();
        let mut widths = pane_widths(total, &self.pane_shares);
        let start = widths[..index - 1].iter().sum::<f32>() + (index - 1) as f32;
        let pair = widths[index - 1] + widths[index];
        let minimum = MIN_PANE_WIDTH.min(total / count as f32).min(pair / 2.);
        let left = (x - start - 0.5).clamp(minimum, pair - minimum);
        if (left - widths[index - 1]).abs() >= 0.5 {
            widths[index - 1] = left;
            widths[index] = pair - left;
            self.pane_shares = widths.into_iter().map(|width| width / total).collect();
            cx.notify();
        }
    }

    /// Let go of a session nobody looks at: stop its idle process and drop it from memory.
    fn retire(&mut self, session: &Entity<Session>, cx: &mut Context<Self>) {
        if self.pane_of(session, cx).is_some() {
            return;
        }
        session.update(cx, |session, cx| session.release_if_idle(cx));
        self.forget_if_idle(session, cx);
    }

    /// Drop an idle session without a tab from memory. It reloads from its file.
    fn forget_if_idle(&mut self, session: &Entity<Session>, cx: &mut Context<Self>) {
        let (status, has_process, file, cwd, title, empty) = {
            let session = session.read(cx);
            (session.status(), session.has_process(), session.file.clone(), session.cwd.clone(), session.title.to_string(), session.items.is_empty())
        };
        if status != Status::Idle || has_process {
            return;
        }
        // An untouched chat leaves no row behind, even though pi already picked its file name.
        if let Some(path) = file.filter(|_| !empty) {
            let summary = SessionSummary { path, cwd: cwd.clone(), title, modified: SystemTime::now() };
            self.add_project(cwd.clone());
            if let Some(project) = self.projects.iter_mut().find(|project| project.cwd == cwd) {
                project.sessions.retain(|stored| stored.path != summary.path);
                project.sessions.insert(0, summary);
            }
        } else if !empty {
            // Not saved yet: keep it until pi has written the file.
            return;
        }
        self.open_sessions.retain(|open| open != session);
        self.session_subscriptions.remove(&session.entity_id());
        self.row_added.remove(&session.entity_id());
    }

    fn on_session_event(&mut self, session: &Entity<Session>, event: &SessionEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            SessionEvent::FilesMayHaveChanged => {
                let cwd = session.read(cx).cwd.clone();
                if self.review.read(cx).cwd() == Some(cwd.as_path()) {
                    self.review.update(cx, |review, cx| review.refresh(cx));
                }
            }
            SessionEvent::RestoreDraft(text) => {
                let showing = self.panes.iter().find(|pane| pane.read(cx).active_session() == Some(session)).cloned();
                match showing {
                    Some(pane) => pane.update(cx, |pane, cx| pane.restore_draft(text, window, cx)),
                    None => session.update(cx, |session, _| {
                        session.draft = if session.draft.trim().is_empty() { text.clone() } else { format!("{text}\n\n{}", session.draft) };
                    }),
                }
            }
            SessionEvent::Notify(message) => window.push_notification(message.clone(), cx),
            SessionEvent::Updated => {
                if session.read(cx).status() != Status::Idle {
                    self.ensure_ticking(cx);
                }
                self.retire(session, cx);
                cx.notify();
            }
            SessionEvent::Finished => {
                if !self.is_visible(session, cx) {
                    session.update(cx, |session, _| session.unread = true);
                }
                if self.pane_of(session, cx).is_none() {
                    let title = session.read(cx).title.clone();
                    window.push_notification(format!("「{title}」已完成，在侧栏里打开查看"), cx);
                }
                self.retire(session, cx);
                cx.notify();
            }
        }
    }

    /// Redraw once a second while a session runs, so elapsed times advance and dialogs expire.
    fn ensure_ticking(&mut self, cx: &mut Context<Self>) {
        if self.ticking {
            return;
        }
        self.ticking = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let busy = this
                    .update(cx, |this, cx| {
                        let mut busy = false;
                        for session in this.open_sessions.clone() {
                            session.update(cx, |session, cx| session.expire_dialogs(cx));
                            busy |= session.read(cx).status() != Status::Idle;
                        }
                        this.ticking = busy;
                        cx.notify();
                        busy
                    })
                    .unwrap_or(false);
                if !busy {
                    break;
                }
            }
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // Rendering
    // -----------------------------------------------------------------------

    fn render_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let waiting_elsewhere = self
            .open_sessions
            .iter()
            .any(|session| session.read(cx).status() == Status::NeedsApproval && !self.is_visible(session, cx));
        let rail_button = |id: &'static str, glyph: Lucide| {
            h_flex()
                .id(id)
                .relative()
                .size(px(36.))
                .flex_none()
                .justify_center()
                .rounded(px(9.))
                .text_color(color(theme::MUTED))
                .cursor_pointer()
                .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT_2)))
                .child(Icon::new(glyph).size(px(16.)))
        };
        let todo = |what: &'static str| {
            move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut App| window.push_notification(format!("{what}还在做"), cx)
        };

        v_flex()
            .w(px(RAIL_WIDTH))
            .flex_none()
            .h_full()
            .items_center()
            .gap(px(4.))
            .bg(color(theme::SIDE))
            .child(window_drag_area(div().id("rail-drag").w_full().h(px(48.)).flex_none()))
            .child(
                rail_button("rail-home", Lucide::House)
                    .bg(color(theme::RAISED_2))
                    .text_color(color(theme::TEXT))
                    .when(waiting_elsewhere, |this| {
                        this.child(
                            div()
                                .absolute()
                                .top(px(5.))
                                .right(px(5.))
                                .size(px(9.))
                                .rounded_full()
                                .border_2()
                                .border_color(color(theme::SIDE))
                                .bg(color(theme::ACCENT)),
                        )
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.sidebar_open = true;
                        this.sidebar_peek = true;
                        cx.notify();
                    })),
            )
            .child(rail_button("rail-search", Lucide::Search).on_click(todo("搜索")))
            .child(rail_button("rail-automation", Lucide::Clock).on_click(todo("自动化")))
            .child(rail_button("rail-terminal", Lucide::SquareTerminal).on_click(cx.listener(|this, _, _, cx| this.open_review(true, cx))))
            .child(div().flex_1())
            .child(rail_button("rail-settings", Lucide::Cog).on_click(todo("设置")))
            .child(
                div()
                    .size(px(28.))
                    .mt(px(6.))
                    .mb(px(16.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(color(0x3a3a3f))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color(theme::TEXT_2))
                    .child("W"),
            )
    }

    fn render_sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let home = store::home_dir();
        let mut rows: Vec<AnyElement> = vec![section_label("项目")];
        let mut recent: Vec<AnyElement> = Vec::new();
        for (project_index, project) in self.projects.iter().enumerate() {
            let flat = project.cwd == home;
            if !flat {
                let cwd = project.cwd.clone();
                rows.push(
                    h_flex()
                        .id(("project", project_index))
                        .group("project")
                        .h(px(32.))
                        .flex_none()
                        .pl(px(10.))
                        .pr(px(6.))
                        .gap(px(10.))
                        .rounded(px(9.))
                        .text_size(px(14.))
                        .text_color(color(theme::TEXT_2))
                        .child(Icon::new(Lucide::Folder).size(px(16.)).text_color(color(theme::MUTED)))
                        .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(project.name()))
                        .child(
                            div().invisible().group_hover("project", |style| style.visible()).child(
                                icon_button(("new-in-project", project_index), Lucide::Plus, 24.)
                                    .on_click(cx.listener(move |this, _, window, cx| this.new_chat(Some(cwd.clone()), window, cx))),
                            ),
                        )
                        .into_any_element(),
                );
            }
            let target = if flat { &mut recent } else { &mut rows };

            let open: Vec<&Entity<Session>> = self
                .open_sessions
                .iter()
                .filter(|session| {
                    let session = session.read(cx);
                    session.cwd == project.cwd && (!session.items.is_empty() || session.file.is_some())
                })
                .collect();
            for session in &open {
                target.push(self.render_open_row(session, flat, window, cx));
            }
            let open_files: Vec<PathBuf> = open.iter().filter_map(|session| session.read(cx).file.clone()).collect();
            for summary in project.sessions.iter().filter(|summary| !open_files.contains(&summary.path)) {
                target.push(self.render_stored_row(summary, flat, cx));
            }
        }
        // Chats started outside any project.
        let outside: Vec<Entity<Session>> = self
            .open_sessions
            .iter()
            .filter(|session| {
                let session = session.read(cx);
                !self.projects.iter().any(|project| project.cwd == session.cwd) && (!session.items.is_empty() || session.file.is_some())
            })
            .cloned()
            .collect();
        for session in &outside {
            recent.push(self.render_open_row(session, true, window, cx));
        }
        if !recent.is_empty() {
            rows.push(section_label("最近"));
            rows.extend(recent);
        }

        v_flex()
            .w(px(SIDEBAR_WIDTH))
            .flex_none()
            .h_full()
            .pl(px(4.))
            .pr(px(10.))
            .pb(px(14.))
            .bg(color(theme::SIDE))
            .child(window_drag_area(div().id("sidebar-drag").w_full().h(px(48.)).flex_none()))
            .child(
                h_flex()
                    .h(px(34.))
                    .flex_none()
                    .mb(px(8.))
                    .pl(px(10.))
                    .pr(px(6.))
                    .gap(px(8.))
                    .child(gpui_kit::svg().path(MARK).size(px(20.)).text_color(color(theme::ACCENT)))
                    .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child("Peregrine"))
                    .child(div().flex_1())
                    .child(icon_button("sidebar-filter", Lucide::ListFilter, 28.).on_click(|_, window, cx| window.push_notification("筛选还在做", cx)))
                    .child(icon_button("sidebar-search", Lucide::Search, 28.).on_click(|_, window, cx| window.push_notification("搜索还在做", cx))),
            )
            .child(
                h_flex()
                    .id("sidebar-new-chat")
                    .h(px(34.))
                    .flex_none()
                    .px(px(10.))
                    .gap(px(10.))
                    .rounded(px(9.))
                    .text_size(px(14.))
                    .text_color(color(theme::TEXT_2))
                    .cursor_pointer()
                    .hover(|style| style.bg(color(theme::HOVER)))
                    .child(Icon::new(Lucide::SquarePen).size(px(16.)).text_color(color(theme::MUTED)))
                    .child(div().flex_1().child("新对话"))
                    .child(div().text_size(px(12.)).text_color(color(theme::FAINT)).child(NEW_CHAT_KEY))
                    .on_click(cx.listener(|this, _, window, cx| this.new_chat(None, window, cx))),
            )
            .child(
                v_flex()
                    .id("session-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows)
                    .when(self.projects.is_empty(), |this| {
                        this.child(
                            h_flex()
                                .id("sidebar-open-project")
                                .h(px(34.))
                                .px(px(10.))
                                .gap(px(10.))
                                .rounded(px(9.))
                                .text_size(px(13.5))
                                .text_color(color(theme::MUTED))
                                .cursor_pointer()
                                .hover(|style| style.bg(color(theme::HOVER)))
                                .child(Icon::new(Lucide::FolderPlus).size(px(16.)))
                                .child("打开项目…")
                                .on_click(cx.listener(|this, _, window, cx| this.open_project(None, window, cx))),
                        )
                    }),
            )
    }

    fn render_open_row(&self, session: &Entity<Session>, flat: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // A new conversation slides in from the left with a brief accent wash.
        let shown = entrance(self.row_added.get(&session.entity_id()).copied(), Duration::from_millis(450), window);
        let focused = self.focused_session(cx).as_ref() == Some(session);
        let visible = self.is_visible(session, cx);
        let state = session.read(cx);
        let status = state.status();
        let meta: Option<AnyElement> = match status {
            Status::Running => Some(spinner(13.)),
            Status::NeedsApproval => {
                let label = match state.pending() {
                    Some(Pending::Dialog { request, .. }) => match request.method.as_str() {
                        "select" => "待选择",
                        "confirm" => "待确认",
                        _ => "待填写",
                    },
                    _ => "待审批",
                };
                Some(
                    div()
                        .h(px(19.))
                        .px(px(7.))
                        .flex()
                        .items_center()
                        .rounded(px(10.))
                        .text_size(px(11.5))
                        .text_color(color(theme::ACCENT_TEXT))
                        .whitespace_nowrap()
                        .child(label)
                        // The pill breathes while it waits.
                        .with_animation(
                            ("wait-pill", session.entity_id().as_u64()),
                            Animation::new(Duration::from_secs(2)).repeat().with_easing(gpui_kit::pulsating_between(0., 1.)),
                            |pill, breath| pill.bg(alpha(theme::ACCENT, 0.13 + 0.11 * breath)),
                        )
                        .into_any_element(),
                )
            }
            Status::Idle if state.unread => Some(div().size(px(7.)).mr(px(3.)).rounded_full().bg(color(theme::BLUE)).into_any_element()),
            Status::Idle => {
                let (added, removed) = timeline::line_counts(&state.items);
                (added + removed > 0).then(|| timeline::line_counts_inline(added, removed, cx))
            }
        };
        let activity = state.activity().filter(|_| status != Status::Idle).map(|what| {
            let elapsed = state.live.as_ref().map(|live| elapsed_text(live.started.elapsed())).unwrap_or_default();
            (what, elapsed)
        });
        let title = state.title.clone();
        let target = session.clone();
        session_row(("open-session", session.entity_id().as_u64()), title, flat, focused, visible && !focused)
            .when_some(meta, |this, meta| this.child(meta))
            .when_some(activity, |this, (what, elapsed)| {
                let tint = if status == Status::NeedsApproval { alpha(theme::ACCENT_TEXT, 0.7) } else { color(theme::FAINT) };
                this.h_auto()
                    .min_h(px(48.))
                    .py(px(7.))
                    .flex_wrap()
                    .gap_y(px(1.))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(8.))
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(11.5))
                            .text_color(tint)
                            .whitespace_nowrap()
                            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().child(what))
                            .child(div().flex_none().child(elapsed)),
                    )
            })
            .when(shown < 1., |this| {
                let base = color(if focused { theme::RAISED_2 } else { theme::SIDE });
                this.relative().left(px((shown - 1.) * 8.)).opacity(shown).bg(base.blend(alpha(theme::ACCENT, 0.14 * (1. - shown))))
            })
            .on_click(cx.listener(move |this, _, window, cx| this.open_session(target.clone(), window, cx)))
            .into_any_element()
    }

    fn render_stored_row(&self, summary: &SessionSummary, flat: bool, cx: &mut Context<Self>) -> AnyElement {
        let id = SharedString::from(summary.path.display().to_string());
        let target = summary.clone();
        session_row(id, summary.title.clone().into(), flat, false, false)
            .child(div().text_size(px(12.)).text_color(color(theme::FAINT)).whitespace_nowrap().child(relative_time(summary.modified)))
            .on_click(cx.listener(move |this, _, window, cx| this.open_stored(&target, window, cx)))
            .into_any_element()
    }

    fn render_panes(&self, widths: &[f32], origin: f32, available: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let mut children: Vec<AnyElement> = Vec::new();
        let mut offsets: Vec<f32> = Vec::new();
        let mut offset = 0.;
        for (index, (pane, &width)) in self.panes.iter().zip(widths).enumerate() {
            if index > 0 {
                offsets.push(offset + 0.5);
                offset += 1.;
                children.push(div().flex_none().w(px(1.)).h_full().bg(color(theme::LINE_SOFT)).into_any_element());
            }
            offset += width;
            children.push(
                div()
                    .h_full()
                    .w(px(width))
                    .flex_none()
                    .child(pane.clone())
                    .into_any_element(),
            );
        }
        let dragging = self.dragging_divider;
        let dividers = offsets.into_iter().enumerate().map(|(position, x)| {
            let index = position + 1;
            let lit = dragging == Some(index);
            div()
                .id(("divider", index))
                .group("divider")
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(x - 4.))
                .w(px(9.))
                .flex()
                .justify_center()
                .cursor_col_resize()
                .child(
                    div()
                        .w(px(1.))
                        .h_full()
                        .when(lit, |this| this.bg(alpha(theme::ACCENT, 0.6)))
                        .group_hover("divider", |style| style.bg(alpha(theme::ACCENT, 0.6))),
                )
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| {
                    this.dragging_divider = Some(index);
                    window.prevent_default();
                    cx.stop_propagation();
                    cx.notify();
                }))
        });

        h_flex()
            .id("panes")
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .bg(color(theme::MAIN))
            .children(children)
            .children(dividers)
            .on_mouse_move(cx.listener(move |this, event: &gpui_kit::MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    this.resize_divider(f32::from(event.position.x) - origin, available, cx);
                } else if this.dragging_divider.take().is_some() {
                    cx.notify();
                }
            }))
            .capture_any_mouse_up(cx.listener(move |this, event: &gpui_kit::MouseUpEvent, _, cx| {
                if event.button == MouseButton::Left && this.dragging_divider.is_some() {
                    this.resize_divider(f32::from(event.position.x) - origin, available, cx);
                    this.dragging_divider = None;
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, cx| {
                if this.dragging_divider.take().is_some() {
                    cx.notify();
                }
            }))
    }

    fn render_review(&self, width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let change_count = self.review.read(cx).file_count();
        let body = match self.review_tab {
            ReviewTab::Changes => div().flex_1().min_h_0().child(self.review.clone()).into_any_element(),
            ReviewTab::Terminal => self.render_terminal(cx),
        };
        let tab = |id: &'static str, label: &'static str, which: ReviewTab, count: Option<usize>| {
            let on = self.review_tab == which;
            h_flex()
                .id(id)
                .h_full()
                .gap(px(7.))
                .text_size(px(14.))
                .cursor_pointer()
                .when(on, |this| this.text_color(color(theme::TEXT)).font_weight(FontWeight::MEDIUM).border_b_2().border_color(color(theme::ACCENT)))
                .when(!on, |this| this.text_color(color(theme::MUTED)).hover(|style| style.text_color(color(theme::TEXT_2))))
                .child(div().pt(px(if on { 2. } else { 0. })).child(label))
                .when_some(count, |this, count| {
                    this.child(
                        div()
                            .px(px(6.))
                            .rounded(px(5.))
                            .bg(color(theme::RAISED_2))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(color(theme::MUTED))
                            .child(count.to_string()),
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.review_tab = which;
                    cx.notify();
                }))
        };

        v_flex()
            .w(px(width))
            .flex_none()
            .h_full()
            .bg(color(theme::PANEL))
            .border_l_1()
            .border_color(color(theme::LINE))
            .child(
                h_flex()
                    .h(px(52.))
                    .flex_none()
                    .gap(px(18.))
                    .pl(px(18.))
                    .pr(px(10.))
                    .border_b_1()
                    .border_color(color(theme::LINE_SOFT))
                    .child(tab("review-tab-changes", "改动", ReviewTab::Changes, Some(change_count)))
                    .child(tab("review-tab-terminal", "终端", ReviewTab::Terminal, None))
                    .child(window_drag_area(div().id("review-drag").flex_1().h_full()))
                    .child(icon_button("close-review", Lucide::X, 28.).on_click(cx.listener(|this, _, _, cx| this.toggle_review(cx)))),
            )
            .child(body)
    }

    /// Every command the focused conversation ran, with its output.
    fn render_terminal(&self, cx: &mut Context<Self>) -> AnyElement {
        let blocks: Vec<(String, String, bool)> = self
            .focused_session(cx)
            .map(|session| {
                session
                    .read(cx)
                    .items
                    .iter()
                    .filter_map(|item| match &item.kind {
                        ItemKind::Tool(tool) if step_kind(&tool.name) == StepKind::Run => {
                            let lines: Vec<&str> = tool.output.lines().collect();
                            let tail = lines[lines.len().saturating_sub(TERMINAL_TAIL)..].join("\n");
                            let running = matches!(tool.state, crate::session::ToolState::Running | crate::session::ToolState::Pending);
                            Some((command_of(tool), tail, running))
                        }
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        if blocks.is_empty() {
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .text_size(px(13.5))
                .text_color(color(theme::MUTED))
                .child(Icon::new(Lucide::SquareTerminal).size(px(28.)).text_color(color(theme::GREEN)))
                .child("这个对话还没运行过命令")
                .into_any_element();
        }
        v_flex()
            .id("terminal")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(18.))
            .py(px(14.))
            .gap(px(16.))
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(px(12.5))
            .line_height(relative(1.75))
            .text_color(color(theme::MUTED))
            .children(blocks.into_iter().map(|(command, output, running)| {
                v_flex()
                    .child(h_flex().child(div().text_color(color(theme::ACCENT)).child("$ ")).child(div().text_color(color(theme::TEXT)).child(command)))
                    .when(!output.is_empty(), |this| this.child(output))
                    .when(running, |this| this.child(div().w(px(7.)).h(px(14.)).bg(color(theme::TEXT_2))))
            }))
            .into_any_element()
    }

    /// Push window-level layout facts down to the panes and point the review panel at the focused conversation.
    fn sync_panes(&mut self, widths: &[f32], show_sidebar: bool, cx: &mut Context<Self>) {
        let count = self.panes.len();
        self.focused = self.focused.min(count.saturating_sub(1));
        for (index, (pane, &width)) in self.panes.iter().zip(widths).enumerate() {
            let focused = index == self.focused;
            let (sidebar_hidden, review_open) = (!show_sidebar, self.review_open);
            pane.update(cx, |pane, _| {
                pane.is_first = index == 0;
                pane.is_last = index + 1 == count;
                pane.focused = focused;
                pane.width = width;
                pane.sidebar_hidden = sidebar_hidden;
                pane.review_open = review_open;
            });
        }
        let cwd = self.focused_session(cx).map(|session| session.read(cx).cwd.clone());
        if self.review.read(cx).cwd() != cwd.as_deref() {
            self.review.update(cx, |review, cx| review.set_cwd(cwd, cx));
        }
    }
}

fn section_label(text: &'static str) -> AnyElement {
    div().flex_none().pt(px(16.)).pb(px(6.)).px(px(10.)).text_size(px(12.5)).text_color(color(theme::MUTED)).child(text).into_any_element()
}

/// A sidebar conversation row. `on` marks the focused tab, `shown` a tab visible in another pane.
fn session_row(id: impl Into<gpui_kit::ElementId>, title: SharedString, flat: bool, on: bool, shown: bool) -> gpui_kit::Stateful<gpui_kit::Div> {
    h_flex()
        .id(id)
        .w_full()
        .h(px(34.))
        .flex_none()
        .gap(px(8.))
        .pl(px(if flat { 10. } else { 36. }))
        .pr(px(10.))
        .rounded(px(9.))
        .text_size(px(14.))
        .cursor_pointer()
        .when(on, |this| this.bg(color(theme::RAISED_2)).text_color(color(theme::TEXT)))
        .when(!on, |this| {
            this.text_color(color(theme::TEXT_2))
                .when(shown, |this| this.bg(color(0x222225)))
                .hover(|style| style.bg(color(theme::HOVER)))
        })
        .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(title))
}

fn elapsed_text(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < 60 { format!("{seconds} 秒") } else { format!("{} 分 {} 秒", seconds / 60, seconds % 60) }
}

fn relative_time(time: SystemTime) -> String {
    let seconds = SystemTime::now().duration_since(time).map(|age| age.as_secs()).unwrap_or(0);
    match seconds {
        0..60 => "刚刚".to_string(),
        60..3600 => format!("{} 分钟前", seconds / 60),
        3600..86400 => format!("{} 小时前", seconds / 3600),
        86400..172800 => "昨天".to_string(),
        172800..604800 => format!("{} 天前", seconds / 86400),
        _ => "上周".to_string(),
    }
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = f32::from(window.viewport_size().width);
        let room = self.pane_room(viewport);
        let sidebar_fits = self.sidebar_fits(room);
        let sidebar_inline = sidebar_fits && self.sidebar_open;
        if sidebar_fits {
            self.sidebar_peek = false;
        }
        let sidebar_overlay = !sidebar_fits && self.sidebar_peek;
        let review_overlay = self.review_overlays(room);
        let preferred_review = (viewport * 0.44).floor().min(600.);
        let inline_room = room - if sidebar_inline { SIDEBAR_WIDTH } else { 0. };
        let review_width = if review_overlay {
            MIN_REVIEW_WIDTH.min(room)
        } else {
            preferred_review.min((inline_room - self.panes.len() as f32 * MIN_PANE_WIDTH).max(MIN_REVIEW_WIDTH))
        };

        let sidebar_width = SIDEBAR_WIDTH * self.sidebar_reveal.amount(sidebar_inline, window);
        let overlay_sidebar_width = SIDEBAR_WIDTH * self.sidebar_overlay_reveal.amount(sidebar_overlay, window);
        let shown_review_width = review_width * self.review_reveal.amount(self.review_open, window);
        let pane_room = room - sidebar_width - if review_overlay { 0. } else { shown_review_width };
        let widths = pane_widths(pane_room, &self.pane_shares);
        self.sync_panes(&widths, sidebar_inline, cx);

        let overlay_shadow = |x| vec![BoxShadow {
            color: alpha(0x000000, 0.33),
            offset: point(px(x), px(0.)),
            blur_radius: px(30.),
            spread_radius: px(0.),
            inset: false,
        }];

        h_flex()
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &NewChat, window, cx| this.new_chat(None, window, cx)))
            .on_action(cx.listener(|this, _: &OpenProject, window, cx| this.open_project(None, window, cx)))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| this.close_active_tab(window, cx)))
            .on_action(cx.listener(|this, _: &SplitRight, window, cx| this.split_focused(window, cx)))
            .on_action(cx.listener(|this, _: &PreviousTab, window, cx| this.cycle_tab(-1, window, cx)))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.cycle_tab(1, window, cx)))
            .on_action(cx.listener(|this, _: &FocusPaneLeft, window, cx| this.focus_neighbour(-1, window, cx)))
            .on_action(cx.listener(|this, _: &FocusPaneRight, window, cx| this.focus_neighbour(1, window, cx)))
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| this.toggle_sidebar(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleReview, _, cx| this.toggle_review(cx)))
            .on_action(cx.listener(|this, _: &ActivateTab1, window, cx| this.activate_tab_at(0, window, cx)))
            .on_action(cx.listener(|this, _: &ActivateTab2, window, cx| this.activate_tab_at(1, window, cx)))
            .on_action(cx.listener(|this, _: &ActivateTab3, window, cx| this.activate_tab_at(2, window, cx)))
            .on_action(cx.listener(|this, _: &ActivateTab4, window, cx| this.activate_tab_at(3, window, cx)))
            .on_action(cx.listener(|this, _: &ActivateTab5, window, cx| this.activate_tab_at(4, window, cx)))
            .on_action(cx.listener(|this, _: &ActivateTab6, window, cx| this.activate_tab_at(5, window, cx)))
            .on_action(cx.listener(|this, _: &ActivateTab7, window, cx| this.activate_tab_at(6, window, cx)))
            .on_action(cx.listener(|this, _: &ActivateTab8, window, cx| this.activate_tab_at(7, window, cx)))
            .on_action(cx.listener(|this, _: &ActivateTab9, window, cx| this.activate_tab_at(8, window, cx)))
            .relative()
            .size_full()
            .bg(color(theme::MAIN))
            .text_color(color(theme::TEXT))
            .font_family(cx.theme().font_family.clone())
            .child(self.render_rail(cx))
            .when(sidebar_width > 0., |this| {
                this.child(div().id("sidebar-inline").flex_none().h_full().w(px(sidebar_width)).overflow_hidden().child(self.render_sidebar(window, cx)))
            })
            .child(self.render_panes(&widths, RAIL_WIDTH + sidebar_width, pane_room, cx))
            .when(overlay_sidebar_width > 0., |this| {
                this.child(
                    div().id("sidebar-overlay").absolute().top_0().left(px(RAIL_WIDTH)).h_full().w(px(overlay_sidebar_width))
                        .occlude().shadow(overlay_shadow(12.)).overflow_hidden().child(self.render_sidebar(window, cx)),
                )
            })
            .when(shown_review_width > 0., |this| {
                this.child(
                    div().flex_none().h_full().w(px(shown_review_width)).overflow_hidden()
                        .when(review_overlay, |this| this.absolute().top_0().right_0().occlude().shadow(overlay_shadow(-12.)))
                        .child(self.render_review(review_width, cx)),
                )
            })
            .child(
                div().absolute().top(px(11.)).left(px(86.)).child(
                    icon_button("toggle-sidebar", Lucide::PanelLeft, 28.)
                        .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("切换侧栏 ⌘B").build(window, cx))
                        .on_click(cx.listener(|this, _, window, cx| this.toggle_sidebar(window, cx))),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::pane_widths;

    #[test]
    fn consecutive_splits_fit_without_cutting_off_the_last_pane() {
        let shares = [0.5, 0.25, 0.25];
        assert_eq!(pane_widths(1382., &shares), [622., 380., 380.]);

        let compact = pane_widths(842., &shares);
        assert!(compact.iter().all(|width| (*width - 842. / 3.).abs() < 0.01));
        assert!((compact.iter().sum::<f32>() - 842.).abs() < 0.01);
    }
}
