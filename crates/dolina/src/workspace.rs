//! The window: an icon rail, the session sidebar, up to three panes of tabs
//! side by side, and the review panel on the right.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use agent_core::{ItemKind, QuestionKind, ToolKind, ToolStatus};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::{ActiveTheme as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, Animation, AnimationExt as _, AnyElement, App, AppContext as _, BoxShadow, ClipboardItem, Context, Entity, EntityId, FocusHandle, Focusable, FontWeight,
    Bounds, ElementId, Global, InteractiveElement as _, IntoElement, KeyBinding, MouseButton, ParentElement as _, Pixels,
    Point, Render, Role, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, TextRun, WeakEntity, Window, actions, div, point, px, relative,
};

use crate::agents::{self, AgentKind};
use crate::assets::{MARK, OVERVIEW};
use crate::host::{AgentHost, AgentRuntime};
use crate::pane::{Pane, Side};
use crate::review::{ReviewEvent, ReviewPanel};
use crate::session::{Pending, Session, SessionEvent, Status};
use crate::settings::{self, SettingsTab};
use crate::store::{self, Project, SessionSummary};
use crate::theme::{self, alpha, color};
use crate::timeline::{self, StepKind, command_of, step_kind};
use crate::widgets::{Reveal, Trigger, entrance, icon_button, running_mark, window_drag_area};
use session_menu::{MenuConversation, MenuPlace};

mod alerts;
mod automation;
mod crew;
pub(crate) mod subagents;
pub(crate) use crew::{CrewHit, crew_role_mark, crew_cards, crew_chip, crew_chip_element, crew_has_cards, crew_locks, crew_mark};
#[cfg(target_os = "macos")]
pub(crate) mod delivery;
mod overview;
mod organize;
pub(crate) mod plugin_surface;
mod palette;
mod session_filter;
pub(crate) mod session_menu;
mod updates;
#[cfg(all(test, feature = "ui-test"))]
mod extension_tests;

const CONTEXT: &str = "Workspace";
const RAIL_WIDTH: f32 = 56.;
const SIDEBAR_WIDTH: f32 = 288.;
const SIDEBAR_SESSION_LIMIT: usize = 5;
const PROJECT_MENU_CONTEXT: &str = "DolinaProjectMenu";
const PROJECT_MENU_HEIGHT: f32 = 176.5;
const MIN_REVIEW_WIDTH: f32 = 360.;
const MIN_PANE_WIDTH: f32 = 380.;
const COMPACT_PANE_WIDTH: f32 = 280.;
const MAX_PANES: usize = 3;
/// Lines of command output kept in the terminal tab, per command.
const TERMINAL_TAIL: usize = 400;
const NEW_CHAT_KEY: &str = if cfg!(target_os = "macos") { "⌘N" } else { "Ctrl+N" };

