//! The window: sessions on the left, the conversation in the middle, and the
//! project's changes on the right.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::SystemTime;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::message_scroller::MessageScroller;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, TitleBar, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, AppContext as _, Context, Entity, EntityId, FocusHandle, Focusable, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, KeyBinding, ParentElement as _, PathPromptOptions, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, actions, div, px,
};
use pi_rpc::ThinkingLevel;

use crate::git;
use crate::host::{self, ApprovalMode, PiHost};
use crate::review::{ReviewEvent, ReviewPanel};
use crate::session::{Session, SessionEvent, Status};
use crate::store::{self, Project, SessionSummary};
use crate::theme::{self, color};
use crate::timeline::render_item;

const CONTEXT: &str = "Workspace";
const SIDEBAR_WIDTH: f32 = 268.;
const REVIEW_WIDTH: f32 = 500.;
pub const TITLE_BAR_HEIGHT: f32 = 48.;
const NEW_SESSION_KEY: &str = if cfg!(target_os = "macos") { "⌘N" } else { "Ctrl+N" };
const OPEN_PROJECT_KEY: &str = if cfg!(target_os = "macos") { "⌘O" } else { "Ctrl+O" };

actions!(peregrine, [Quit, NewSession, OpenProject, StopRun, ToggleReview]);

pub fn key_bindings() -> Vec<KeyBinding> {
    // Cmd on macOS, Ctrl elsewhere.
    let [quit, new_session, open_project, toggle_review] = if cfg!(target_os = "macos") {
        ["cmd-q", "cmd-n", "cmd-o", "cmd-b"]
    } else {
        ["ctrl-q", "ctrl-n", "ctrl-o", "ctrl-b"]
    };
    vec![
        KeyBinding::new(quit, Quit, None),
        KeyBinding::new(new_session, NewSession, Some(CONTEXT)),
        KeyBinding::new(open_project, OpenProject, Some(CONTEXT)),
        KeyBinding::new(toggle_review, ToggleReview, Some(CONTEXT)),
        KeyBinding::new("escape", StopRun, Some(CONTEXT)),
    ]
}