actions!(
    dolina,
    [
        Quit,
        OpenSettings,
        CloseSettings,
        OpenOverview,
        CloseOverview,
        OpenPalette,
        NewChat,
        OpenProject,
        ProjectMenuUp,
        ProjectMenuDown,
        ProjectMenuConfirm,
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

#[cfg(feature = "ui-test")]
actions!(dolina_qa, [QaNarrowWindow, QaWideWindow]);

#[cfg(feature = "ui-test")]
pub fn bind_qa_resize(cx: &mut App) {
    if std::env::var_os("DOLINA_QA_RESIZE").is_some() {
        cx.bind_keys([
            KeyBinding::new("ctrl-alt-9", QaNarrowWindow, Some(CONTEXT)),
            KeyBinding::new("ctrl-alt-0", QaWideWindow, Some(CONTEXT)),
        ]);
    }
}

#[cfg(feature = "ui-test")]
fn qa_resize_root(root: gpui_kit::Div) -> gpui_kit::Div {
    root.on_action(|_: &QaNarrowWindow, window, _| window.resize(gpui_kit::size(px(900.), px(560.))))
        .on_action(|_: &QaWideWindow, window, _| window.resize(gpui_kit::size(px(1440.), px(900.))))
}

#[cfg(not(feature = "ui-test"))]
fn qa_resize_root(root: gpui_kit::Div) -> gpui_kit::Div { root }

pub fn key_bindings() -> Vec<KeyBinding> {
    // Cmd on macOS, Ctrl elsewhere.
    let key = |mac: &'static str, other: &'static str| if cfg!(target_os = "macos") { mac } else { other };
    let workspace = Some(CONTEXT);
    let mut bindings = vec![
        KeyBinding::new(key("cmd-q", "ctrl-q"), Quit, None),
        KeyBinding::new(key("cmd-k", "ctrl-k"), OpenPalette, None),
        KeyBinding::new(key("cmd-,", "ctrl-,"), OpenSettings, workspace),
        KeyBinding::new("escape", CloseSettings, Some("DolinaSettings")),
        KeyBinding::new("escape", CloseSettings, Some("DolinaPluginPage")),
        KeyBinding::new(key("cmd-shift-o", "ctrl-shift-o"), OpenOverview, workspace),
        KeyBinding::new("escape", CloseOverview, Some("DolinaOverview")),
        KeyBinding::new("enter", gpui_kit::NoAction, Some(crate::model_settings::DIALOG_CONTEXT)),
        KeyBinding::new("enter", gpui_kit::NoAction, Some(crate::handoff::DIALOG_CONTEXT)),
        KeyBinding::new(key("cmd-n", "ctrl-n"), NewChat, workspace),
        KeyBinding::new(key("cmd-t", "ctrl-t"), NewChat, workspace),
        KeyBinding::new(key("cmd-o", "ctrl-o"), OpenProject, workspace),
        KeyBinding::new("up", ProjectMenuUp, Some(PROJECT_MENU_CONTEXT)),
        KeyBinding::new("down", ProjectMenuDown, Some(PROJECT_MENU_CONTEXT)),
        KeyBinding::new("enter", ProjectMenuConfirm, Some(PROJECT_MENU_CONTEXT)),
        KeyBinding::new("space", ProjectMenuConfirm, Some(PROJECT_MENU_CONTEXT)),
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
    ];
    bindings.extend(palette::key_bindings());
    bindings.extend(session_filter::key_bindings());
    bindings.extend(session_menu::key_bindings());
    bindings.extend(automation::key_bindings());
    bindings.extend(updates::key_bindings());
    bindings
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewTab {
    Changes,
    Terminal,
    Agents,
    Member(u64,usize),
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

enum SidebarConversation<'a> {
    Open(&'a Entity<Session>),
    Stored(&'a SessionSummary),
}

pub struct Workspace {
    focus_handle: FocusHandle,
    settings: Option<SettingsTab>,
    updates: updates::Updates,
    pub(crate) alerts: alerts::Alerts,
    settings_focus: FocusHandle,
    pub(crate) extension_jump: Option<crate::extensions::settings::Jump>,
    pub(crate) mcp_checks: crate::extensions::settings::McpChecks,
    pub(crate) plugin_pages_expanded: std::collections::BTreeSet<String>,
    pub(crate) settings_scroll: gpui_kit::ScrollHandle,
    pub(crate) agent_page: settings::AgentPage,
    settings_entered: Option<Instant>,
    models_page: Option<Entity<crate::model_settings::ModelsPage>>,
    pub(crate) instructions_page: Option<Entity<crate::instructions::Page>>,
    overview: overview::Overview,
    automation: automation::Automation,
    crew: crew::Crew,
    plugin_surface: plugin_surface::Surface,
    palette: Option<palette::Palette>,
    /// Session files on disk, grouped by project, plus folders opened this run.
    projects: Vec<Project>,
    collapsed_projects: HashSet<PathBuf>,
    expanded_projects: HashSet<PathBuf>,
    session_filter: session_filter::SessionFilter,
    session_menu: Option<session_menu::SessionMenu>,
    session_menus_opened: usize,
    pending_archives: HashMap<agent_core::ConversationId, (Entity<Session>, Subscription)>,
    project_card: Option<(PathBuf, Point<Pixels>)>,
    project_card_task: Option<Task<()>>,
    project_menu_open: Option<PathBuf>,
    project_menu_focus: FocusHandle,
    project_menu_selection: Option<ProjectMenuKey>,
    project_added: HashMap<PathBuf, Instant>,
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
    review_wide: bool,
    sidebar_reveal: Reveal,
    sidebar_overlay_reveal: Reveal,
    review_reveal: Reveal,
    overview_badge_reveal: Reveal,
    /// When a conversation first showed up in the sidebar, for its row's entrance.
    row_added: HashMap<EntityId, Instant>,
    review_tab: ReviewTab,
    dock: subagents::Dock,
    dock_focus: FocusHandle,
    review: Entity<ReviewPanel>,
    terminal_session: Option<EntityId>,
    terminal_scroll: ScrollHandle,
    dragging_divider: Option<usize>,
    /// A timer redraws elapsed times and expires dialogs while anything runs.
    ticking: bool,
    session_subscriptions: HashMap<EntityId, Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    #[cfg(all(test, feature = "ui-test"))]
    pub(crate) fn new_for_test(window: &mut Window, cx: &mut Context<Self>, project: PathBuf) -> Self {
        Self::new_with(window, cx, Some(project), Some(Vec::new()))
    }

    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Magpie owns the bridge file. Poll on the background executor so that
        // a changed selection only affects future chats, never an active route.
        cx.spawn(async move |weak,cx|{
            let paths=crate::model_config::Paths::detect();
            let mut stamp=None;
            let mut check=0;
            loop {
                cx.background_executor().timer(std::time::Duration::from_secs(3)).await;
                let file=paths.gateway();
                let next=cx.background_spawn(async move{std::fs::metadata(file).and_then(|m|m.modified()).ok()}).await;
                if weak.upgrade().is_none(){break}
                if next==stamp && (next.is_none() || check>0){check=(check as usize).saturating_sub(1);continue}
                check=9;
                let changed=next!=stamp;
                stamp=next;
                let paths=paths.clone();
                let offline=cx.background_spawn(async move{
                    let catalog=crate::model_config::read(&paths);
                    catalog.provider("magpie").is_some_and(|p|crate::model_config::test_provider(&paths,p).is_err())
                }).await;
                if weak.update(cx,|ws,cx|{
                    let host=cx.global_mut::<AgentHost>();
                    if !changed && offline==host.catalog.offline.contains("magpie"){return}
                    let mut c=crate::model_config::read(&crate::model_config::Paths::detect());
                    c.offline.extend(host.catalog.offline.iter().filter(|id|*id!="magpie").cloned());
                    if offline{c.offline.insert("magpie".into());}
                    host.catalog=c.clone();
                    if let Some(page)=&ws.models_page{page.update(cx,|page,cx|page.catalog_changed(c,cx));}
                    cx.notify();
                }).is_err(){break}
            }
        }).detach();
        // A folder passed on the command line becomes the first project.
        let argument = dolina_update::arguments().1.into_iter().next().map(PathBuf::from).and_then(|path| path.canonicalize().ok());
        Self::new_with(window, cx, argument, None)
    }

    /// Supplying projects lets the headless UI test exercise real views
    /// without reading/writing user state or starting provider processes.
    fn new_with(window: &mut Window, cx: &mut Context<Self>, argument: Option<PathBuf>, fixture: Option<Vec<Project>>) -> Self {
        let handle = cx.entity().downgrade();
        cx.set_global(CurrentWorkspace(handle));
        let review = cx.new(ReviewPanel::new);
        let review_subscription = cx.subscribe_in(&review, window, |this, _, event, window, cx| match event {
            ReviewEvent::Message(message) => window.push_notification(message.clone(), cx),
            ReviewEvent::Close => {
                this.review_open = false;
                this.review_wide = false;
                if let Some(pane) = this.panes.get(this.focused) {
                    pane.update(cx, |pane, cx| pane.focus_input(window, cx));
                }
                cx.notify();
            }
            ReviewEvent::Wide => {
                this.review_wide = !this.review_wide;
                cx.notify();
            }
            ReviewEvent::Notes(text) => {
                if this.review_wide || this.review_overlays(this.pane_room(f32::from(window.viewport_size().width))) {
                    this.review_wide = false;
                    this.review_open = false;
                    cx.notify();
                }
                if let Some(pane) = this.panes.get(this.focused) {
                    pane.update(cx, |pane, cx| {
                        pane.restore_draft(text, window, cx);
                        pane.focus_input(window, cx);
                    });
                }
            }
        });
        let appearance_subscription = cx.observe_window_appearance(window, |_, window, cx| {
            theme::system_appearance_changed(window.appearance(), cx);
        });

        let use_disk = fixture.is_none();
        let mut workspace = Workspace {
            focus_handle: cx.focus_handle(),
            settings: None,
            updates: updates::Updates::new(use_disk),
            alerts: alerts::Alerts::new(use_disk, window, cx),
            settings_focus: cx.focus_handle(),
            plugin_surface: plugin_surface::Surface::new(cx),
            extension_jump: None,
            mcp_checks: Default::default(),
            plugin_pages_expanded: Default::default(),
            settings_scroll: Default::default(),
            agent_page: Default::default(),
            settings_entered: None,
            models_page: None,
            instructions_page: None,
            overview: overview::Overview::new(cx.focus_handle()),
            automation: automation::Automation::new(cx.focus_handle(), use_disk, window, cx),
            crew: crew::Crew::new(use_disk, window, cx),
            palette: None,
            projects: fixture.unwrap_or_else(|| store::load_projects_at(&Self::project_file()).unwrap_or_else(|error| {
                window.push_notification(format!("无法读取项目配置：{error}"), cx);
                Vec::new()
            })),
            collapsed_projects: HashSet::new(),
            expanded_projects: HashSet::new(),
            session_filter: session_filter::SessionFilter::default(),
            session_menu: None,
            session_menus_opened: 0,
            pending_archives: HashMap::new(),
            project_card: None,
            project_card_task: None,
            project_menu_open: None,
            project_menu_focus: cx.focus_handle(),
            project_menu_selection: None,
            project_added: HashMap::new(),
            open_sessions: Vec::new(),
            panes: Vec::new(),
            pane_shares: Vec::new(),
            focused: 0,
            initial_session: None,
            sidebar_open: true,
            sidebar_peek: false,
            review_open: false,
            review_wide: false,
            sidebar_reveal: Reveal::new(true),
            sidebar_overlay_reveal: Reveal::new(false),
            review_reveal: Reveal::new(false),
            overview_badge_reveal: Reveal::new(false),
            row_added: HashMap::new(),
            review_tab: ReviewTab::Changes,
            dock: Default::default(),
            dock_focus: cx.focus_handle(),
            review,
            terminal_session: None,
            terminal_scroll: ScrollHandle::new(),
            dragging_divider: None,
            ticking: false,
            session_subscriptions: HashMap::new(),
            _subscriptions: vec![review_subscription, appearance_subscription,
                cx.observe_window_activation(window, Self::window_returned),
                cx.observe_window_visibility(window, |this, _, window, cx| this.window_returned(window, cx)),
                cx.subscribe_in(&cx.entity(), window, Self::run_event),
            ],
        };
        let cwd = argument.clone().unwrap_or_else(store::home_dir);
        if let Some(cwd) = &argument {
            workspace.add_project(cwd.clone());
        }
        let session = cx.new(|cx| workspace.session_for(cwd, cx));
        if argument.is_none() {
            workspace.initial_session = Some(session.clone());
        }
        let pane = workspace.make_pane(session, window, cx);
        workspace.panes.push(pane);
        workspace.pane_shares.push(1.);
        if use_disk {
            workspace.restore_update_workspace(window, cx);
            workspace.load_projects(cx);
            workspace.probe_agents(window, cx);
            workspace.start_automation_timer(window, cx);
            workspace.start_update_timer(window, cx);
        }
        if workspace.settings.is_none() && workspace.automation.opened.is_none() && workspace.crew.opened.is_none() && !workspace.overview.is_open() {
            let first = workspace.panes[workspace.focused].clone();
            window.defer(cx, move |window, cx| first.update(cx, |pane, cx| pane.focus_input(window, cx)));
        }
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
        let configured = self.projects.clone();
        cx.spawn(async move |this, cx| {
            let scanned = cx.background_spawn(async move {
                store::history_projects(&configured)
            }).await;
            this.update(cx, |this, cx| {
                for mut project in scanned {
                    if let Some(index) = this.project_index(&project.cwd) {
                        let existing = &mut this.projects[index].sessions;
                        project.sessions.retain(|row| !existing.iter().any(|old| old.same_conversation(row)));
                        existing.extend(project.sessions);
                        existing.sort_by(|a, b| b.modified.cmp(&a.modified));
                    } else {
                        this.projects.push(project);
                    }
                }
                // A first chat started without a folder moves into the most recent project.
                let home = store::home_dir();
                let chats = store::chats_root();
                let recent = this.projects.iter().find(|project| project.cwd != home && project.cwd != chats && !project.config.hidden && project.cwd.is_dir());
                if let (Some(session), Some(project)) = (this.initial_session.take(), recent) {
                    session.update(cx, |session, cx| {
                        if session.items.is_empty() && !session.has_history() && session.group.is_none() && !store::is_chat_dir(&session.cwd) && session.work_target == crate::session::WorkTarget::Direct {
                            session.cwd = project.cwd.clone();
                            session.extra_dirs = project.config.extra_dirs.clone();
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

    pub fn probe_agents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if cx.global::<AgentHost>().checking { return; }
        agents::reload_plugins();
        cx.global_mut::<AgentHost>().retain_provided();
        cx.global_mut::<AgentHost>().checking = true;
        for session in &self.open_sessions { session.update(cx, |session, cx| session.refresh_gate(cx)); }
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let (probed, candidates) = cx.background_spawn(async move {
                std::thread::scope(|scope| {
                    let probes: Vec<_> = AgentKind::all().into_iter().map(|agent| (agent, scope.spawn(move || AgentRuntime::probe(agent)))).collect();
                    let candidates = agents::CANDIDATES.iter().map(|setup| (*setup, agent_core::locate_command(setup.cli))).collect();
                    let probed: Vec<_> = probes.into_iter().map(|(agent, result)| (agent, result.join().unwrap_or_else(|_| AgentRuntime {
                        status:crate::host::AgentStatus::NeedsCheck, error:Some("智能体探测异常退出".into()), ..Default::default()
                    }))).collect();
                    (probed, candidates)
                })
            }).await;
            this.update_in(cx, |this, window, cx| {
                let host = cx.global_mut::<AgentHost>();
                let first = host.checked_at.is_none();
                for (agent, runtime) in probed { host.replace(agent, runtime); }
                host.candidates = candidates;
                host.checking = false;
                host.checked_at = Some(SystemTime::now());
                let default = host.default_agent();
                if first && let Some(default) = default {
                    // Only untouched startup drafts may adopt the detected default.
                    // A typed draft is never silently sent by another agent.
                    for pane in &this.panes {
                        let pane = pane.read(cx);
                        if pane.is_untouched(cx) && let Some(session) = pane.active_session().cloned()
                            && session.read(cx).agent != default {
                            let _ = session.update(cx, |session, cx| session.pick_agent(default, cx));
                        }
                    }
                }
                this.refresh_agent_sessions(cx);
                if this.settings == Some(SettingsTab::Agents) {
                    this.check_cli_updates(true, window, cx);
                }
                cx.notify();
            }).ok();
        }).detach();
    }

    pub(crate) fn refresh_agent_sessions(&self, cx: &mut Context<Self>) {
        for session in &self.open_sessions {
            session.update(cx, |session, cx| { session.refresh_gate(cx); cx.notify(); });
        }
    }

    pub fn open_agent_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_settings(SettingsTab::Agents, window, cx);
    }

    pub(crate) fn add_model_provider(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_settings(SettingsTab::Models, window, cx);
        if let Some(page) = &self.models_page {
            page.update(cx, |page, cx| page.open_add_provider(window, cx));
        }
    }

    pub fn show_settings(&mut self, tab: SettingsTab, window: &mut Window, cx: &mut Context<Self>) {
        self.plugin_surface.close();
        self.extension_jump = None;
        if self.settings != Some(tab) {
            if tab == SettingsTab::Agents { self.agent_page.enter(); }
            self.settings_scroll = Default::default();
        }
        self.automation.opened = None;
        self.crew.opened = None;
        self.overview.hide();
        if self.settings.is_none() { self.settings_entered = Some(Instant::now()); }
        self.settings = Some(tab);
        if tab == SettingsTab::Notifications { self.alerts.check(false); }
        if tab == SettingsTab::Agents { self.check_cli_updates(false, window, cx); }
        if tab == SettingsTab::Instructions {
            let session = self.focused_session(cx);
            let page = self.instructions_page.get_or_insert_with(|| cx.new(crate::instructions::Page::new));
            page.update(cx, |page, cx| page.open(&self.projects, session, self.settings_scroll.clone(), window, cx));
        }
        if tab == SettingsTab::Models {
            match &self.models_page {
                Some(page) => page.update(cx, |page, cx| page.refresh(window, cx)),
                None => self.models_page = Some(cx.new(|cx| crate::model_settings::ModelsPage::new(window, cx))),
            }
        }
        if let Some(pane) = self.panes.get(self.focused) { pane.update(cx, |p, _| p.focused = false); }
        self.close_project_card(cx);
        self.project_menu_open = None;
        window.focus(&self.settings_focus, cx);
        cx.notify();
    }

    pub fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.take().is_some() {
            if self.resume_plugin_page(window, cx) { return; }
            self.read_visible_sessions(cx);
            self.focus_pane(self.focused, true, window, cx);
            cx.notify();
        }
    }

    pub fn update_agents(&mut self, result: Result<(), String>, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = result { window.push_notification(error, cx); }
        for session in &self.open_sessions { session.update(cx, |_, cx| cx.notify()); }
        cx.notify();
    }

    fn add_project(&mut self, cwd: PathBuf) {
        let cwd = bucket(&cwd);
        if self.project_index(&cwd).is_none() {
            self.projects.insert(0, Project::new(cwd));
        }
    }

    fn project_index(&self, cwd: &Path) -> Option<usize> {
        let owner = store::owning_project(&self.projects, &bucket(cwd))?;
        self.projects.iter().position(|p| p.cwd == owner.cwd)
    }

    pub fn project_key(&self, key: &Path) -> PathBuf {
        let key = &bucket(key);
        store::owning_project(&self.projects, key).map_or_else(|| key.to_path_buf(), |project| project.cwd.clone())
    }

    pub fn project_dirs(&self) -> Vec<PathBuf> {
        let home = store::home_dir();
        let chats = store::chats_root();
        self.projects.iter().filter(|p| !p.config.hidden && p.cwd != chats && (p.cwd != home || p.config.name.is_some())).map(|p| p.cwd.clone()).collect()
    }

    pub fn project_choices(&self) -> Vec<(String, PathBuf)> {
        self.project_dirs().into_iter().filter_map(|cwd| {
            Some((store::owning_project(&self.projects, &cwd)?.name(), cwd))
        }).collect()
    }

    pub fn project_title(&self, cwd: &Path) -> String {
        store::owning_project(&self.projects, cwd).filter(|p| !p.config.hidden).map(Project::name)
            .unwrap_or_else(|| store::project_name(cwd))
    }

    pub(crate) fn active_sidebar_project(cx: &App) -> Option<PathBuf> {
        let workspace = cx.try_global::<CurrentWorkspace>()?.0.upgrade()?;
        workspace.read(cx).plugin_project(cx)
    }

    pub fn mention_roots(&self, cwd: &Path) -> Vec<PathBuf> {
        store::owning_project(&self.projects, cwd).filter(|p| !p.config.hidden && p.cwd != store::chats_root() && (p.cwd != store::home_dir() || p.config.name.is_some()))
            .map(Project::directories).unwrap_or_default()
    }

    fn extra_dirs(&self, cwd: &Path) -> Vec<PathBuf> {
        self.extra_dirs_for(cwd, cwd)
    }

    fn extra_dirs_for(&self, project: &Path, cwd: &Path) -> Vec<PathBuf> {
        self.mention_roots(project).into_iter()
            .filter(|dir| dir != cwd && !(dir == project && crate::git::worktree::managed(cwd))).collect()
    }

    fn session_for(&self, cwd: PathBuf, cx: &mut Context<Session>) -> Session {
        let extra = self.extra_dirs(&cwd);
        let mut session = Session::new(cwd, cx);
        session.extra_dirs = extra;
        session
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
        self.alerts.track(session, cx);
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

    pub(crate) fn focused_session(&self, cx: &App) -> Option<Entity<Session>> {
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
        self.leave_pages();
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
        self.read_visible_sessions(cx);
        self.focus_pane(index, true, window, cx);
    }

    /// Closes the overview, settings and automation pages so the panes show.
    fn leave_pages(&mut self) {
        self.plugin_surface.close();
        self.automation.opened = None;
        self.crew.opened = None;
        let was_settings = self.settings.take().is_some();
        if self.overview.is_open() || was_settings {
            self.overview.hide();
        }
    }

    fn read_visible_sessions(&self, cx: &mut Context<Self>) {
        for pane in &self.panes {
            let session = pane.read(cx).active_session().filter(|session| session.read(cx).unread).cloned();
            if let Some(session) = session {
                session.update(cx, |session, cx| { session.unread = false; cx.notify(); });
            }
        }
    }

    fn open_stored(&mut self, summary: &SessionSummary, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(session) = self.stored_session(summary, window, cx) {
            self.open_session(session, window, cx);
        }
    }

    /// The session of a saved row: the one already in memory, or a new one reading its history.
    /// Reuse a session being loaded for archiving if the user opens it in the meantime.
    fn stored_session(&self, summary: &SessionSummary, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<Session>> {
        let Some(agent) = crate::agents::AgentKind::from_id(summary.agent()) else {
            window.push_notification(format!("无法打开会话：不支持智能体 {}", summary.agent()), cx);
            return None;
        };
        let existing = self.open_sessions.iter().find(|session| session.read(cx).matches(summary))
            .or_else(|| self.pending_archives.get(&summary.id()?).map(|(session, _)| session)).cloned();
        let key = summary.record.as_ref().map_or(summary.cwd.as_path(), |record| record.project.as_path());
        let room = summary.record.as_ref().is_some_and(|record| record.is_room());
        Some(existing.unwrap_or_else(|| if room {
            cx.new(|cx| Session::open_room(summary, agent, cx))
        } else {
            cx.new(|cx| Session::open(summary, agent, self.extra_dirs_for(key, &summary.cwd), cx))
        }))
    }

    /// A new chat in the pane, reusing its active tab when that is an untouched new chat.
    pub fn new_tab_in(&mut self, pane_id: EntityId, cwd: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.pane_index(pane_id) else {
            return;
        };
        if self.plugin_surface.is_open() { self.close_plugin_page(window, cx); }
        let pane = self.panes[index].clone();
        let current = pane.read(cx).active_session().cloned();
        let cwd = cwd
            .or_else(|| current.as_ref().map(|session| {
                let cwd = session.read(cx).project();
                if store::is_chat_dir(cwd) { return store::new_chat_dir(); }
                store::owning_project(&self.projects, cwd).filter(|p| !p.config.hidden)
                    .map(|p| p.cwd.clone()).unwrap_or_else(|| cwd.to_path_buf())
            }))
            .or_else(|| self.project_dirs().into_iter().next())
            .unwrap_or_else(store::home_dir);
        match current.filter(|_| pane.read(cx).is_untouched(cx)) {
            Some(session) => session.update(cx, |session, cx| {
                // Explicitly starting a new conversation must honor the
                // current default even when reusing the empty tab shell.
                if let Some(agent) = cx.global::<AgentHost>().default_agent()
                    && session.agent != agent {
                    let _ = session.pick_agent(agent, cx);
                }
                session.work_target = crate::session::WorkTarget::Direct;
                if session.cwd != cwd {
                    session.branch = None;
                    session.cwd = cwd;
                    session.refresh_branch(cx);
                }
                session.extra_dirs = self.extra_dirs(&session.cwd);
                cx.notify();
            }),
            None => {
                let session = cx.new(|cx| self.session_for(cwd, cx));
                self.track(&session, window, cx);
                pane.update(cx, |pane, cx| pane.insert_tab(pane.active + 1, session, window, cx));
            }
        }
        self.focus_pane(index, true, window, cx);
    }

    pub(crate) fn new_chat(&mut self, cwd: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pane) = self.panes.get(self.focused) {
            let id = pane.entity_id();
            self.new_tab_in(id, cwd, window, cx);
        }
    }

    /// Opens a conversation started from a group chat, optionally sending its first message.
    pub(crate) fn start_from_group(&mut self, next: Entity<Session>, submit: Option<String>, toast: String, icon: Lucide, window: &mut Window, cx: &mut Context<Self>) {
        self.open_session(next.clone(), window, cx);
        if let Some(text) = submit {
            let key = next.read(cx).project().to_path_buf();
            let project = self.project_key(&key);
            let queue = self.should_schedule(&next, cx);
            if next.update(cx, |session, cx| session.submit(text, crate::session::Submission::Send, project, queue, cx)) {
                self.session_started(next.clone(), cx);
            }
        }
        self.notify_session(&next, toast, icon, window, cx);
    }

    /// Called after a pane sent a prompt: the session now belongs in the sidebar.
    pub fn session_started(&mut self, session: Entity<Session>, cx: &mut Context<Self>) {
        if self.open_sessions.contains(&session) {
            let project = session.read(cx).project().to_path_buf();
            if session.read(cx).turns() <= 1 {
                self.row_added.insert(session.entity_id(), Instant::now());
            }
            self.add_project(project);
            self.remember_summary(&session, cx);
            self.chat_sync(cx);
            if self.initial_session.as_ref() == Some(&session) {
                self.initial_session = None;
            }
        }
        self.ensure_ticking(cx);
        cx.notify();
    }

    pub(crate) fn fork_at(&mut self, source: Entity<Session>, row: u64, window: &mut Window, cx: &mut Context<Self>) {
        let state = source.read(cx);
        let (Some(prompts), Some(reference)) = (state.fork_prompt_prefix(row), state.fork_source()) else { return; };
        let agent = state.agent;
        let mode = state.mode();
        let codex = if agent == AgentKind::Codex {
            let Some(turn) = state.codex_fork_turn(row) else { return; };
            let Some(binary) = cx.global::<AgentHost>().get(agent).binary.clone() else {
                window.push_notification("没有找到可用的 Codex", cx);
                return;
            };
            Some((binary, turn))
        } else { None };
        let title = state.title().to_string();
        let mut record = agent_core::ConversationMeta::new(title.clone(), state.project().to_path_buf(),
            state.cwd.clone(), agent.descriptor().id.to_owned(), agent_core::now_ms());
        record.fork_origin = Some(agent_core::ForkOrigin {
            source: state.summary().and_then(|summary| summary.id()), title,
            inherited_turns: prompts.len() - 1, from_message: true,
        });
        record.model_route = state.summary().and_then(|s|s.record).and_then(|r|r.model_route);
        record.opencode_runtime = state.summary().and_then(|s| s.record).is_some_and(|r| r.opencode_runtime);
        record.fork_mode = Some(mode);
        let Some(selected) = prompts.last() else { return; };
        let draft = selected.text.clone();
        let extra_dirs = state.extra_dirs.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move {
                let store = store::conversation_store();
                if let Some((binary, turn)) = codex {
                    record.resume = Some(agent_codex::fork_before(&binary, &reference, &turn, mode)?);
                    store.create(&record)?;
                } else {
                    let id = record.id.to_string();
                    let path = store.stages(record.id).with_file_name("pi-fork.jsonl");
                    let timestamp = chrono::DateTime::<chrono::Utc>::from(SystemTime::now()).to_rfc3339();
                    agent_pi::fork_conversation(&reference, &prompts, &path, &id, &timestamp)?;
                    record.resume = Some(agent_core::NativeResume::Provider { id, path: Some(path.clone()) });
                    if let Err(error) = store.create(&record) { std::fs::remove_file(path).ok(); return Err(error); }
                }
                crate::extensions::base_prompt::inherit(&crate::extensions::root(), &record).map_err(std::io::Error::other)?;
                Ok::<_, std::io::Error>(SessionSummary::from_record(record))
            }).await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(summary) => {
                    let (text, files) = crate::attachments::split(&draft);
                    let session = cx.new(|cx| {
                        let mut session = Session::open(&summary, agent, extra_dirs, cx);
                        session.draft = crate::mention::restore_references(text.to_owned().into(), &session.cwd, &[]);
                        session.draft_attachments = files;
                        session
                    });
                    if let Some(index) = this.pane_of(&source, cx) { this.focused = index; }
                    this.open_session(session.clone(), window, cx);
                    this.remember_summary(&session, cx);
                    if let Some(pane) = this.panes.get(this.focused) {
                        pane.update(cx, |pane, cx| pane.select_draft(window, cx));
                    }
                    cx.notify();
                }
                Err(error) => {
                    log::warn!("message fork failed: {error}");
                    window.push_notification(format!("无法分叉会话：{error}"), cx)
                }
            }).ok();
        }).detach();
    }

    pub(crate) fn should_schedule(&self, session: &Entity<Session>, cx: &App) -> bool {
        let target = session.read(cx);
        if target.occupies_slot() || target.scheduled_order().is_some() { return false; }
        self.open_sessions.iter().any(|session| session.read(cx).scheduled_order().is_some())
            || !self.chat_slot(session, cx)
    }

    // An edit is submitted inside Session::update. Use its current state directly
    // throughout the scheduling check, including the shared queue.
    pub(crate) fn should_queue_edit(session: &Session, cx: &Context<Session>) -> bool {
        let Some(workspace) = cx.try_global::<CurrentWorkspace>().and_then(|current| current.0.upgrade()) else { return false; };
        let workspace = workspace.read(cx);
        let others = workspace.open_sessions.iter().filter(|other| other.entity_id() != cx.entity_id());
        let mut total = 0;
        let mut same = 0;
        for other in others {
            let state = other.read(cx);
            if state.scheduled_order().is_some() { return true; }
            if state.occupies_slot() {
                total += 1;
                same += usize::from(state.agent == session.agent);
            }
        }
        for agent in workspace.crew.calls.holding() {
            total += 1;
            same += usize::from(agent == session.agent);
        }
        if !cx.global::<AgentHost>().concurrency().can_start(total, same) { return true; }
        // Delegations and other conversations queued in the shared database count too.
        !workspace.chat_turn(cx.entity_id(), session)
    }

    /// Delegated members hold slots too, so conversations and delegations share one limit.
    #[cfg(test)]
    fn slot_available(&self, agent: AgentKind, cx: &App) -> bool {
        self.crew_slot(agent, cx)
    }

    fn drain_schedule(&mut self, cx: &mut Context<Self>) {
        // A conversation that just went idle gives its slot back before the next one starts.
        self.chat_sync(cx);
        loop {
            let next = self.open_sessions.iter()
                .filter_map(|session| Some((session.read(cx).scheduled_order()?, session.clone())))
                .min_by_key(|(order, _)| *order);
            let Some((_, session)) = next else { break; };
            if !self.chat_slot(&session, cx) { break; }
            session.update(cx, |session, cx| session.start_scheduled(cx));
            self.chat_sync(cx);
        }
        self.chat_sync(cx);
    }

    pub(crate) fn open_handoff(&mut self, source: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        if !crate::plugins::worker::points::on(crate::plugins::worker::points::HANDOFF) { return; }
        if !source.read(cx).can_handoff() {
            window.push_notification("当前对话还不能交接", cx);
            return;
        }
        crate::handoff::open(source, window, cx);
    }

    fn open_project(&mut self, pane_id: Option<EntityId>, window: &mut Window, cx: &mut Context<Self>) {
        crate::project::open(None, self.visible_main_dirs(), pane_id, window, cx);
    }

    fn visible_main_dirs(&self) -> Vec<(PathBuf, String)> {
        let chats = store::chats_root();
        self.projects.iter().filter(|p| !p.config.hidden && p.cwd != chats && (p.cwd != store::home_dir() || p.config.name.is_some()))
            .map(|p| (p.cwd.clone(), p.name())).collect()
    }

    fn edit_project(&self, cwd: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(project) = self.projects.iter().find(|p| p.cwd == cwd) {
            crate::project::open(Some(project.clone()), self.visible_main_dirs(), None, window, cx);
        }
    }

    fn project_file() -> PathBuf {
        crate::host::data_dir().join("projects.json")
    }

    pub fn save_project(&mut self, original: Option<PathBuf>, name: String, mut dirs: Vec<PathBuf>, pane: Option<EntityId>, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() || dirs.is_empty() || dirs.iter().any(|dir| !dir.is_dir()) {
            return Err("请输入名称，并选择仍然存在的目录。".into());
        }
        let cwd = dirs.remove(0);
        if self.visible_main_dirs().iter().any(|(path, _)| *path == cwd && Some(path) != original.as_ref()) {
            return Err("这个主目录已被另一个项目使用。".into());
        }
        let mut projects = self.projects.clone();
        let index = original.as_ref().and_then(|old| projects.iter().position(|p| p.cwd == *old));
        let mut project = index.map(|i| projects.remove(i)).unwrap_or_else(|| Project::new(cwd.clone()));
        if project.cwd != cwd && !project.config.previous_roots.contains(&project.cwd) {
            project.config.previous_roots.push(project.cwd.clone());
        }
        // A previously hidden folder can be added again without losing its history.
        if let Some(i) = projects.iter().position(|p| p.cwd == cwd) {
            let old = projects.remove(i);
            for row in old.sessions {
                if !project.sessions.iter().any(|existing| existing.same_conversation(&row)) {
                    project.sessions.push(row);
                }
            }
        }
        project.cwd = cwd.clone();
        project.config.previous_roots.retain(|old| old != &cwd);
        project.config.name = Some(name.to_string());
        project.config.extra_dirs = dirs;
        project.config.hidden = false;
        projects.insert(index.unwrap_or(0).min(projects.len()), project);
        store::save_projects_at(&Self::project_file(), &projects).map_err(|error| format!("无法保存项目：{error}"))?;
        self.projects = projects;
        if let Some(old) = &original {
            if self.collapsed_projects.remove(old) { self.collapsed_projects.insert(cwd.clone()); }
            if self.expanded_projects.remove(old) { self.expanded_projects.insert(cwd.clone()); }
        } else {
            self.project_added.insert(cwd.clone(), Instant::now());
        }
        window.push_notification(format!("{}项目 {name}", if original.is_some() { "已更新" } else { "已添加" }), cx);
        for session in &self.open_sessions {
            session.update(cx, |session, cx| {
                session.extra_dirs = self.extra_dirs_for(session.project(), &session.cwd);
                cx.notify();
            });
        }
        if let Some(pane) = pane {
            self.new_tab_in(pane, Some(cwd), window, cx);
        }
        cx.notify();
        Ok(())
    }

    fn close_project_card(&mut self, cx: &mut Context<Self>) {
        self.project_card_task = None;
        if self.project_card.take().is_some() { cx.notify(); }
    }

    fn project_hover(&mut self, hovered: bool, cwd: &Path, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.project_card_task = None;
        if hovered && self.project_menu_open.is_none() && !window.has_active_dialog(cx) {
            let cwd = cwd.to_path_buf();
            let delay = if self.project_card.is_some() { Duration::ZERO } else { Duration::from_millis(450) };
            self.project_card_task = Some(cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(delay).await;
                this.update_in(cx, |this, window, cx| {
                    if this.project_menu_open.is_none() && !window.has_active_dialog(cx) {
                        this.project_card = Some((cwd, at));
                        cx.notify();
                    }
                }).ok();
            }));
        } else if !hovered {
            self.delay_close_card(window, cx);
        }
    }

    fn delay_close_card(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.project_card_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(150)).await;
            this.update_in(cx, |this, _, cx| {
                this.project_card = None;
                cx.notify();
            }).ok();
        }));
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
            (session.status() != Status::Idle, session.title(), session.project().to_owned())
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
                let fresh = cx.new(|cx| self.session_for(cwd, cx));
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

    /// Open a new pane beside `pane_id`. The session moves or opens there, or a new chat
    /// starts there when the session is the only tab of that pane.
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
        let alone = source == Some(target) && source_tabs == 1;
        let content = if alone {
            let cwd = session.read(cx).project().to_owned();
            cx.new(|cx| self.session_for(cwd, cx))
        } else {
            if let Some(source) = source {
                self.panes[source].clone().update(cx, |pane, cx| pane.remove_tab(&session, window, cx));
            }
            session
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
        self.plugin_surface.close();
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
        self.plugin_surface.close();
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
        self.review_tab = if terminal || !changes_on() { ReviewTab::Terminal } else { ReviewTab::Changes };
        self.dock.closed.retain(|tab| *tab != self.review_tab);
        self.reveal_review_tab(cx);
        if self.review_tab == ReviewTab::Terminal { self.review_wide = false; }
        cx.notify();
    }

    pub(crate) fn open_history_review(&mut self, source: WeakEntity<Session>, scope: crate::session::ChangeScope, path: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if !changes_on() { return; }
        let Some(session) = source.upgrade() else { return; };
        let Some(index) = self.panes.iter().position(|pane| pane.read(cx).active_session() == Some(&session)) else { return; };
        if self.focused_session(cx).as_ref() != Some(&session) { self.focus_pane(index, false, window, cx); }
        self.open_review(false, cx);
        let cwd = session.read(cx).cwd.clone();
        self.review.update(cx, |panel, cx| {
            panel.set_session(Some(source));
            panel.set_cwd(Some(cwd), cx);
            panel.open_history(scope, path, cx);
            panel.focus_panel(window, cx);
        });
    }

    /// Open the changes tab and scroll it to one file's diff.
    pub fn jump_to_file(&mut self, path: &str, cx: &mut Context<Self>) {
        self.open_review(false, cx);
        self.review.update(cx, |review, cx| review.jump_to(path, cx));
    }

    pub fn toggle_review(&mut self, cx: &mut Context<Self>) {
        self.review_open = !self.review_open;
        if !self.review_open { self.review_wide = false; }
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
        session.update(cx, |session, cx| {
            session.release_if_idle(cx);
            // A rejected first prompt may have prepared a checkout without
            // ever creating a conversation. Saved chats retain their checkout.
            if session.can_pick_agent() && session.status() == Status::Idle
                && matches!(session.work_target, crate::session::WorkTarget::Linked(_))
                && let crate::session::WorkTarget::Linked(tree) = std::mem::take(&mut session.work_target)
            {
                session.cwd = tree.source.clone();
                cx.background_spawn(async move { tree.discard_unused() }).detach();
            }
        });
        self.forget_if_idle(session, cx);
    }

    fn remember_summary(&mut self, session: &Entity<Session>, cx: &App) {
        let session = session.read(cx);
        if let Some(summary) = session.summary() {
            let project = session.project();
            self.add_project(project.to_path_buf());
            if let Some(index) = self.project_index(project) {
                let rows = &mut self.projects[index].sessions;
                rows.retain(|stored| !stored.same_conversation(&summary));
                rows.push(summary);
                rows.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.id().cmp(&b.id())).then(a.path().cmp(&b.path())));
            }
        }
    }

    /// Drop a read, idle session without a tab from memory. It reloads via the index.
    fn forget_if_idle(&mut self, session: &Entity<Session>, cx: &mut Context<Self>) {
        let state = session.read(cx);
        #[cfg(target_os = "macos")]
        if state.isolated.as_ref().is_some_and(delivery::Run::busy) { return; }
        if state.status() != Status::Idle || state.has_process() || state.unread || state.failure().is_some() || state.follow_ups().next().is_some() {
            return;
        }
        self.remember_summary(session, cx);
        self.open_sessions.retain(|open| open != session);
        self.session_subscriptions.remove(&session.entity_id());
        self.alerts.forget(session);
        self.row_added.remove(&session.entity_id());
    }

    fn on_session_event(&mut self, session: &Entity<Session>, event: &SessionEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            SessionEvent::AutomationAcknowledged(chat) => self.ack_automation(*chat, session, window, cx),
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
                        let (text, files) = crate::attachments::restore(text);
                        let prefix = crate::mention::restore_references(text.into(), &session.cwd, &[]);
                        session.draft = crate::mention::prepend_to_draft(prefix, session.draft.clone());
                        session.draft_attachments.extend(files);
                    }),
                }
            }
            SessionEvent::Notify(message) => window.push_notification(message.clone(), cx),
            SessionEvent::CarrySent(reports) => self.crew_carry_sent(reports),
            SessionEvent::GroupReply { member, message } => {
                self.notify_group_reply(session, member.clone(), message.clone(), window, cx);
            }
            SessionEvent::Cloned { source } => self.keep_clone_source_open(session, source, window, cx),
            SessionEvent::HandedOff { target, stage } => {
                self.notify_handoff(*target, *stage, window, cx);
                if self.settings.is_none() && !self.overview.is_open() && self.focused_session(cx).as_ref() == Some(session) {
                    self.focus_pane(self.focused, true, window, cx);
                }
            }
            SessionEvent::RunFailed(row) => {
                self.chat_alert(crate::notifications::Key::Failure, session, Some(*row), window, cx);
            }
            SessionEvent::Updated => {
                self.request_changed(session, window, cx);
                self.remember_summary(session, cx);
                if session.read(cx).status() != Status::Idle {
                    self.ensure_ticking(cx);
                }
                self.retire(session, cx);
                cx.notify();
            }
            SessionEvent::Finished => {
                self.chat_sync(cx);
                let state = session.read(cx);
                if state.status() == Status::Idle && !state.last_turn_failed() {
                    let row = state.items.last().map(|item| item.id);
                    self.chat_alert(crate::notifications::Key::Reply, session, row, window, cx);
                }
                self.retire(session, cx);
                cx.notify();
            }
        }
    }

    fn keep_clone_source_open(&mut self, copy: &Entity<Session>, source: &SessionSummary, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.pane_of(copy, cx) else { return; };
        if self.open_sessions.iter().any(|session| session != copy && session.read(cx).matches(source)) { return; }
        let Some(agent) = AgentKind::from_id(source.agent()) else { return; };
        let project = source.record.as_ref().map_or(source.cwd.as_path(), |record| record.project.as_path());
        let original = cx.new(|cx| Session::open(source, agent, self.extra_dirs_for(project, &source.cwd), cx));
        self.track(&original, window, cx);
        let pane = self.panes[index].clone();
        pane.update(cx, |pane, cx| {
            let Some(position) = pane.tabs.iter().position(|session| session == copy) else { return; };
            let active = pane.active_session().cloned();
            pane.insert_tab(position, original, window, cx);
            if let Some(active) = active {
                pane.activate_session(&active, window, cx);
            }
        });
        cx.notify();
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
                        this.drain_schedule(cx);
                        let mut busy = this.crew.runs.live();
                        if busy { this.crew_changed(cx); }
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

    fn render_rail(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::TestSupportExt as _;
        let waiting_elsewhere = self
            .open_sessions
            .iter()
            .any(|session| {
                let state = session.read(cx);
                !state.archived() && (state.failure().is_some() || state.status() == Status::NeedsApproval &&
                    (self.overview.is_open() || self.settings.is_some() || !self.is_visible(session, cx)))
            });
        let badge = self.overview_badge_reveal.amount(waiting_elsewhere, window, cx);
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
                .when(id != "rail-overview", |button| button.child(Icon::new(glyph).size(px(16.))))
                .when(id == "rail-overview", |button| button.child(Icon::default().path(OVERVIEW).size(px(16.))))
        };
        let auto_alert = self.automation_alert(cx);

        v_flex()
            .w(px(RAIL_WIDTH))
            .flex_none()
            .h_full()
            .items_center()
            .gap(px(4.))
            .bg(color(if self.settings == Some(SettingsTab::Memory) { theme::MEMORY_SIDEBAR } else { theme::SIDE }))
            .child(window_drag_area(div().id("rail-drag").w_full().h(px(48.)).flex_none()))
            .child(
                rail_button("rail-home", Lucide::House)
                    .when(self.settings.is_none() && !self.overview.is_open() && self.automation.opened.is_none() && self.crew.opened.is_none(), |b| b.bg(color(theme::RAISED_2)).text_color(color(theme::TEXT)))
                    .role(Role::Button).aria_label("返回对话")
                    .on_click(cx.listener(|this, _, window, cx| this.crew_guard(|this, window, cx| {
                        if this.plugin_surface.is_open() { this.close_plugin_page(window, cx); return; }
                        if this.automation.opened.is_some() { this.close_automation(window, cx); return; }
                        if this.crew.opened.is_some() { this.close_crew(window, cx); return; }
                        if this.settings.is_some() { this.close_settings(window, cx); return; }
                        if this.overview.is_open() { this.close_overview(window, cx); return; }
                        this.sidebar_open = true;
                        this.sidebar_peek = true;
                        cx.notify();
                    }, window, cx))),
            )
            .child(
                rail_button("rail-overview", Lucide::LayoutGrid)
                    .role(Role::Button).aria_label("总览")
                    .when(self.overview.is_open(), |b| b.bg(color(theme::RAISED_2)).text_color(color(theme::TEXT)))
                    .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("总览 ⌘⇧O").build(window, cx))
                    .when(badge > 0., |button| {
                        let size = 7. * badge;
                        let edge = 6. + (7. - size) / 2.;
                        button.child(div().absolute().top(px(edge)).right(px(edge)).size(px(size))
                            .rounded_full().bg(color(theme::ACCENT))
                            .shadow(vec![BoxShadow { color: color(theme::SIDE), offset: point(px(0.), px(0.)),
                                blur_radius: px(0.), spread_radius: px(2. * badge), inset: false }]))
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.crew_guard(|this, window, cx| {
                        if this.overview.is_open() { this.close_overview(window, cx); }
                        else { this.show_overview(window, cx); }
                    }, window, cx))),
            )
            .child(rail_button("rail-search", Lucide::Search)
                .test_support()
                .role(Role::Button).aria_label("搜索")
                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new(palette::SEARCH_HINT).build(window, cx))
                .on_click(cx.listener(|this, _, window, cx| this.crew_guard(|this, window, cx| this.show_palette(window, cx), window, cx))))
            .child(rail_button("rail-crew", Lucide::Bot).test_support()
                .role(Role::Button).aria_label("智能体")
                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("智能体").build(window, cx))
                .when(self.crew.opened.is_some(), |b| b.bg(color(theme::RAISED_2)).text_color(color(theme::TEXT)))
                .on_click(cx.listener(|this, _, window, cx| {
                    if this.crew.opened.is_some() { this.close_crew(window, cx); }
                    else { let tab = this.crew.tab; this.show_crew(tab, window, cx); }
                })))
            .when(automation::automation_on(), |rail| rail.child(rail_button("rail-automation", Lucide::Clock).test_support()
                .role(Role::Button).aria_label(if auto_alert { "自动化，有运行失败" } else { "自动化" })
                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("自动化").build(window, cx))
                .when(self.automation.opened.is_some(), |b| b.bg(color(theme::RAISED_2)).text_color(color(theme::TEXT)))
                .when(auto_alert, |button| button.child(div().absolute().top(px(6.)).right(px(6.)).size(px(7.))
                    .rounded_full().bg(color(theme::RED)).shadow(vec![BoxShadow { color: color(theme::SIDE),
                        offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(2.), inset: false }])))
                .on_click(cx.listener(|this, _, window, cx| this.crew_guard(|this, window, cx| {
                    if this.automation.opened.is_some() { this.close_automation(window, cx); }
                    else { this.show_automation(window, cx); }
                }, window, cx)))))
            .child(rail_button("rail-terminal", Lucide::SquareTerminal).on_click(cx.listener(|this, _, window, cx| this.crew_guard(|this, window, cx| {
                this.close_automation(window, cx);
                this.close_crew(window, cx);
                this.close_overview(window, cx);
                this.close_settings(window, cx);
                this.open_review(true, cx);
            }, window, cx))))
            .child(div().flex_1())
            .child({
                let (glyph, label) = if theme::is_dark() { (Lucide::Sun, "换成浅色") } else { (Lucide::Moon, "换成深色") };
                rail_button("rail-theme", glyph)
                    .role(Role::Button)
                    .aria_label(label)
                    .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(label).build(window, cx))
                    .on_click(cx.listener(|_, _, window, cx| {
                        if let Err(error) = theme::toggle(cx) {
                            window.push_notification(format!("无法保存外观偏好：{error}"), cx);
                        }
                        cx.notify();
                    }))
            })
            .child(rail_button("rail-settings", Lucide::Cog).role(Role::Button).aria_label("设置")
                .when(self.settings.is_some(), |b| b.bg(color(theme::RAISED_2)).text_color(color(theme::TEXT)))
                .on_click(cx.listener(|this, _, window, cx| this.crew_guard(|this, window, cx| this.open_agent_settings(window, cx), window, cx))))
            .child(
                div()
                    .size(px(28.))
                    .mt(px(6.))
                    .mb(px(16.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(color(theme::TRACK))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color(theme::TEXT_2))
                    .child("W"),
            )
    }

    fn render_sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::TestSupportExt as _;
        let home = store::home_dir();
        let mut rows: Vec<AnyElement> = vec![h_flex().flex_none().h(px(40.)).pl(px(10.)).pr(px(6.)).pt(px(16.)).pb(px(6.))
            .child(div().flex_1().text_size(px(12.5)).line_height(px(18.)).text_color(color(theme::MUTED)).child("项目"))
            .child(h_flex().id("add-project").size(px(24.)).my(px(-5.)).flex_none().justify_center()
                .rounded(px(7.)).text_color(color(theme::MUTED)).cursor_pointer()
                .hover(|button| button.bg(color(theme::HOVER)).text_color(color(theme::TEXT)))
                .role(Role::Button).aria_label("添加项目")
                .child(Icon::new(Lucide::FolderPlus).size(px(14.)))
                .on_click(cx.listener(|this, _, window, cx| this.open_project(None, window, cx))))
            .into_any_element()];
        if self.project_dirs().is_empty() {
            rows.push(v_flex().mt(px(2.)).px(px(10.)).pt(px(14.)).pb(px(6.)).rounded(px(12.)).border_1().border_dashed()
                .border_color(color(theme::LINE))
                .child(div().px(px(4.)).text_size(px(14.)).text_color(color(theme::TEXT_2)).child("还没有项目"))
                .child(div().px(px(4.)).pt(px(4.)).pb(px(10.)).text_size(px(13.)).line_height(px(20.))
                    .text_color(color(theme::MUTED)).child("打开一个代码文件夹，对话会按项目归在这里，重启后也还在。"))
                .child(h_flex().id("sidebar-open-project").h(px(32.)).px(px(8.)).gap(px(8.)).rounded(px(9.))
                    .text_size(px(13.5)).text_color(color(theme::TEXT_2)).cursor_pointer().hover(|el| el.bg(color(theme::HOVER)))
                    .child(Icon::new(Lucide::FolderPlus).size(px(16.)).text_color(color(theme::MUTED)))
                    .child(div().flex_1().child("打开项目…"))
                    .child(div().text_size(px(12.)).text_color(color(theme::FAINT)).child(if cfg!(target_os = "macos") { "⌘O" } else { "Ctrl+O" }))
                    .on_click(cx.listener(|this, _, window, cx| this.open_project(None, window, cx))))
                .into_any_element());
        }
        let chats_root = store::chats_root();
        let mut chat_entries: Vec<(SystemTime, bool, SidebarConversation)> = Vec::new();
        let mut filter_has_matches = false;
        if self.session_filter.active() {
            rows.push(self.session_filter_summary(cx));
        }
        for (project_index, project) in self.projects.iter().enumerate() {
            if !self.session_filter.project_matches(&project.cwd) { continue; }
            if self.session_filter.active() {
                let live = self.open_sessions.iter().any(|session| {
                    let session = session.read(cx);
                    self.project_index(session.project()) == Some(project_index) && session.has_history()
                        && !session.archived() && self.session_filter.accepts_live(session)
                });
                let stored = project.sessions.iter().any(|summary| !summary.archived() && self.session_filter.accepts_saved(summary));
                if !live && !stored { continue; }
                filter_has_matches = true;
            }
            let flat = project.cwd == chats_root || (project.cwd == home && project.config.name.is_none()) || project.config.hidden;
            let closed = self.collapsed_projects.contains(&project.cwd);
            if !flat {
                let cwd = project.cwd.clone();
                let fold_cwd = cwd.clone();
                let hover_cwd = cwd.clone();
                let row_corner = Rc::new(Cell::new(point(px(SIDEBAR_WIDTH + RAIL_WIDTH), px(144.))));
                let prepaint_corner = row_corner.clone();
                let shown = entrance(self.project_added.get(&cwd).copied(), Duration::from_millis(450), window, cx);
                rows.push(
                    h_flex()
                        .on_children_prepainted(move |children, _, _| {
                            if let Some(bounds) = children.last() {
                                prepaint_corner.set(point(bounds.right() + px(16.), bounds.top() - px(10.)));
                            }
                        })
                        .id(("project", project_index))
                        .role(Role::Button).aria_label(project.name())
                        .group("project")
                        .h(px(32.))
                        .flex_none()
                        .pl(px(10.))
                        .pr(px(6.))
                        .gap(px(10.))
                        .rounded(px(9.))
                        .text_size(px(14.))
                        .text_color(color(theme::TEXT_2))
                        .cursor_pointer().hover(|style| style.bg(color(theme::HOVER)))
                        .on_hover(cx.listener(move |this, hovered, window, cx| this.project_hover(*hovered, &hover_cwd, row_corner.get(), window, cx)))
                        .when(shown < 1., |row| row.relative().left(px((shown - 1.) * 8.)).opacity(shown)
                            .bg(color(theme::SIDE).blend(alpha(theme::ACCENT, 0.14 * (1. - shown)))))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.collapsed_projects.remove(&fold_cwd) {
                                this.collapsed_projects.insert(fold_cwd.clone());
                            }
                            cx.notify();
                        }))
                        .child(div().relative().size(px(16.)).flex_none().text_color(color(theme::MUTED))
                            .child(div().absolute().group_hover("project", |style| style.invisible())
                                .child(Icon::new(Lucide::Folder).size(px(16.))))
                            .child(div().absolute().invisible().group_hover("project", |style| style.visible())
                                .child(Icon::new(if closed { Lucide::ChevronRight } else { Lucide::ChevronDown }).size(px(16.)))))
                        .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(project.name()))
                        .child(
                            h_flex().gap(px(2.))
                                .child(self.project_menu(project_index, project, window, cx)).child(
                                icon_button(("new-in-project", project_index), Lucide::Plus, 24.)
                                    .invisible().group_hover("project", |style| style.visible())
                                    .role(Role::Button).aria_label(format!("在 {} 新建对话", project.name()))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.collapsed_projects.remove(&cwd);
                                        this.new_chat(Some(cwd.clone()), window, cx);
                                    })),
                            ),
                        )
                        .into_any_element(),
                );
                if closed { continue; }
            }
            let open: Vec<&Entity<Session>> = self
                .open_sessions
                .iter()
                .filter(|session| {
                    let session = session.read(cx);
                    self.project_index(session.project()) == Some(project_index) && session.has_history() && !session.archived()
                })
                .collect();
            let stored = project.sessions.iter().filter(|summary| !summary.archived() && self.session_filter.accepts_saved(summary)
                && !open.iter().any(|session| session.read(cx).matches(summary)))
                .map(|summary| (summary.modified, false, SidebarConversation::Stored(summary)));
            let mut entries: Vec<_> = open.iter().filter(|session| self.session_filter.accepts_live(session.read(cx))).map(|session| {
                let state = session.read(cx);
                let modified = state.modified.unwrap_or(SystemTime::UNIX_EPOCH);
                let keep_visible = state.status() != Status::Idle || self.is_visible(session, cx);
                (modified, keep_visible, SidebarConversation::Open(session))
            }).chain(stored).collect();
            entries.sort_by(|left, right| right.0.cmp(&left.0));
            if flat {
                chat_entries.extend(entries);
                continue;
            }
            let target = &mut rows;
            let count = entries.len();
            let all = self.expanded_projects.contains(&project.cwd);
            let mut shown = 0;
            for (index, (_, keep_visible, entry)) in entries.into_iter().enumerate() {
                if all || index < SIDEBAR_SESSION_LIMIT || keep_visible {
                    let row = match entry {
                        SidebarConversation::Open(session) => self.render_open_row(session, flat, window, cx),
                        SidebarConversation::Stored(summary) => self.render_stored_row(summary, flat, window, cx),
                    };
                    target.push(row);
                    shown += 1;
                }
            }
            if !flat && count == 0 {
                target.push(h_flex().h(px(30.)).flex_none().pl(px(36.)).text_size(px(13.))
                    .text_color(color(theme::FAINT)).child(if self.session_filter.active() { "没有符合条件的对话" } else { "暂无对话" }).into_any_element());
            } else if !flat && count > SIDEBAR_SESSION_LIMIT && (all || count > shown) {
                let cwd = project.cwd.clone();
                target.push(h_flex().id(("more-sessions", project_index)).h(px(30.)).flex_none().pl(px(36.))
                    .rounded(px(9.)).text_size(px(13.)).text_color(color(theme::MUTED)).cursor_pointer()
                    .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT_2)))
                    .child(if all { "收起".to_string() } else { format!("展开其余 {} 个", count - shown) })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.expanded_projects.remove(&cwd) { this.expanded_projects.insert(cwd.clone()); }
                        cx.notify();
                    })).into_any_element());
            }
        }
        // Chats without a project, plus conversations started outside any known project.
        let outside: Vec<&Entity<Session>> = self
            .open_sessions
            .iter()
            .filter(|session| {
                let session = session.read(cx);
                self.project_index(session.project()).is_none() && session.has_history() && !session.archived()
                    && self.session_filter.project_matches(session.project()) && self.session_filter.accepts_live(session)
            })
            .collect();
        chat_entries.extend(outside.into_iter().map(|session| {
            let state = session.read(cx);
            let keep_visible = state.status() != Status::Idle || self.is_visible(session, cx);
            (state.modified.unwrap_or(SystemTime::UNIX_EPOCH), keep_visible, SidebarConversation::Open(session))
        }));
        chat_entries.sort_by(|left, right| right.0.cmp(&left.0));
        if !chat_entries.is_empty() { filter_has_matches = true; }
        if self.session_filter.project_matches(&chats_root) && !(self.session_filter.active() && chat_entries.is_empty()) {
            let mut section: Vec<AnyElement> = vec![h_flex().flex_none().h(px(40.)).pl(px(10.)).pr(px(6.)).pt(px(16.)).pb(px(6.))
                .child(div().flex_1().text_size(px(12.5)).line_height(px(18.)).text_color(color(theme::MUTED)).child("聊天"))
                .child(icon_button("new-free-chat", Lucide::SquarePen, 24.).my(px(-5.)).text_color(color(theme::MUTED))
                    .role(Role::Button).aria_label("新聊天，不关联项目")
                    .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("新聊天，不关联项目").build(window, cx))
                    .on_click(cx.listener(|this, _, window, cx| this.new_chat(Some(store::new_chat_dir()), window, cx))))
                .into_any_element()];
            if chat_entries.is_empty() {
                section.push(div().flex_none().pt(px(2.)).px(px(10.)).pb(px(6.)).text_size(px(12.5)).line_height(relative(1.5))
                    .text_color(color(theme::FAINT)).child("不关联项目的对话放在这里，适合问问题、讨论方案。").into_any_element());
            }
            let count = chat_entries.len();
            let all = self.expanded_projects.contains(&chats_root);
            let mut shown = 0;
            for (index, (_, keep_visible, entry)) in chat_entries.into_iter().enumerate() {
                if all || index < SIDEBAR_SESSION_LIMIT || keep_visible {
                    section.push(match entry {
                        SidebarConversation::Open(session) => self.render_open_row(session, true, window, cx),
                        SidebarConversation::Stored(summary) => self.render_stored_row(summary, true, window, cx),
                    });
                    shown += 1;
                }
            }
            if count > SIDEBAR_SESSION_LIMIT && (all || count > shown) {
                let cwd = chats_root.clone();
                section.push(h_flex().id("more-chats").h(px(30.)).flex_none().pl(px(36.))
                    .rounded(px(9.)).text_size(px(13.)).text_color(color(theme::MUTED)).cursor_pointer()
                    .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT_2)))
                    .child(if all { "收起".to_string() } else { format!("展开其余 {} 个", count - shown) })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.expanded_projects.remove(&cwd) { this.expanded_projects.insert(cwd.clone()); }
                        cx.notify();
                    })).into_any_element());
            }
            rows.splice(0..0, section);
        }
        if self.session_filter.active() && !filter_has_matches {
            rows.push(div().pl(px(12.)).py(px(8.)).text_size(px(13.)).text_color(color(theme::FAINT))
                .child("没有符合条件的对话").into_any_element());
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
                    .child(gpui_kit::img(MARK).size(px(20.)).rounded(px(4.)).overflow_hidden())
                    .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child("Dolina"))
                    .child(div().flex_1())
                    .child(self.session_filter_button(window, cx))
                    .child(icon_button("sidebar-search", Lucide::Search, 28.)
                        .test_support()
                        .role(Role::Button).aria_label("搜索")
                        .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new(palette::SEARCH_HINT).build(window, cx))
                        .on_click(cx.listener(|this, _, window, cx| this.show_palette(window, cx)))),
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
                    .children(self.plugin_sidebar(window, cx))
                    .children(rows),
            )
    }

    fn project_menu(&self, index: usize, project: &Project, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cwd = project.cwd.clone();
        let edit = cwd.clone();
        let owner = cx.entity().downgrade();
        let menu_owner = owner.clone();
        let placement = window.use_keyed_state(("project-menu-placement", index), cx, |_, _| Cell::new(false));
        let above = placement.read(cx).get();
        div()
            .on_children_prepainted(move |children, window, cx| {
                if let Some(trigger) = children.first() {
                    placement.read(cx).set(trigger.bottom() + px(PROJECT_MENU_HEIGHT + 14.) > window.viewport_size().height);
                }
            })
            .flex_none()
            .child(Popover::new(("project-menu", index))
                .anchor(if above { Anchor::BottomLeft } else { Anchor::TopLeft })
                .offset(px(6.))
                .appearance(false)
                .track_focus(&self.project_menu_focus)
                .trigger(Trigger::new(move |open| {
                    icon_button(("project-more", index), Lucide::Ellipsis, 24.)
                        .role(Role::Button).aria_label("项目更多操作").aria_expanded(open)
                        .when(open, |button| button.bg(color(theme::RAISED_2)).text_color(color(theme::TEXT)))
                        .when(!open, |button| button.invisible().group_hover("project", |style| style.visible()))
                        .into_any_element()
                }))
                .on_open_change(move |open, _, cx| {
                    owner.update(cx, |this, cx| {
                        if *open {
                            this.close_project_card(cx);
                            this.project_menu_open = Some(cwd.clone());
                        } else if this.project_menu_open.as_ref() == Some(&cwd) {
                            this.project_menu_open = None;
                        }
                        this.project_menu_selection = None;
                        cx.notify();
                    }).ok();
                })
                .content(move |_, _, cx| render_project_menu(&menu_owner, &edit, above, cx)))
    }

    fn hide_sidebar_project(&mut self, cwd: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let mut projects = self.projects.clone();
        let Some(project) = projects.iter_mut().find(|p| p.cwd == cwd) else { return; };
        project.config.hidden = true;
        let name = project.name();
        match store::save_projects_at(&Self::project_file(), &projects) {
            Ok(()) => {
                self.projects = projects;
                window.push_notification(format!("已从侧栏移除 {name}"), cx);
                cx.notify();
            }
            Err(error) => window.push_notification(format!("无法保存项目：{error}"), cx),
        }
    }

    fn render_project_card(&self, window: &Window, cx: &mut Context<Self>) -> Option<(Bounds<Pixels>, AnyElement)> {
        let (cwd, at) = self.project_card.as_ref()?;
        let index = self.project_index(cwd)?;
        let project = &self.projects[index];
        if project.config.hidden { return None; }
        let open: Vec<_> = self.open_sessions.iter().filter(|s| {
            let s = s.read(cx);
            self.project_index(s.project()) == Some(index) && s.has_history()
        }).collect();
        let count = open.len() + project.sessions.iter().filter(|row| {
            !open.iter().any(|s| s.read(cx).matches(row))
        }).count();
        let dirs = project.directories();
        let width = (window.viewport_size().width - px(16.)).min(px(360.)).max(px(200.));
        let dirs_height = (dirs.len() as f32 * 32.).min(224.);
        let height = px(dirs_height + 112.);
        let position = point(at.x.min(window.viewport_size().width - width - px(8.)).max(px(8.)),
            at.y.min(window.viewport_size().height - height - px(8.)).max(px(8.)));
        let edit = cwd.clone();
        let rule = || div().mx(px(4.)).my(px(6.)).border_t_1().border_color(color(theme::MENU_RULE));
        let card = v_flex().id("project-details").absolute().left(position.x).top(position.y).w(width)
            .p(px(6.)).occlude().rounded(px(12.)).border_1().border_color(color(theme::MENU_BORDER)).bg(color(theme::MENU))
            .shadow(vec![BoxShadow { color: theme::shadow(0.45, 0.12), offset: point(px(0.), px(18.)), blur_radius: px(40.), spread_radius: px(0.), inset: false }])
            .on_hover(cx.listener(|this, over, window, cx| {
                if *over { this.project_card_task = None; } else { this.delay_close_card(window, cx); }
            }))
            .child(h_flex().gap(px(10.)).px(px(10.)).pt(px(8.)).pb(px(2.)).text_size(px(14.))
                .font_weight(FontWeight::SEMIBOLD).child(Icon::new(Lucide::Folder).size(px(16.)).text_color(color(theme::MUTED)))
                .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(project.name())))
            .child(div().pl(px(36.)).pt(px(4.)).pb(px(6.)).text_size(px(12.5)).text_color(color(theme::MUTED))
                .child(format!("{} · {} 个目录", if count == 0 { "暂无对话".into() } else { format!("{count} 个对话") }, dirs.len())))
            .child(rule())
            .child(v_flex().id("project-card-paths").max_h(px(dirs_height)).overflow_y_scroll()
                .children(dirs.into_iter().enumerate().map(|(i, path)| {
                    project_card_row(("project-card-path", i), Lucide::Folder)
                        .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis()
                            .font_family("IBM Plex Mono").text_size(px(12.5)).child(crate::project::display_path(&path)))
                        .when(i == 0, |row| row.child(crate::project::main_badge()))
                        .on_click(cx.listener(move |this, _, _, cx| { this.close_project_card(cx); cx.reveal_path(&path); }))
                })))
            .child(rule())
            .child(project_card_row("project-card-edit", Lucide::Cog).child("编辑项目")
                .on_click(cx.listener(move |this, _, window, cx| { this.close_project_card(cx); this.edit_project(&edit, window, cx); })));
        Some((Bounds::new(position, gpui_kit::size(width, height)), card.with_animation("project-card-entrance",
            Animation::new(Duration::from_millis(160)), |card, t| card.opacity(t)).into_any_element()))
    }

    fn render_open_row(&self, session: &Entity<Session>, flat: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // A new conversation slides in from the left with a brief accent wash.
        let shown = entrance(self.row_added.get(&session.entity_id()).copied(), Duration::from_millis(450), window, cx);
        let focused = self.focused_session(cx).as_ref() == Some(session);
        let visible = self.is_visible(session, cx);
        let state = session.read(cx);
        let status = state.status();
        let meta: Option<AnyElement> = match status {
            Status::Running => {
                use gpui_kit::component::Sizable as _;
                Some(gpui_kit::component::spinner::Spinner::new()
                    .color(color(theme::SLATE))
                    .with_size(gpui_kit::component::Size::Size(px(13.)))
                    .into_any_element())
            }
            Status::NeedsApproval => {
                let label = match state.pending() {
                    Some(Pending::Dialog { question, .. }) => match question.kind {
                        QuestionKind::Select => "待选择",
                        QuestionKind::Confirm => "待确认",
                        QuestionKind::Input | QuestionKind::Editor => "待填写",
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
                if added + removed > 0 {
                    Some(timeline::line_counts_inline(added, removed, cx))
                } else {
                    state.modified.map(session_time)
                }
            }
        };
        let activity = state.sidebar_activity().map(|(what, elapsed)| {
            let elapsed = elapsed.map(elapsed_text).unwrap_or_default();
            let tint = if status == Status::NeedsApproval { alpha(theme::ACCENT_TEXT, if theme::is_dark() { 0.7 } else { 0.85 }) } else { color(theme::FAINT) };
            gpui_kit::TestSupportExt::test_support(h_flex().id(("sidebar-activity", session.entity_id().as_u64())))
                .w_full().h(px(16.)).flex_none().gap(px(8.))
                .font_family(cx.theme().mono_font_family.clone()).text_size(px(11.5)).text_color(tint)
                .whitespace_nowrap()
                .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().child(what))
                .child(div().flex_none().child(elapsed)).into_any_element()
        });
        let title = state.title();
        let target = session.clone();
        let menu_target = MenuConversation::Open(session.clone());
        let row_id = ElementId::from(("open-session", session.entity_id().as_u64()));
        let outlined = session_menu::is_outlined(&row_id, cx);
        session_row(row_id.clone(), title,
            SidebarRow { flat, on: focused && !self.plugin_surface.is_open(), shown: visible && !focused && !self.plugin_surface.is_open(), meta, activity, agent:Some(state.agent),
                forked: state.fork_origin().is_some(), automation: state.automation_id().is_some(),
                room: state.group.is_some(), from_group: state.from_group().map(|origin| origin.title.clone()) }, window, cx)
            .when(shown < 1., |this| {
                let base = color(if focused { theme::RAISED_2 } else { theme::SIDE });
                this.relative().left(px((shown - 1.) * 8.)).opacity(shown).bg(base.blend(alpha(theme::ACCENT, 0.14 * (1. - shown))))
            })
            .on_click(cx.listener(move |this, _, window, cx| this.open_session(target.clone(), window, cx)))
            .when(outlined, |row| row.child(session_menu::outline(9.)))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, event: &gpui_kit::MouseDownEvent, window, cx| {
                // Keeps the containers from taking focus back from the menu.
                window.prevent_default();
                this.open_session_menu(menu_target.clone(), Some(row_id.clone()), MenuPlace::Pointer(event.position), window, cx);
            }))
            .into_any_element()
    }

    fn render_stored_row(&self, summary: &SessionSummary, flat: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let id = SharedString::from(summary.id().map_or_else(
            || summary.path().map_or_else(String::new, |path| path.display().to_string()), |id| id.to_string(),
        ));
        let target = summary.clone();
        let menu_target = MenuConversation::Stored(summary.clone());
        let row_id = ElementId::from(id.clone());
        let outlined = session_menu::is_outlined(&row_id, cx);
        session_row(id, summary.title.clone().into(), SidebarRow {
            forked: summary.record.as_ref().is_some_and(|record| record.fork_origin.is_some()),
            automation: summary.record.as_ref().is_some_and(|record| record.automation.is_some()),
            room: summary.record.as_ref().is_some_and(|record| record.is_room()),
            from_group: summary.record.as_ref().and_then(|record| record.from_group.as_ref()).map(|origin| origin.title.clone()),
            flat, agent:AgentKind::from_id(summary.agent()), meta: Some(session_time(summary.modified)), ..SidebarRow::default()
        }, window, cx)
            .on_click(cx.listener(move |this, _, window, cx| this.open_stored(&target, window, cx)))
            .when(outlined, |row| row.child(session_menu::outline(9.)))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, event: &gpui_kit::MouseDownEvent, window, cx| {
                // Keeps the containers from taking focus back from the menu.
                window.prevent_default();
                this.open_session_menu(menu_target.clone(), Some(row_id.clone()), MenuPlace::Pointer(event.position), window, cx);
            }))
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

    /// Every command the focused conversation ran, with its output.
    fn render_terminal(&self, cx: &mut Context<Self>) -> AnyElement {
        use gpui_kit::TestSupportExt as _;

        let blocks: Vec<(u64, String, String, bool)> = self
            .focused_session(cx)
            .map(|session| {
                session
                    .read(cx)
                    .items
                    .iter()
                    .filter_map(|item| match &item.kind {
                        ItemKind::Tool(tool) if step_kind(&tool.name) == StepKind::Run || tool.kind == Some(ToolKind::Execute) => {
                            let lines: Vec<&str> = tool.output.lines().collect();
                            let tail = lines[lines.len().saturating_sub(TERMINAL_TAIL)..].join("\n");
                            let running = matches!(tool.status, ToolStatus::Running | ToolStatus::Pending);
                            let command = command_of(tool);
                            Some((item.id, if command.is_empty() { tool.name.clone() } else { command }, tail, running))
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
        if self.terminal_scroll.max_offset().y + self.terminal_scroll.offset().y <= px(2.) {
            self.terminal_scroll.scroll_to_bottom();
        }
        v_flex()
            .id("terminal")
            .test_support()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.terminal_scroll)
            .px(px(18.))
            .py(px(14.))
            .gap(px(16.))
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(px(12.5))
            .line_height(relative(1.75))
            .text_color(color(theme::MUTED))
            .children(blocks.into_iter().map(|(id, command, output, running)| {
                v_flex()
                    .child(h_flex().child(div().text_color(color(theme::ACCENT)).child("$ ")).child(div().text_color(color(theme::TEXT)).child(command)))
                    .when(!output.is_empty(), |this| this.child(output))
                    .when(running, |this| this.child(div().ml(px(2.)).w(px(7.)).h(px(15.)).rounded(px(1.))
                        .bg(color(theme::ACCENT)).with_animation(("terminal-caret", id),
                            Animation::new(Duration::from_millis(900)).repeat(), |caret, progress| {
                                caret.opacity(if progress < 0.5 { 1. } else { 0. })
                            })))
            }))
            .into_any_element()
    }

    /// Push window-level layout facts down to the panes and point the review panel at the focused conversation.
    fn sync_panes(&mut self, widths: &[f32], show_sidebar: bool, cx: &mut Context<Self>) {
        let count = self.panes.len();
        self.focused = self.focused.min(count.saturating_sub(1));
        for (index, (pane, &width)) in self.panes.iter().zip(widths).enumerate() {
            let focused = index == self.focused && !self.palette.as_ref().is_some_and(palette::Palette::is_open);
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
        let focused = self.focused_session(cx);
        let terminal_session = focused.as_ref().map(Entity::entity_id);
        if self.terminal_session != terminal_session {
            self.terminal_session = terminal_session;
            self.terminal_scroll = ScrollHandle::new();
            self.review.update(cx, |review, _| review.set_session(focused.as_ref().map(Entity::downgrade)));
        }
        let cwd = focused.map(|session| session.read(cx).cwd.clone());
        if self.review.read(cx).cwd() != cwd.as_deref() {
            self.review.update(cx, |review, cx| review.set_cwd(cwd, cx));
        }
    }
}

/// Chats without a project share one bucket in the sidebar and history.
fn bucket(cwd: &Path) -> PathBuf {
    if store::is_chat_dir(cwd) { store::chats_root() } else { cwd.to_path_buf() }
}

fn project_card_row(id: impl Into<ElementId>, icon: Lucide) -> gpui_kit::Stateful<gpui_kit::Div> {
    h_flex().id(id).min_h(px(32.)).flex_none().gap(px(10.)).px(px(10.)).rounded(px(8.))
        .text_size(px(13.5)).text_color(color(theme::TEXT_2)).cursor_pointer()
        .hover(|style| style.bg(color(theme::MENU_HOVER)).text_color(color(theme::TEXT)))
        .child(Icon::new(icon).size(px(14.)).text_color(color(theme::MUTED)))
}

#[derive(Clone)]
enum ProjectMenuItem {
    Edit,
    Reveal,
    CopyPath,
    Hide,
    Plugin(EntityId, crate::plugins::declarative::CommandRow),
}

#[derive(Clone, PartialEq, Eq)]
enum ProjectMenuKey {
    Edit, Reveal, CopyPath, Hide,
    Plugin(EntityId, crate::plugins::declarative::CommandTarget),
}

impl ProjectMenuItem {
    fn key(&self) -> ProjectMenuKey {
        match self {
            Self::Edit => ProjectMenuKey::Edit,
            Self::Reveal => ProjectMenuKey::Reveal,
            Self::CopyPath => ProjectMenuKey::CopyPath,
            Self::Hide => ProjectMenuKey::Hide,
            Self::Plugin(id, row) => ProjectMenuKey::Plugin(*id, row.target.clone()),
        }
    }
    fn presentation(&self) -> (SharedString, Lucide, Option<SharedString>) {
        match self {
            Self::Edit => ("编辑项目…".into(), Lucide::Sun, None),
            Self::Reveal => ("在访达中显示".into(), Lucide::Folder, None),
            Self::CopyPath => ("复制主目录路径".into(), Lucide::Copy, None),
            Self::Hide => ("从侧栏移除".into(), Lucide::X, Some("不会删除文件和对话记录".into())),
            Self::Plugin(_, row) => (row.title.clone().into(), Lucide::WandSparkles,
                Some(crate::plugins::declarative::menu_subtitle(row).into())),
        }
    }

    fn run(self, path: PathBuf, window: &mut Window, cx: &mut App) {
        match self {
            Self::Edit => Workspace::with_global(window, cx, move |workspace, window, cx| workspace.edit_project(&path, window, cx)),
            Self::Reveal => cx.reveal_path(&path),
            Self::CopyPath => {
                cx.write_to_clipboard(ClipboardItem::new_string(path.display().to_string()));
                window.push_notification("已复制主目录路径", cx);
            }
            Self::Hide => Workspace::with_global(window, cx, move |workspace, window, cx| workspace.hide_sidebar_project(&path, window, cx)),
            Self::Plugin(id, row) => Workspace::with_global(window, cx, move |workspace, window, cx| {
                if workspace.plugin_menu_rows(crate::plugins::declarative::MenuLocation::Project, Some(&path), cx)
                    .into_iter().any(|(session, action)| session == id && action.target == row.target) {
                    workspace.run_plugin_menu(crate::plugins::declarative::MenuLocation::Project, &row.target, id, window, cx);
                }
            }),
        }
    }
}

fn render_project_menu(owner: &WeakEntity<Workspace>, path: &Path, above: bool, cx: &mut Context<PopoverState>) -> AnyElement {
    let Some(workspace) = owner.upgrade() else { return div().into_any_element(); };
    let selection = workspace.read(cx).project_menu_selection.as_ref();
    let focus = workspace.read(cx).project_menu_focus.clone();
    use crate::plugins::declarative::MenuLocation;
    let mut entries = vec![ProjectMenuItem::Edit, ProjectMenuItem::Reveal, ProjectMenuItem::CopyPath];
    entries.extend(workspace.read(cx).plugin_menu_rows(MenuLocation::Project, Some(path), cx)
        .into_iter().map(|(id, row)| ProjectMenuItem::Plugin(id, row)));
    entries.push(ProjectMenuItem::Hide);
    let keys = entries.iter().map(ProjectMenuItem::key).collect::<Vec<_>>();
    let selection = selection.and_then(|selected| keys.iter().position(|key| key == selected));
    let popover = cx.entity();
    let action = |item: ProjectMenuItem| {
        let popover = popover.clone();
        let path = path.to_path_buf();
        move |window: &mut Window, cx: &mut App| {
            popover.update(cx, |state, cx| state.dismiss(window, cx));
            item.clone().run(path.clone(), window, cx);
        }
    };
    let step = |direction: isize| {
        let workspace = workspace.clone();
        let keys = keys.clone();
        move |cx: &mut App| workspace.update(cx, |this, cx| {
            let count = keys.len();
            let current = this.project_menu_selection.as_ref().and_then(|selected| keys.iter().position(|key| key == selected));
            let next = current.map_or_else(
                || if direction > 0 { 0 } else { count - 1 },
                |index| (index as isize + direction).rem_euclid(count as isize) as usize,
            );
            this.project_menu_selection = keys.get(next).cloned();
            cx.notify();
        })
    };
    let up = step(-1);
    let down = step(1);
    let confirm = selection.and_then(|index| entries.get(index).cloned()).map(action);
    let mut menu = v_flex()
        .id("project-actions-menu")
        .role(Role::Menu).aria_label("项目操作")
        .key_context(PROJECT_MENU_CONTEXT).track_focus(&focus)
        .w(px(if entries.len() > 4 { 276. } else { 220. })).p(px(6.)).rounded(px(12.))
        .bg(color(theme::MENU)).border_1().border_color(color(theme::MENU_BORDER))
        .shadow(vec![BoxShadow { color: theme::shadow(0.45, 0.12), offset: point(px(0.), px(18.)),
            blur_radius: px(40.), spread_radius: px(0.), inset: false }])
        .on_action(move |_: &ProjectMenuUp, _, cx| up(cx))
        .on_action(move |_: &ProjectMenuDown, _, cx| down(cx))
        .on_action(move |_: &ProjectMenuConfirm, window, cx| {
            if let Some(action) = &confirm { action(window, cx); }
        });
    for (index, item) in entries.into_iter().enumerate() {
        let (label, icon, description) = item.presentation();
        if matches!(item, ProjectMenuItem::Plugin(..)) && index == 3 {
            menu = menu.child(div().mx(px(4.)).my(px(6.)).h(px(1.)).bg(color(theme::MENU_RULE)))
                .child(div().px(px(10.)).py(px(3.)).text_size(px(11.5)).text_color(color(theme::FAINT)).child("插件动作"));
        }
        let rule = matches!(item, ProjectMenuItem::Hide);
        let click = action(item);
        if rule {
            menu = menu.child(div().mx(px(4.)).my(px(6.)).h(px(1.)).bg(color(theme::MENU_RULE)));
        }
        menu = menu.child(h_flex().id(("project-actions-item", index))
            .role(Role::MenuItem).aria_label(label.clone())
            .h(px(if description.is_some() { 50.5 } else { 33. })).flex_none()
            .px(px(10.)).gap(px(10.)).rounded(px(8.))
            .text_size(px(13.5)).text_color(color(theme::TEXT_2))
            .when(selection == Some(index), |row| row.bg(color(theme::MENU_HOVER)).text_color(color(theme::TEXT)))
            .hover(|row| row.bg(color(theme::MENU_HOVER)).text_color(color(theme::TEXT)))
            .cursor_pointer()
            .child(Icon::new(icon).size(px(14.)).text_color(color(theme::MUTED)))
            .child(v_flex().min_w_0().child(div().line_height(px(19.5)).truncate().child(label))
                .when_some(description, |copy, description| copy.child(
                    div().mt(px(1.)).text_size(px(12.)).line_height(px(16.)).truncate().text_color(color(theme::FAINT)).child(description),
                )))
            .on_click(move |_, window, cx| click(window, cx)));
    }
    menu.with_animation("project-menu-in", Animation::new(Duration::from_millis(160)).with_easing(|t| 1. - (1. - t).powi(4)), move |menu, t| {
        menu.relative().top(px(if above { 4. } else { -4. } * (1. - t))).opacity(t)
    }).into_any_element()
}

#[derive(Default)]
struct TitleHover {
    since: Cell<Option<Instant>>,
    width: Cell<Pixels>,
}

#[derive(Default)]
struct SidebarRow {
    agent: Option<AgentKind>,
    forked: bool,
    automation: bool,
    /// A group chat, marked with the group glyph instead of an Agent.
    room: bool,
    /// The group chat this conversation was started from.
    from_group: Option<String>,
    flat: bool,
    on: bool,
    shown: bool,
    meta: Option<AnyElement>,
    activity: Option<AnyElement>,
}

/// The grouped badge occupies the existing gutter, so the activity line and
/// the title share the same start column instead of indenting the title twice.
fn session_row(
    id: impl Into<ElementId>, title: SharedString, row: SidebarRow, window: &mut Window, cx: &mut App,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let SidebarRow { agent, forked, automation, room, from_group, flat, on, shown, meta, activity } = row;
    let id = id.into();
    let state = window.use_keyed_state(id.clone(), cx, |_, _| TitleHover::default());
    let hover = state.read(cx);
    let mut shift = px(0.);
    let mut scroll = false;
    let title: SharedString = title.replace(['\n', '\r'], " ").into();
    if let Some(since) = hover.since.get().filter(|_| !cx.reduce_motion()) {
        let full = window.text_system().shape_line(title.clone(), px(14.), &[TextRun {
            len: title.len(), font: gpui_kit::font(cx.theme().font_family.clone()), color: color(theme::TEXT),
            background_color: None, underline: None, strikethrough: None,
        }], None).width;
        let over = f32::from(full - hover.width.get());
        if over >= 2. {
            let delay = 0.4;
            let duration = (over / 45.).max(0.6);
            let elapsed = since.elapsed().as_secs_f32();
            if elapsed < delay + duration { window.request_animation_frame(); }
            scroll = elapsed >= delay;
            shift = px(-over * ((elapsed - delay) / duration).clamp(0., 1.));
        }
    }
    let measure = state.clone();
    let badge = || if room { crate::pane::group_view::group_mark(16.) } else {
        agent.map(|kind| agents::mark(kind.setup(), 16.).opacity(0.85)).unwrap_or_else(|| div().size(px(16.)).flex_none())
    };
    let from_mark = from_group.map(|title| {
        let tip = format!("来自群聊「{title}」");
        div().id(SharedString::from(format!("from-group-{id}"))).flex_none().text_color(color(theme::SLATE))
            .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
            .child(Icon::new(Lucide::Users).size(px(12.)))
    });
    let text = div().on_children_prepainted(move |children, _, cx| {
        if let Some(bounds) = children.first() { measure.read(cx).width.set(bounds.size.width); }
    })
        .flex_1().min_w_0().h(px(20.)).relative().overflow_hidden()
        .child(div().size_full().whitespace_nowrap().text_ellipsis().when(!scroll, |row| row.child(title.clone())))
        .when(scroll, |row| row.child(div().absolute().top_0().left(shift).w(px(6000.)).whitespace_nowrap().child(title.clone())));
    let busy = activity.is_some();
    v_flex()
        .id(id)
        .role(Role::Button).aria_label(format!("{}{}", agent.map_or_else(|| title.to_string(), |a| format!("{title} · {}", a.setup().name)),
            if automation { " · 自动化" } else { "" }))
        .relative()
        .w_full()
        .h(px(if busy { 51. } else { 34. }))
        .gap(px(1.))
        .py(px(7.))
        .flex_none()
        .pl(px(if flat { 10. } else { 36. }))
        .pr(px(10.))
        .rounded(px(9.))
        .text_size(px(14.))
        .cursor_pointer()
        .on_hover(move |over, window, cx| {
            state.read(cx).since.set(over.then(Instant::now));
            window.refresh();
        })
        .when(on, |this| this.bg(color(theme::RAISED_2)).text_color(color(theme::TEXT)))
        .when(!on, |this| {
            this.text_color(color(theme::TEXT_2))
                .when(shown, |this| this.bg(color(theme::OTHER_SESSION)))
                .hover(|style| style.bg(color(theme::HOVER)))
        })
        .when(!flat, |row| row.child(badge().absolute().left(px(12.)).top(px(9.))))
        .child(h_flex().w_full().h(px(20.)).flex_none().gap(px(8.))
            .when(flat, |line| line.child(badge().ml(px(-2.))))
            .when(forked, |line| line.child(Icon::new(Lucide::GitFork).size(px(12.)).text_color(color(theme::SLATE))))
            .children(from_mark)
            .when(automation, |line| line.child(Icon::new(Lucide::Clock).size(px(11.)).text_color(color(theme::FAINT))))
            .child(text)
            .when_some(meta, |line, meta| line.child(div().flex_none().child(meta))))
        .children(activity)
}

fn session_time(modified: SystemTime) -> AnyElement {
    div().text_size(px(12.)).text_color(color(theme::FAINT)).whitespace_nowrap()
        .child(relative_time(modified)).into_any_element()
}

fn elapsed_text(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < 60 { format!("{seconds} 秒") } else { format!("{} 分 {} 秒", seconds / 60, seconds % 60) }
}

pub(crate) fn relative_time(time: SystemTime) -> String {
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
        if agents::take_changed() {
            cx.defer_in(window, |this, window, cx| this.probe_agents(window, cx));
        }
        let palette = self.render_palette(window, cx);
        div().relative().size_full()
            .font_family(cx.theme().font_family.clone())
            .on_action(cx.listener(|this, _: &OpenPalette, window, cx| this.show_palette(window, cx)))
            .on_key_down(cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| this.plugin_shortcut(event, window, cx)))
            .child(crate::covered_window::watch_input())
            .child(self.render_page(window, cx))
            .children(self.update_entry_overlay(cx))
            .children(palette)
    }
}

impl Workspace {
    fn render_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.sync_agent_tabs(cx);
        self.recheck_plugin_page(cx);
        // A narrow review or plugin page can hide a chat without changing tabs.
        if self.in_front(window) && self.chats_visible(window) {
            self.read_visible_sessions(cx);
        }
        if self.crew.opened.is_some() {
            return self.render_crew(window, cx);
        }
        if self.automation.opened.is_some() {
            return self.render_automation(window, cx);
        }
        if self.overview.is_open() {
            return self.render_overview(window, cx);
        }
        if let Some(tab) = self.settings {
            let entered = settings::fade(self.settings_entered, window, cx);
            let width = f32::from(window.viewport_size().width) - RAIL_WIDTH;
            let about = (tab == SettingsTab::About).then(|| self.render_about_update(cx));
            return qa_resize_root(h_flex()).id("settings-workspace").key_context(CONTEXT).relative().size_full().bg(color(theme::MAIN))
                .text_color(color(theme::TEXT)).font_family(cx.theme().font_family.clone())
                .on_action(cx.listener(|this, _: &OpenSettings, window, cx| this.open_agent_settings(window, cx)))
                .on_action(cx.listener(|this, _: &OpenOverview, window, cx| this.show_overview(window, cx)))
                .child(self.render_rail(window, cx))
                .child(settings::render(tab, &self.settings_focus.clone(), width, width + RAIL_WIDTH, entered, self.models_page.clone(), about, self, window, cx))
                .children(self.render_session_toasts(window, cx))
                .into_any_element();
        }
        let viewport = f32::from(window.viewport_size().width);
        let room = self.pane_room(viewport);
        let sidebar_fits = self.sidebar_fits(room);
        let sidebar_inline = sidebar_fits && self.sidebar_open;
        if sidebar_fits {
            self.sidebar_peek = false;
        }
        let sidebar_overlay = !sidebar_fits && self.sidebar_peek;
        let review_overlay = self.review_wide || self.review_overlays(room);
        let preferred_review = (viewport * 0.44).floor().min(600.);
        let inline_room = room - if sidebar_inline { SIDEBAR_WIDTH } else { 0. };
        let review_width = if self.review_wide {
            room.min(1180.)
        } else if review_overlay {
            MIN_REVIEW_WIDTH.min(room)
        } else {
            preferred_review.min((inline_room - self.panes.len() as f32 * MIN_PANE_WIDTH).max(MIN_REVIEW_WIDTH))
        };

        let sidebar_width = SIDEBAR_WIDTH * self.sidebar_reveal.amount(sidebar_inline, window, cx);
        let overlay_sidebar_width = SIDEBAR_WIDTH * self.sidebar_overlay_reveal.amount(sidebar_overlay, window, cx);
        let shown_review_width = review_width * self.review_reveal.amount(self.review_open, window, cx);
        let pane_room = room - sidebar_width - if review_overlay { 0. } else { shown_review_width };
        let widths = pane_widths(pane_room, &self.pane_shares);
        self.sync_panes(&widths, sidebar_inline, cx);

        let overlay_shadow = |x| vec![BoxShadow {
            color: theme::shadow(0.33, 0.08),
            offset: point(px(x), px(0.)),
            blur_radius: px(30.),
            spread_radius: px(0.),
            inset: false,
        }];

        let project_card = if sidebar_width > 0. || overlay_sidebar_width > 0. { self.render_project_card(window, cx) } else { None };
        let card_bounds = project_card.as_ref().map(|(bounds, _)| *bounds);
        qa_resize_root(h_flex())
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .capture_any_mouse_down(cx.listener(move |this, event: &gpui_kit::MouseDownEvent, _, cx| {
                if !card_bounds.is_some_and(|bounds| bounds.contains(&event.position)) {
                    this.close_project_card(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| this.open_agent_settings(window, cx)))
            .on_action(cx.listener(|this, _: &OpenOverview, window, cx| this.show_overview(window, cx)))
            .on_action(cx.listener(|this, _: &NewChat, window, cx| this.new_chat(None, window, cx)))
            .on_action(cx.listener(|this, _: &OpenProject, window, cx| this.open_project(None, window, cx)))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                if this.plugin_surface.is_open() { this.close_plugin_page(window, cx); }
                else { this.close_active_tab(window, cx); }
            }))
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
            .child(self.render_rail(window, cx))
            .when(sidebar_width > 0., |this| {
                this.child(div().id("sidebar-inline").flex_none().h_full().w(px(sidebar_width)).overflow_hidden().child(self.render_sidebar(window, cx)))
            })
            .map(|root| if self.plugin_surface.is_open() {
                root.child(self.render_plugin_page(room - sidebar_width, window, cx))
            } else {
                root.child(self.render_panes(&widths, RAIL_WIDTH + sidebar_width, pane_room, cx))
            })
            .when(overlay_sidebar_width > 0., |this| {
                this.child(
                    div().id("sidebar-overlay").absolute().top_0().left(px(RAIL_WIDTH)).h_full().w(px(overlay_sidebar_width))
                        .occlude().shadow(overlay_shadow(12.)).overflow_hidden().child(self.render_sidebar(window, cx)),
                )
            })
            .when(!self.plugin_surface.is_open() && shown_review_width > 0., |this| {
                this.child(
                    div().flex_none().h_full().w(px(shown_review_width)).overflow_hidden()
                        .when(review_overlay, |this| this.absolute().top_0().right_0().occlude().shadow(overlay_shadow(-12.)))
                        .child(self.render_review(review_width, window, cx)),
                )
            })
            .child(
                div().absolute().top(px(11.)).left(px(86.)).child(
                    icon_button("toggle-sidebar", Lucide::PanelLeft, 28.)
                        .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("切换侧栏 ⌘B").build(window, cx))
                        .on_click(cx.listener(|this, _, window, cx| this.toggle_sidebar(window, cx))),
                ),
            )
            .children(project_card.map(|(_, card)| card))
            .children(self.render_session_menu(cx))
            .children(self.render_session_toasts(window, cx))
            .into_any_element()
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


#[cfg(all(test, feature = "ui-test"))]
#[path = "workspace/agent_tests.rs"]
mod ui_tests;

pub(crate) fn changes_on() -> bool {
    crate::plugins::worker::points::on(crate::plugins::worker::points::CHANGES)
}