pub struct Workspace {
    focus_handle: FocusHandle,
    /// Session files on disk, grouped by project, plus folders opened this run.
    projects: Vec<Project>,
    /// Sessions with a timeline in memory: the visible one and any still running.
    open_sessions: Vec<Entity<Session>>,
    active: Option<Entity<Session>>,
    /// The project a new conversation starts in.
    current_project: Option<PathBuf>,
    branch: Option<String>,
    composer: Entity<TextareaState>,
    review: Entity<ReviewPanel>,
    show_review: bool,
    session_subscriptions: HashMap<EntityId, Subscription>,
    /// Redraws the window when the visible session changes.
    _active_observer: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .submit_on_enter(true)
                .placeholder("交代任务，Enter 发送，Shift+Enter 换行")
        });
        let review = cx.new(|_| ReviewPanel::new());

        let composer_subscription = cx.subscribe_in(&composer, window, |this, _, event, window, cx| {
            if let InputEvent::PressEnter { secondary, .. } = event {
                this.submit(*secondary, window, cx);
            }
        });
        let review_subscription = cx.subscribe_in(&review, window, |_, _, event, window, cx| match event {
            ReviewEvent::Message(message) => window.push_notification(message.clone(), cx),
        });

        // A folder passed on the command line becomes the current project.
        let current_project = std::env::args_os().nth(1).map(PathBuf::from).and_then(|path| path.canonicalize().ok());
        let mut workspace = Workspace {
            focus_handle: cx.focus_handle(),
            projects: Vec::new(),
            open_sessions: Vec::new(),
            active: None,
            current_project: None,
            branch: None,
            composer,
            review,
            show_review: true,
            session_subscriptions: HashMap::new(),
            _active_observer: None,
            _subscriptions: vec![composer_subscription, review_subscription],
        };
        if let Some(cwd) = current_project {
            workspace.add_project(cwd.clone());
            workspace.new_session_in(cwd, window, cx);
        }
        workspace.load_projects(cx);
        workspace.probe_pi(window, cx);
        workspace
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
                if default_model.is_none() {
                    window.push_notification("pi 还没有可用的模型。在终端运行 pi 并执行 /login，或配置 models.json。", cx);
                }
                for session in &this.open_sessions {
                    session.update(cx, |session, _| {
                        if session.model.is_none() {
                            session.model = default_model.clone();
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

    fn open_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                this.new_session_in(cwd, window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.current_project.clone().or_else(|| self.projects.first().map(|project| project.cwd.clone()));
        match cwd {
            Some(cwd) => self.new_session_in(cwd, window, cx),
            None => self.open_project(window, cx),
        }
    }

    fn new_session_in(&mut self, cwd: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let session = cx.new(|cx| Session::new(cwd, cx));
        self.activate(session, window, cx);
    }

    fn open_stored(&mut self, summary: &SessionSummary, window: &mut Window, cx: &mut Context<Self>) {
        let existing = self.open_sessions.iter().find(|session| session.read(cx).file.as_ref() == Some(&summary.path)).cloned();
        let session = existing.unwrap_or_else(|| cx.new(|cx| Session::open(summary, cx)));
        self.activate(session, window, cx);
    }

    fn activate(&mut self, session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        if self.active.as_ref() == Some(&session) {
            return;
        }
        if let Some(previous) = self.active.take() {
            let draft = self.composer.read(cx).value().to_string();
            previous.update(cx, |previous, cx| {
                previous.draft = draft;
                previous.release_if_idle(cx);
            });
            self.forget_if_idle(&previous, cx);
        }

        if !self.open_sessions.contains(&session) {
            let subscription = cx.subscribe_in(&session, window, Self::on_session_event);
            self.session_subscriptions.insert(session.entity_id(), subscription);
            self.open_sessions.push(session.clone());
        }

        let (cwd, draft) = {
            let session = session.read(cx);
            (session.cwd.clone(), session.draft.clone())
        };
        self.composer.update(cx, |composer, cx| {
            composer.set_value(draft, window, cx);
            composer.focus(window, cx);
        });
        self.review.update(cx, |review, cx| review.set_cwd(Some(cwd.clone()), cx));
        self.current_project = Some(cwd.clone());
        self._active_observer = Some(cx.observe(&session, |_, _, cx| cx.notify()));
        self.active = Some(session);
        self.refresh_branch(cwd, cx);
        cx.notify();
    }

    /// Drop an idle, out-of-view session from memory. It reloads from its file.
    fn forget_if_idle(&mut self, session: &Entity<Session>, cx: &mut Context<Self>) {
        let (status, file, cwd, title, empty) = {
            let session = session.read(cx);
            (session.status(), session.file.clone(), session.cwd.clone(), session.title.to_string(), session.items.is_empty())
        };
        if status != Status::Idle || session.read(cx).has_process() {
            return;
        }
        if let Some(path) = file {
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
    }

    fn refresh_branch(&mut self, cwd: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let branch = cx.background_spawn(async move { git::branch(&cwd) }).await;
            this.update(cx, |this, cx| {
                this.branch = branch;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn on_session_event(&mut self, session: &Entity<Session>, event: &SessionEvent, window: &mut Window, cx: &mut Context<Self>) {
        let is_active = self.active.as_ref() == Some(session);
        match event {
            SessionEvent::FilesMayHaveChanged if is_active => self.review.update(cx, |review, cx| review.refresh(cx)),
            SessionEvent::FilesMayHaveChanged => {}
            SessionEvent::RestoreDraft(text) if is_active => {
                let current = self.composer.read(cx).value().to_string();
                let restored = join_drafts(text, &current);
                self.composer.update(cx, |composer, cx| composer.set_value(restored, window, cx));
            }
            SessionEvent::RestoreDraft(text) => session.update(cx, |session, _| session.draft = join_drafts(text, &session.draft)),
            SessionEvent::Notify(message) => window.push_notification(message.clone(), cx),
            SessionEvent::Updated => {
                if !is_active {
                    self.forget_if_idle(session, cx);
                }
                cx.notify();
            }
        }
    }

    fn submit(&mut self, follow_up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        if self.active.is_none() {
            self.new_session(window, cx);
        }
        let Some(session) = self.active.clone() else {
            return;
        };
        session.update(cx, |session, cx| session.submit(text, follow_up, cx));
        self.composer.update(cx, |composer, cx| composer.set_value("", window, cx));
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = &self.active {
            session.update(cx, |session, cx| session.stop(cx));
        }
    }

    // -----------------------------------------------------------------------
    // Rendering
    // -----------------------------------------------------------------------

    /// One bar across the window, split to line up with the three columns below.
    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let border = theme.border;
        let mono = theme.mono_font_family.clone();
        let sidebar_bg = theme.sidebar;
        let sidebar_border = theme.sidebar_border;
        let title = self.active.as_ref().map(|session| session.read(cx).title.clone());
        let change_count = self.review.read(cx).file_count();

        let brand = h_flex()
            .w(px(SIDEBAR_WIDTH))
            .flex_shrink_0()
            .h_full()
            .pl(px(84.))
            .gap_2()
            .bg(sidebar_bg)
            .border_r_1()
            .border_color(sidebar_border)
            .child(div().size(px(9.)).rounded_full().bg(color(theme::ACCENT)))
            .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child("Peregrine"));

        let heading = h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .px_5()
            .gap_3()
            .border_b_1()
            .border_color(border)
            .when_some(title, |this, title| {
                this.child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
            })
            .when_some(self.branch.clone(), |this, branch| {
                this.child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1p5()
                        .h(px(24.))
                        .px_2()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(border)
                        .font_family(mono)
                        .text_size(px(12.))
                        .text_color(color(theme::STEEL))
                        .child(Icon::new(Lucide::GitBranch).size_3p5())
                        .child(branch),
                )
            })
            .child(div().flex_1())
            .when(self.active.is_some(), |this| {
                this.child(
                    Button::new("commit-title")
                        .outline()
                        .small()
                        .icon(Icon::new(Lucide::GitCommitHorizontal))
                        .label("提交")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.review.update(cx, |review, cx| review.open_commit_dialog(window, cx))
                        })),
                )
            })
            .child(
                Button::new("toggle-review")
                    .ghost()
                    .small()
                    .icon(Icon::new(if self.show_review { Lucide::PanelRightClose } else { Lucide::PanelRight }))
                    .tooltip("改动面板")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_review = !this.show_review;
                        cx.notify();
                    })),
            );

        let review_tab = h_flex()
            .w(px(REVIEW_WIDTH))
            .flex_shrink_0()
            .h_full()
            .px_5()
            .border_l_1()
            .border_b_1()
            .border_color(border)
            .child(
                h_flex()
                    .h_full()
                    .gap_2()
                    .border_b_2()
                    .border_color(color(theme::ACCENT))
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("改动")
                    .when(change_count > 0, |this| {
                        this.child(
                            div()
                                .px_1p5()
                                .rounded(px(5.))
                                .bg(color(theme::SUBTLE))
                                .text_size(px(11.))
                                .text_color(muted)
                                .child(change_count.to_string()),
                        )
                    }),
            );

        TitleBar::new()
            .h(px(TITLE_BAR_HEIGHT))
            .pl_0()
            .border_b_0()
            .child(
                h_flex()
                    .size_full()
                    .child(brand)
                    .child(heading)
                    .when(self.show_review && self.active.is_some(), |this| this.child(review_tab)),
            )
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let sidebar_bg = theme.sidebar;
        let sidebar_border = theme.sidebar_border;
        let border = theme.border;
        let mut rows: Vec<AnyElement> = Vec::new();
        for (project_index, project) in self.projects.iter().enumerate() {
            let cwd = project.cwd.clone();
            rows.push(
                h_flex()
                    .id(("project", project_index))
                    .group("project")
                    .h(px(30.))
                    .mt_3()
                    .px_2()
                    .gap_2()
                    .text_color(muted)
                    .child(Icon::new(Lucide::Folder).size_3p5())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12.5))
                            .child(project.name()),
                    )
                    .child(
                        div().invisible().group_hover("project", |style| style.visible()).child(
                            Button::new(("new-in-project", project_index))
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(Lucide::Plus))
                                .tooltip("在这个项目里新建对话")
                                .on_click(cx.listener(move |this, _, window, cx| this.new_session_in(cwd.clone(), window, cx))),
                        ),
                    )
                    .into_any_element(),
            );

            let open: Vec<&Entity<Session>> =
                self.open_sessions.iter().filter(|session| session.read(cx).cwd == project.cwd).collect();
            for session in &open {
                rows.push(self.render_open_row(session, cx));
            }
            let open_files: Vec<PathBuf> = open.iter().filter_map(|session| session.read(cx).file.clone()).collect();
            for summary in project.sessions.iter().filter(|summary| !open_files.contains(&summary.path)) {
                rows.push(self.render_stored_row(summary, cx));
            }
        }

        v_flex()
            .w(px(SIDEBAR_WIDTH))
            .flex_shrink_0()
            .h_full()
            .bg(sidebar_bg)
            .border_r_1()
            .border_color(sidebar_border)
            .child(
                v_flex()
                    .px_3()
                    .pt_3()
                    .gap_1()
                    .child(
                        sidebar_action("new-session", Lucide::Plus, "新对话", NEW_SESSION_KEY, cx)
                            .bg(color(theme::SUBTLE))
                            .border_1()
                            .border_color(border)
                            .on_click(cx.listener(|this, _, window, cx| this.new_session(window, cx))),
                    )
                    .child(
                        sidebar_action("open-project", Lucide::FolderPlus, "打开项目…", OPEN_PROJECT_KEY, cx)
                            .on_click(cx.listener(|this, _, window, cx| this.open_project(window, cx))),
                    ),
            )
            .child(
                v_flex()
                    .id("session-list")
                    .flex_1()
                    .min_h_0()
                    .px_3()
                    .pb_3()
                    .overflow_y_scroll()
                    .when(self.projects.is_empty(), |this| {
                        this.child(div().p_2().mt_3().text_size(px(12.5)).text_color(muted).child("还没有对话。打开一个项目开始。"))
                    })
                    .children(rows),
            )
    }

    fn render_open_row(&self, session: &Entity<Session>, cx: &mut Context<Self>) -> AnyElement {
        let active = self.active.as_ref() == Some(session);
        let (title, status) = {
            let session = session.read(cx);
            (session.title.clone(), session.status())
        };
        let target = session.clone();
        session_row(("open-session", session.entity_id().as_u64()), title, active, status, None, cx)
            .on_click(cx.listener(move |this, _, window, cx| this.activate(target.clone(), window, cx)))
            .into_any_element()
    }

    fn render_stored_row(&self, summary: &SessionSummary, cx: &mut Context<Self>) -> AnyElement {
        let id = SharedString::from(summary.path.display().to_string());
        let target = summary.clone();
        let age = relative_time(summary.modified);
        session_row(id, summary.title.clone().into(), false, Status::Idle, Some(age), cx)
            .on_click(cx.listener(move |this, _, window, cx| this.open_stored(&target, window, cx)))
            .into_any_element()
    }

    fn render_conversation(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let Some(session) = self.active.clone() else {
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_3()
                .text_color(muted)
                .child(div().text_size(px(15.)).child("打开一个项目，交代任务给 agent"))
                .child(
                    Button::new("open-project-empty")
                        .primary()
                        .icon(Icon::new(Lucide::FolderOpen))
                        .label("打开项目…")
                        .on_click(cx.listener(|this, _, window, cx| this.open_project(window, cx))),
                )
                .into_any_element();
        };

        let (empty, loading, project, scroller) = {
            let session = session.read(cx);
            (session.items.is_empty(), session.loading, store::project_name(&session.cwd), session.scroller.clone())
        };
        let timeline = if loading {
            v_flex().flex_1().items_center().justify_center().child(Spinner::new().color(muted)).into_any_element()
        } else if empty {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_1()
                .child(div().text_size(px(18.)).font_weight(FontWeight::MEDIUM).child(project))
                .child(div().text_size(px(13.)).text_color(muted).child("agent 会在这个项目里读代码、改文件、跑命令"))
                .into_any_element()
        } else {
            let render_session = session.clone();
            div()
                .flex_1()
                .min_h_0()
                .child(
                    MessageScroller::new("timeline", scroller, move |index, window, cx| {
                        div().w_full().max_w(px(820.)).mx_auto().px_6().py_2().child(render_item(&render_session, index, window, cx))
                    })
                    .with_jump_button_label("回到最新")
                    .size_full(),
                )
                .into_any_element()
        };

        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(timeline)
            .child(self.render_composer(&session, cx))
            .into_any_element()
    }

    fn render_composer(&self, session: &Entity<Session>, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let border = theme.border;
        let host = cx.global::<PiHost>();
        let models = host.models.clone();
        let probed = host.probed;
        let state = session.read(cx);
        let running = state.is_running();
        let queued: Vec<String> = state.queue.steering.iter().chain(&state.queue.follow_up).cloned().collect();
        let model_label: SharedString = match &state.model {
            Some(model) if !model.name.is_empty() => model.name.clone().into(),
            Some(model) => model.id.clone().into(),
            None if probed => "未配置模型".into(),
            None => "读取模型…".into(),
        };
        let current_model = state.model.as_ref().map(|model| (model.provider.clone(), model.id.clone()));
        let thinking = state.thinking;
        let approval = state.approval;
        let context_percent = state.context_percent;

        let model_session = session.clone();
        let model_menu = Button::new("model-menu")
            .outline()
            .xsmall()
            .label(model_label)
            .disabled(models.is_empty())
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                for model in &models {
                    let checked = current_model.as_ref() == Some(&(model.provider.clone(), model.id.clone()));
                    let label = format!("{} · {}", model.provider, if model.name.is_empty() { &model.id } else { &model.name });
                    let session = model_session.clone();
                    let model = model.clone();
                    menu = menu.item(PopupMenuItem::new(label).checked(checked).on_click(move |_, _, cx| {
                        session.update(cx, |session, cx| session.set_model(model.clone(), cx));
                    }));
                }
                menu.max_h(px(360.)).scrollable(true)
            });

        let thinking_session = session.clone();
        let thinking_menu = Button::new("thinking-menu")
            .outline()
            .xsmall()
            .icon(Icon::new(Lucide::Brain))
            .label(thinking_label(thinking))
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                for level in ThinkingLevel::ALL {
                    let session = thinking_session.clone();
                    menu = menu.item(PopupMenuItem::new(thinking_label(level)).checked(level == thinking).on_click(move |_, _, cx| {
                        session.update(cx, |session, cx| session.set_thinking(level, cx));
                    }));
                }
                menu
            });

        let approval_session = session.clone();
        let approval_menu = Button::new("approval-menu")
            .outline()
            .xsmall()
            .icon(Icon::new(Lucide::ShieldCheck))
            .label(approval.label())
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                for mode in ApprovalMode::ALL {
                    let session = approval_session.clone();
                    menu = menu.item(PopupMenuItem::new(mode.label()).checked(mode == approval).on_click(move |_, _, cx| {
                        session.update(cx, |session, cx| session.set_approval(mode, cx));
                    }));
                }
                menu
            });

        let send = if running {
            Button::new("stop")
                .outline()
                .small()
                .icon(Icon::new(Lucide::Square))
                .tooltip("停止（Esc）")
                .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
        } else {
            Button::new("send")
                .primary()
                .small()
                .icon(Icon::new(Lucide::ArrowUp))
                .tooltip("发送（Enter）")
                .on_click(cx.listener(|this, _, window, cx| this.submit(false, window, cx)))
        };

        v_flex()
            .w_full()
            .max_w(px(820.))
            .mx_auto()
            .px_6()
            .pb_4()
            .pt_2()
            .gap_1()
            .when(!queued.is_empty(), |this| {
                this.children(queued.into_iter().enumerate().map(|(index, text)| {
                    h_flex()
                        .id(("queued", index))
                        .gap_2()
                        .px_3()
                        .py_1()
                        .rounded(px(6.))
                        .bg(color(theme::SUBTLE))
                        .text_size(px(12.))
                        .text_color(muted)
                        .child("排队中")
                        .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(store::first_line(&text)))
                }))
            })
            .child(
                v_flex()
                    .w_full()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(border)
                    .bg(color(theme::CARD))
                    .child(div().px_3().pt_3().child(Textarea::new(&self.composer).appearance(false)))
                    .child(
                        h_flex()
                            .px_2()
                            .py_2()
                            .gap_1()
                            .child(model_menu)
                            .child(thinking_menu)
                            .child(approval_menu)
                            .child(div().flex_1())
                            .when_some(context_percent, |this, percent| {
                                this.child(
                                    div()
                                        .px_2()
                                        .text_size(px(11.5))
                                        .text_color(if percent >= 80. { color(theme::ACCENT) } else { muted })
                                        .child(format!("上下文 {percent:.0}%")),
                                )
                            })
                            .child(send),
                    ),
            )
            .when(running, |this| {
                this.child(div().px_1().text_size(px(11.5)).text_color(muted).child("运行中：Enter 插话引导，Cmd/Ctrl+Enter 排到这轮结束后"))
            })
    }
}

/// A full-width sidebar button with a shortcut hint on the right.
fn sidebar_action(
    id: &'static str,
    glyph: Lucide,
    label: &'static str,
    shortcut: &'static str,
    cx: &Context<Workspace>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let theme = cx.theme();
    h_flex()
        .id(id)
        .h(px(34.))
        .px_2p5()
        .gap_2p5()
        .rounded(px(8.))
        .cursor_pointer()
        .text_size(px(13.5))
        .text_color(theme.sidebar_foreground)
        .hover(|style| style.bg(color(0x26262a)))
        .child(Icon::new(glyph).size_4().text_color(theme.muted_foreground))
        .child(div().flex_1().child(label))
        .child(
            div()
                .px_1()
                .rounded(px(4.))
                .border_1()
                .border_color(theme.border)
                .text_size(px(10.5))
                .text_color(theme.muted_foreground)
                .child(shortcut),
        )
}

fn session_row(
    id: impl Into<gpui_kit::ElementId>,
    title: SharedString,
    active: bool,
    status: Status,
    age: Option<String>,
    cx: &Context<Workspace>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let (marker, trailing): (AnyElement, Option<(String, Hsla)>) = match status {
        Status::Running => (
            Spinner::new().xsmall().color(color(theme::STEEL)).into_any_element(),
            Some(("运行中".to_string(), color(theme::STEEL))),
        ),
        Status::NeedsApproval => (
            div().size(px(8.)).rounded_full().bg(color(theme::ACCENT)).into_any_element(),
            Some(("待审批".to_string(), color(theme::ACCENT))),
        ),
        Status::Idle => (
            div().size(px(5.)).rounded_full().bg(color(0x55555c)).into_any_element(),
            age.map(|age| (age, muted)),
        ),
    };
    h_flex()
        .id(id)
        .w_full()
        .h(px(34.))
        .px_2p5()
        .gap_2p5()
        .rounded(px(8.))
        .cursor_pointer()
        .text_size(px(13.5))
        .when(active, |this| this.bg(theme.sidebar_accent).text_color(theme.sidebar_accent_foreground))
        .when(!active, |this| this.text_color(theme.sidebar_foreground).hover(|style| style.bg(color(0x222225))))
        .child(h_flex().w(px(12.)).flex_shrink_0().justify_center().child(marker))
        .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(title))
        .when_some(trailing, |this, (text, tint)| {
            this.child(div().flex_shrink_0().text_size(px(11.5)).text_color(tint).child(text))
        })
}

fn relative_time(time: SystemTime) -> String {
    let seconds = SystemTime::now().duration_since(time).map(|age| age.as_secs()).unwrap_or(0);
    match seconds {
        0..60 => "刚刚".to_string(),
        60..3600 => format!("{} 分钟前", seconds / 60),
        3600..86400 => format!("{} 小时前", seconds / 3600),
        86400..604800 => format!("{} 天前", seconds / 86400),
        _ => format!("{} 周前", seconds / 604800),
    }
}

fn thinking_label(level: ThinkingLevel) -> &'static str {
    match level {
        ThinkingLevel::Off => "不思考",
        ThinkingLevel::Minimal => "思考 最少",
        ThinkingLevel::Low => "思考 低",
        ThinkingLevel::Medium => "思考 中",
        ThinkingLevel::High => "思考 高",
        ThinkingLevel::Xhigh => "思考 很高",
        ThinkingLevel::Max => "思考 最高",
    }
}

fn join_drafts(restored: &str, current: &str) -> String {
    if current.trim().is_empty() { restored.to_string() } else { format!("{restored}\n\n{current}") }
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &gpui_kit::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &NewSession, window, cx| this.new_session(window, cx)))
            .on_action(cx.listener(|this, _: &OpenProject, window, cx| this.open_project(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleReview, _, cx| {
                this.show_review = !this.show_review;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &StopRun, _, cx| {
                if this.active.as_ref().is_some_and(|session| session.read(cx).is_running()) {
                    this.stop(cx);
                } else {
                    cx.propagate();
                }
            }))
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .font_family(cx.theme().font_family.clone())
            .child(self.render_title_bar(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(self.render_sidebar(cx))
                    .child(self.render_conversation(cx))
                    .when(self.show_review && self.active.is_some(), |this| {
                        this.child(
                            div()
                                .w(px(REVIEW_WIDTH))
                                .flex_shrink_0()
                                .h_full()
                                .border_l_1()
                                .border_color(cx.theme().border)
                                .child(self.review.clone()),
                        )
                    }),
            )
    }
}
