//! App-level orchestration only. Networking, signing and swapping live in
//! peregrine_update. The window never quits until its helper acknowledges.
use super::*;
use crate::widgets::{plain_button, switch};
use gpui_kit::{
    TestSupportExt as _,
    component::{
        button::{Button, ButtonVariants as _},
        dialog::DialogEntrance,
    },
};
use peregrine_update::{Config, Offer, Prepared, Progress, Source};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

const CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

const UPDATE_DIALOG_CONTEXT: &str = "PeregrineUpdateDialog";
actions!(peregrine, [UpdateNext, UpdatePrevious]);

pub(super) fn key_bindings() -> [KeyBinding; 2] {
    [
        KeyBinding::new("tab", UpdateNext, Some(UPDATE_DIALOG_CONTEXT)),
        KeyBinding::new("shift-tab", UpdatePrevious, Some(UPDATE_DIALOG_CONTEXT)),
    ]
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    Check,
    Current,
    Available,
    Download,
    Ready,
    Install,
    Failed,
    Updated,
}

pub(super) struct Updates {
    config: Option<Config>,
    cache: PathBuf,
    version: String,
    phase: Phase,
    offer: Option<Offer>,
    payload_source: Option<Source>,
    prepared: Option<Prepared>,
    progress: Option<Progress>,
    auto_download: bool,
    install_requested: bool,
    install_cycle: u64,
    error: Option<String>,
    failed: Option<peregrine_update::Outcome>,
}

impl Updates {
    pub(super) fn new(on_disk: bool) -> Self {
        let cache = peregrine_update::cache_dir(&crate::host::data_dir());
        let version = if on_disk {
            peregrine_update::installed_version()
        } else {
            None
        }
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").into());
        let configured = || {
            #[cfg(feature = "ui-test")]
            if let Ok(primary) = std::env::var("PEREGRINE_QA_UPDATE_GITHUB") {
                return Config::fixture(
                    &primary,
                    &std::env::var("PEREGRINE_QA_UPDATE_SERVER").unwrap_or_default(),
                    &std::env::var("PEREGRINE_QA_UPDATE_KEY").unwrap_or_default(),
                    &version,
                );
            }
            Config::production(&version)
        };
        let (config, error) = if on_disk {
            match configured() {
                Ok(config) => (config, None),
                Err(e) => (None, Some(e)),
            }
        } else {
            (None, None)
        };
        let (config, error) = if let Some(config) = config {
            match peregrine_update::available() {
                Ok(()) => (Some(config), error),
                Err(e) => (None, Some(e)),
            }
        } else {
            (None, error)
        };
        let auto_download = !on_disk || !cache.join("manual-download").is_file();
        let failed: Option<peregrine_update::Outcome> = on_disk
            .then(|| {
                let latest =
                    peregrine_update::take_outcome(&cache).filter(|outcome| !outcome.installed);
                latest.or_else(|| {
                    std::fs::read(cache.join("failed.json"))
                        .ok()
                        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                })
            })
            .flatten();
        let error = failed
            .as_ref()
            .map(|outcome| outcome.message.clone())
            .or(error);
        Self {
            config,
            cache,
            version,
            phase: if on_disk && peregrine_update::arguments().0.is_some() {
                Phase::Updated
            } else {
                Phase::Idle
            },
            offer: None,
            payload_source: None,
            prepared: None,
            progress: None,
            auto_download,
            install_requested: false,
            install_cycle: 0,
            error,
            failed,
        }
    }

    fn working(&self) -> bool {
        matches!(
            self.phase,
            Phase::Check | Phase::Download | Phase::Install | Phase::Updated
        )
    }
}

/// Keep meaningful phase changes even for a small, fast download. Only
/// samples within the same download are coalesced.
#[derive(Default)]
struct Transfer {
    events: VecDeque<Progress>,
    result: Option<Result<(Prepared, Source), String>>,
}
impl Transfer {
    fn report(&mut self, progress: Progress) {
        if matches!(progress, Progress::Downloading { .. })
            && matches!(self.events.back(), Some(Progress::Downloading { .. }))
        {
            self.events.pop_back();
        }
        self.events.push_back(progress);
    }
}

#[derive(Serialize, Deserialize)]
struct DraftTab {
    cwd: PathBuf,
    agent: String,
    #[serde(default)]
    mode: Option<agent_core::PermissionMode>,
    record: Option<agent_core::ConversationMeta>,
    resume: Option<agent_core::NativeResume>,
    title: String,
    draft: String,
}
#[derive(Serialize, Deserialize)]
struct Layout {
    panes: Vec<(usize, Vec<DraftTab>)>,
    shares: Vec<f32>,
    focused: usize,
    #[serde(default)]
    surface: Surface,
    #[serde(default = "shown")]
    sidebar_open: bool,
    #[serde(default)]
    review_open: bool,
    #[serde(default)]
    terminal: bool,
}

fn shown() -> bool {
    true
}

#[derive(Default, Serialize, Deserialize)]
enum Surface {
    #[default]
    Chat,
    Overview,
    Automation,
    Settings(SettingsTab),
}

impl Workspace {
    pub(super) fn start_update_timer(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.updates.phase == Phase::Updated {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(8)).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if this.updates.phase == Phase::Updated {
                        this.updates.phase = Phase::Idle;
                        this.check_update(false, window, cx);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        if self.updates.config.is_none() {
            return;
        }
        #[cfg(feature = "ui-test")]
        self.start_update_fixture_driver(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(2))
                .await;
            loop {
                if this
                    .update_in(cx, |this, window, cx| {
                        if !matches!(this.updates.phase, Phase::Available | Phase::Ready) {
                            this.check_update(false, window, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
                cx.background_executor().timer(CHECK_INTERVAL).await;
            }
        })
        .detach();
    }

    #[cfg(feature = "ui-test")]
    fn start_update_fixture_driver(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !self
            .updates
            .config
            .as_ref()
            .is_some_and(Config::fixture_mode)
            || std::env::var_os("PEREGRINE_QA_UPDATE_RUN").is_none()
        {
            return;
        }
        let cache = self.updates.cache.clone();
        let marker = "peregrine-update-draft-sentinel";
        let snapshot_restored = self
            .panes
            .iter()
            .flat_map(|pane| pane.read(cx).tabs.iter())
            .any(|chat| chat.read(cx).draft.text() == marker);
        let _ = std::fs::create_dir_all(&cache);
        use std::io::Write as _;
        if let Ok(mut log) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(cache.join("qa-events.log"))
        {
            let _ = writeln!(
                log,
                "start version={} draft_restored={} recovery_message={}",
                self.updates.version,
                snapshot_restored,
                self.updates
                    .error
                    .as_deref()
                    .is_some_and(|s| s.contains("已恢复旧版"))
            );
        }
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(150))
                    .await;
                if this
                    .update_in(cx, |this, window, cx| {
                        let trigger = cache.join("qa-restart");
                        if !matches!(this.updates.phase, Phase::Available | Phase::Ready)
                            || std::fs::remove_file(trigger).is_err()
                        {
                            return;
                        }
                        if let Some(pane) = this.panes.get(this.focused) {
                            pane.update(cx, |pane, cx| pane.restore_draft(marker, window, cx));
                        }
                        this.request_update(window, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn check_update(&mut self, manual: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.updates.working() {
            return;
        }
        let Some(config) = self.updates.config.clone() else {
            return;
        };
        self.updates.phase = Phase::Check;
        self.updates.prepared = None;
        self.updates.progress = None;
        self.updates.payload_source = None;
        self.updates.offer = None;
        self.updates.error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = cx.background_spawn(async move { config.check() }).await;
            this.update_in(cx, |this, window, cx| {
                match outcome {
                    Ok(Some(offer)) => {
                        let failed = this
                            .updates
                            .failed
                            .as_ref()
                            .filter(|failed| failed.version == offer.version.to_string());
                        this.updates.offer = Some(offer);
                        this.updates.phase = Phase::Available;
                        if !manual && let Some(failed) = failed {
                            this.updates.phase = Phase::Failed;
                            this.updates.error = Some(failed.message.clone());
                        } else if this.updates.auto_download || manual {
                            this.download_update(false, window, cx);
                        }
                    }
                    Ok(None) => this.updates.phase = Phase::Current,
                    Err(e) => {
                        this.updates.phase = Phase::Failed;
                        this.updates.error = Some(e);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn request_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.updates.phase {
            Phase::Ready => {
                self.updates.install_requested = true;
                self.updates.error = None;
                self.follow_install(window, cx);
            }
            Phase::Available | Phase::Download | Phase::Failed => {
                self.download_update(true, window, cx)
            }
            _ => {}
        }
    }

    fn download_update(&mut self, install: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.updates.phase == Phase::Download {
            self.updates.install_requested |= install;
            cx.notify();
            return;
        }
        let (Some(config), Some(offer)) = (self.updates.config.clone(), self.updates.offer.clone())
        else {
            return;
        };
        self.updates.phase = Phase::Download;
        self.updates.install_requested = install;
        self.updates.progress = None;
        self.updates.error = None;
        let cache = self.updates.cache.clone();
        let transfer = Arc::new(Mutex::new(Transfer::default()));
        let writer = transfer.clone();
        cx.background_spawn(async move {
            let report = |progress| writer.lock().expect("update progress").report(progress);
            let outcome = (|| {
                let package = config.download_with_progress(&offer, &cache, &report)?;
                let source = package.source;
                peregrine_update::prepare_with_progress(&config, &offer, &package, &cache, &report)
                    .map(|prepared| (prepared, source))
            })();
            writer.lock().expect("update progress").result = Some(outcome);
        })
        .detach();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let (progress, outcome) = {
                    let mut transfer = transfer.lock().expect("update progress");
                    let event = transfer.events.pop_front();
                    let result = event.is_none().then(|| transfer.result.take()).flatten();
                    (event, result)
                };
                let finished = outcome.is_some();
                if this
                    .update_in(cx, |this, window, cx| {
                        if let Some(progress) = progress {
                            this.updates.progress = Some(progress);
                            cx.notify();
                        }
                        let Some(outcome) = outcome else {
                            return;
                        };
                        this.updates.progress = None;
                        match outcome {
                            Ok((prepared, source)) => {
                                this.updates.phase = Phase::Ready;
                                this.updates.payload_source = Some(source);
                                this.updates.prepared = Some(prepared);
                                if this.updates.install_requested {
                                    this.follow_install(window, cx);
                                }
                            }
                            Err(e) => {
                                this.updates.phase = Phase::Failed;
                                this.updates.install_requested = false;
                                this.updates.error = Some(e);
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                    || finished
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn update_busy(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        window.has_active_dialog(cx)
            || self.automation.busy()
            || self.open_sessions.iter().any(|entity| {
                let chat = entity.read(cx);
                chat.is_running()
                    || chat.occupies_slot()
                    || chat.scheduled_text().is_some()
                    || chat.follow_ups().next().is_some()
            })
    }

    fn follow_install(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.updates.install_requested || self.updates.phase != Phase::Ready {
            return;
        }
        if !self.automation.owns_data() {
            self.set_install_error(
                "另一个 Peregrine 窗口正在使用这份工作区，关闭它后再更新。".into(),
                cx,
            );
            return;
        }
        if self.updates.prepared.is_none() {
            self.set_install_error("安装包没有准备好，请重试。".into(), cx);
            return;
        }
        if !self.update_busy(window, cx) {
            self.updates.phase = Phase::Install;
        }
        self.updates.install_cycle = self.updates.install_cycle.wrapping_add(1);
        let cycle = self.updates.install_cycle;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                // Allow the original workspace (and the installing state) to
                // paint before the bounded handover handshake.
                cx.background_executor()
                    .timer(Duration::from_millis(240))
                    .await;
                let again = this
                    .update_in(cx, |this, window, cx| {
                        if this.updates.install_cycle != cycle
                            || !this.updates.install_requested
                            || !matches!(this.updates.phase, Phase::Ready | Phase::Install)
                        {
                            return false;
                        }
                        if this.update_busy(window, cx) {
                            if this.updates.phase != Phase::Ready {
                                this.updates.phase = Phase::Ready;
                                cx.notify();
                            }
                            return true;
                        }
                        if this.updates.phase == Phase::Ready {
                            this.updates.phase = Phase::Install;
                            cx.notify();
                            return true;
                        }
                        this.install_update(window, cx);
                        false
                    })
                    .unwrap_or(false);
                if !again {
                    break;
                }
            }
        })
        .detach();
    }

    fn set_install_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.updates.install_requested = false;
        self.updates.phase = if self.updates.prepared.is_some() {
            Phase::Ready
        } else {
            Phase::Failed
        };
        self.updates.error = Some(error);
        cx.notify();
    }

    fn install_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = self.save_update_workspace(cx) {
            self.set_install_error(format!("工作现场保存失败，没有重启：{error}"), cx);
            return;
        }
        let Some(prepared) = self.updates.prepared.take() else {
            self.set_install_error("安装包没有准备好，请重试。".into(), cx);
            return;
        };
        self.updates.error = None;
        // Synchronous once we've committed to quitting: no new work can
        // start between the snapshot and handing off to the installer.
        match prepared.launch() {
            Ok(()) => cx.quit(),
            Err(e) => {
                let _ = std::fs::remove_file(self.updates.cache.join("resume.json"));
                self.set_install_error(e, cx);
                window.push_notification("无法启动更新助手，当前版本不变", cx);
            }
        }
    }

    fn save_update_workspace(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        for pane in &self.panes {
            pane.update(cx, |pane, cx| pane.save_draft(cx));
        }
        let panes = self
            .panes
            .iter()
            .map(|pane| {
                let pane = pane.read(cx);
                let tabs = pane
                    .tabs
                    .iter()
                    .map(|chat| {
                        let chat = chat.read(cx);
                        let summary = chat.summary();
                        let (draft, _) = crate::attachments::prepare(
                            chat.draft.text(),
                            &chat.draft_attachments,
                        )?;
                        Ok(DraftTab {
                            cwd: chat.cwd.clone(),
                            agent: chat.agent.descriptor().id.to_string(),
                            mode: Some(chat.mode()),
                            draft,
                            title: chat.title().to_string(),
                            record: summary.as_ref().and_then(|s| s.record.clone()),
                            resume: summary.and_then(|s| s.resume),
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                Ok((pane.active, tabs))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let snapshot = Layout {
            panes,
            shares: self.pane_shares.clone(),
            focused: self.focused,
            surface: if let Some(tab) = self.settings {
                Surface::Settings(tab)
            } else if self.automation.opened.is_some() {
                Surface::Automation
            } else if self.overview.is_open() {
                Surface::Overview
            } else {
                Surface::Chat
            },
            sidebar_open: self.sidebar_open,
            review_open: self.review_open,
            terminal: self.review_tab == ReviewTab::Terminal,
        };
        let cache = &self.updates.cache;
        std::fs::create_dir_all(cache).map_err(|e| e.to_string())?;
        let mut file = tempfile::NamedTempFile::new_in(cache).map_err(|e| e.to_string())?;
        serde_json::to_writer(&mut file, &snapshot).map_err(|e| e.to_string())?;
        file.as_file().sync_all().map_err(|e| e.to_string())?;
        file.persist(cache.join("resume.json"))
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub(super) fn restore_update_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.updates.cache.join("resume.json");
        let Ok(bytes) = std::fs::read(&path) else {
            return;
        };
        let Ok(mut layout) = serde_json::from_slice::<Layout>(&bytes) else {
            window.push_notification("找到了更新前的工作现场，但没能读取；原会话没有被删除", cx);
            return;
        };
        layout.panes.retain(|(_, tabs)| !tabs.is_empty());
        if layout.panes.is_empty() || layout.panes.len() > MAX_PANES {
            return;
        }
        self.panes.clear();
        self.open_sessions.clear();
        self.session_subscriptions.clear();
        self.initial_session = None;
        for (active, tabs) in layout.panes {
            let mut sessions = tabs
                .into_iter()
                .map(|tab| {
                    let agent = AgentKind::from_id(&tab.agent).unwrap_or(AgentKind::Pi);
                    let summary = tab.record.map(SessionSummary::from_record).or_else(|| {
                        tab.resume.map(|resume| {
                            SessionSummary::legacy(
                                tab.cwd.clone(),
                                tab.title,
                                SystemTime::now(),
                                resume,
                            )
                        })
                    });
                    cx.new(|cx| {
                        let mut chat = match summary {
                            Some(summary)
                                if summary
                                    .record
                                    .as_ref()
                                    .is_some_and(|record| record.is_room()) =>
                            {
                                Session::open_room(&summary, agent, cx)
                            }
                            Some(summary) => {
                                let project = summary
                                    .record
                                    .as_ref()
                                    .map_or(summary.cwd.as_path(), |record| {
                                        record.project.as_path()
                                    });
                                Session::open(
                                    &summary,
                                    agent,
                                    self.extra_dirs_for(project, &summary.cwd),
                                    cx,
                                )
                            }
                            None => {
                                let dirs = self.extra_dirs(&tab.cwd);
                                let mut chat =
                                    Session::restored_update_draft(tab.cwd, agent, tab.mode, cx);
                                chat.extra_dirs = dirs;
                                chat
                            }
                        };
                        let (text, files) = crate::attachments::restore(&tab.draft);
                        chat.draft =
                            crate::mention::restore_references(text.into(), &chat.cwd, &[]);
                        chat.draft_attachments = files;
                        chat
                    })
                })
                .collect::<Vec<_>>()
                .into_iter();
            let Some(first) = sessions.next() else {
                continue;
            };
            let pane = self.make_pane(first, window, cx);
            for (offset, chat) in sessions.enumerate() {
                self.track(&chat, window, cx);
                pane.update(cx, |pane, cx| pane.insert_tab(offset + 1, chat, window, cx));
            }
            pane.update(cx, |pane, cx| {
                pane.activate(active.min(pane.tabs.len() - 1), window, cx)
            });
            self.panes.push(pane);
        }
        self.focused = layout.focused.min(self.panes.len() - 1);
        self.pane_shares = if layout.shares.len() == self.panes.len()
            && layout.shares.iter().all(|s| s.is_finite() && *s > 0.)
        {
            layout.shares
        } else {
            vec![1. / self.panes.len() as f32; self.panes.len()]
        };
        self.sidebar_open = layout.sidebar_open;
        self.review_open = layout.review_open;
        self.review_tab = if layout.terminal {
            ReviewTab::Terminal
        } else {
            ReviewTab::Changes
        };
        match layout.surface {
            Surface::Chat => {}
            Surface::Overview => self.show_overview(window, cx),
            Surface::Automation => self.show_automation(window, cx),
            Surface::Settings(tab) => self.show_settings(tab, window, cx),
        }
        // On successful handover the helper clears this after the readiness
        // signal; until then a failed launch must still be able to roll back.
        if peregrine_update::arguments().0.is_none() {
            let _ = std::fs::remove_file(path);
        }
    }

    fn toggle_update_download(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cache = &self.updates.cache;
        let mark = cache.join("manual-download");
        let current = self.updates.auto_download;
        let result = if current {
            std::fs::create_dir_all(cache).and_then(|_| std::fs::write(&mark, b"manual\n"))
        } else {
            std::fs::remove_file(&mark).or_else(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    Ok(())
                } else {
                    Err(err)
                }
            })
        };
        if let Err(error) = result {
            window.push_notification(format!("无法保存更新设置：{error}"), cx);
            return;
        }
        self.updates.auto_download = !current;
        if !current && self.updates.phase == Phase::Available {
            self.download_update(false, window, cx);
        }
        cx.notify();
    }

    pub(super) fn update_entry_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.settings.is_none() && self.automation.opened.is_none() && self.crew.opened.is_none() && !self.overview.is_open() {
            return None;
        }
        Some(
            div()
                .absolute()
                .top(px(9.))
                .right(px(if cfg!(windows) { 148. } else { 18. }))
                .child(self.render_update_pill(cx.entity().downgrade())?)
                .into_any_element(),
        )
    }

    pub(crate) fn render_update_pill(&self, owner: WeakEntity<Self>) -> Option<AnyElement> {
        let state = &self.updates;
        if state.offer.is_none() && state.phase != Phase::Updated {
            return None;
        }
        let label = state.pill_label();
        let active = matches!(state.phase, Phase::Download | Phase::Install)
            || state.phase == Phase::Ready && state.install_requested;
        let done = state.phase == Phase::Updated;
        let error = state.error.is_some();
        let ink = if done {
            theme::GREEN
        } else if error {
            theme::RED
        } else {
            theme::ACCENT_TEXT
        };
        let color = color(ink);
        let status_label = label.clone();
        let entry = h_flex()
            .id("update-entry")
            .test_support()
            .h(px(28.))
            .px(px(11.))
            .gap(px(6.))
            .rounded(px(14.))
            .border_1()
            .border_color(alpha(ink, 0.28))
            .bg(alpha(ink, 0.12))
            .text_color(color)
            .text_size(px(12.5))
            .whitespace_nowrap()
            .child(
                Icon::new(if done {
                    Lucide::Check
                } else if error {
                    Lucide::Info
                } else {
                    Lucide::ArrowUp
                })
                .size(px(13.)),
            )
            .child(label.clone())
            .when(
                !matches!(state.phase, Phase::Install | Phase::Updated),
                |pill| {
                    pill.role(Role::Button)
                        .aria_label(label)
                        .tab_index(0)
                        .cursor_pointer()
                        .hover(|style| style.bg(alpha(ink, 0.20)))
                        .focus_visible(|style| style.border_color(color))
                        .on_click(move |_, window, cx| {
                            let _ =
                                owner.update(cx, |this, cx| this.show_update_dialog(window, cx));
                        })
                },
            )
            .when(
                matches!(state.phase, Phase::Install | Phase::Updated),
                |pill| pill.role(Role::Label).aria_label(status_label),
            )
            .when(active, |pill| pill.border_color(alpha(ink, 0.45)));
        Some(entry.into_any_element())
    }

    fn show_update_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let Some(offer) = self.updates.offer.clone() else {
            return;
        };
        let groups = grouped_notes(&offer.releases);
        let release_count = offer.releases.len();
        let current = self.updates.version.clone();
        let target = offer.version.clone();
        let error = self.updates.error.clone();
        let waiting = self.updates.install_requested;
        let stage = self.updates.pill_label();
        let owner = cx.entity().downgrade();
        let panel = cx.focus_handle();
        let later = cx.focus_handle();
        let update = cx.focus_handle();
        let body_focus = panel.clone();
        let scroll = ScrollHandle::new();
        let action = Rc::new(move |window: &mut Window, cx: &mut App| {
            window.close_dialog(cx);
            let version = target.clone();
            let owner = owner.clone();
            window.defer(cx, move |window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    if this
                        .updates
                        .offer
                        .as_ref()
                        .is_none_or(|offer| offer.version != version)
                    {
                        return;
                    }
                    if waiting {
                        if !matches!(this.updates.phase, Phase::Install | Phase::Updated) {
                            this.updates.install_requested = false;
                            cx.notify();
                        }
                    } else {
                        this.request_update(window, cx);
                    }
                });
            });
        });
        window.open_dialog(cx, move |dialog, window, _| {
            let enter_later = later.clone();
            let enter_update = update.clone();
            let confirm_key = action.clone();
            let confirm_click = action.clone();
            let forward = update_nav(later.clone(), update.clone());
            let backward = update_nav(update.clone(), later.clone());
            let heading = h_flex()
                .gap(px(8.))
                .text_size(px(17.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(
                    Icon::new(Lucide::ArrowUp)
                        .size(px(17.))
                        .text_color(color(theme::ACCENT_TEXT)),
                )
                .child(format!("更新到 {}", offer.version));
            let note_rows = groups.iter().map(render_note_group);
            dialog
                .centered()
                .width((window.viewport_size().width - px(40.)).min(px(560.)))
                .entrance(DialogEntrance::Fade)
                .close_button(false)
                .rounded(px(16.))
                .p(px(20.))
                .bg(color(theme::DIALOG))
                .on_ok(move |_, window, cx| {
                    if enter_update.is_focused(window) {
                        confirm_key(window, cx);
                    } else if enter_later.is_focused(window) {
                        window.close_dialog(cx);
                    }
                    false
                })
                .child(
                    v_flex()
                        .id("update-dialog")
                        .test_support()
                        .key_context(UPDATE_DIALOG_CONTEXT)
                        .on_action(move |_: &UpdateNext, window, cx| forward(window, cx))
                        .on_action(move |_: &UpdatePrevious, window, cx| backward(window, cx))
                        .track_focus(&body_focus)
                        .min_w_0()
                        .gap(px(12.))
                        .child(heading)
                        .child(
                            h_flex()
                                .justify_between()
                                .flex_wrap()
                                .gap(px(6.))
                                .child(quiet(format!(
                                    "当前版本 {current} · 此后 {release_count} 个版本的变化"
                                )))
                                .child(quiet(format!(
                                    "{:.1} MB",
                                    offer.asset.size as f64 / (1024. * 1024.)
                                ))),
                        )
                        .children(
                            waiting.then(|| quiet(format!("{stage}。下载或任务结束后会继续。"))),
                        )
                        .children(
                            error
                                .clone()
                                .map(|e| div().text_sm().text_color(color(theme::RED)).child(e)),
                        )
                        .child(
                            v_flex()
                                .id("update-release-scroll")
                                .test_support()
                                .track_scroll(&scroll)
                                .min_w_0()
                                .max_h(
                                    (window.viewport_size().height - px(228.))
                                        .clamp(px(120.), px(430.)),
                                )
                                .overflow_y_scroll()
                                .gap(px(1.))
                                .rounded(px(10.))
                                .border_1()
                                .border_color(color(theme::LINE))
                                .children(note_rows)
                                .when(groups.is_empty(), |list| {
                                    list.child(quiet("这些版本没有附更新说明。".into()).p(px(14.)))
                                }),
                        )
                        .child(
                            h_flex()
                                .gap(px(8.))
                                .justify_end()
                                .child(
                                    update_dialog_button("update-later")
                                        .outline()
                                        .track_focus(&later)
                                        .label("稍后")
                                        .on_click(|_, window, cx| window.close_dialog(cx)),
                                )
                                .child(
                                    update_dialog_button("update-confirm")
                                        .primary()
                                        .track_focus(&update)
                                        .label(if waiting { "取消等待" } else { "更新" })
                                        .on_click(move |_, window, cx| confirm_click(window, cx)),
                                ),
                        ),
                )
        });
        window.focus(&panel, cx);
    }

    pub(super) fn render_about_update(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.updates;
        let version = state.version.clone();
        let phase = state.phase;
        let configured = state.config.is_some();
        let failure = state.error.clone();
        let auto = state.auto_download;
        let caption = quiet;
        let status = match phase {
            Phase::Idle if !configured => "此安装未配置应用内更新".to_owned(),
            Phase::Idle => "可以手动检查更新".to_owned(),
            Phase::Current => "已是最新版本".to_owned(),
            _ => state.pill_label(),
        };
        let action = (state.offer.is_some() && phase != Phase::Install).then(|| {
            keyboard_button(
                plain_button("update-details", "查看更新说明"),
                "查看更新说明",
            )
            .test_support()
            .on_click(cx.listener(|this, _, window, cx| this.show_update_dialog(window, cx)))
        });
        let check = (configured && !state.working() && phase != Phase::Ready).then(|| {
            keyboard_button(plain_button("update-check", "检查更新"), "检查更新")
                .test_support()
                .on_click(cx.listener(|this, _, window, cx| this.check_update(true, window, cx)))
        });
        let description = state.offer.as_ref().map(|offer| {
            caption(format!(
                "版本来自 {}{}",
                offer.source,
                state
                    .payload_source
                    .map_or_else(String::new, |source| format!(" · 下载来自 {source}"))
            ))
        });
        v_flex()
            .id("update-about")
            .test_support()
            .gap(px(14.))
            .min_w_0()
            .child(
                div()
                    .text_size(px(22.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("关于 Peregrine"),
            )
            .child(caption(format!("当前版本 {version}")))
            .child(
                v_flex()
                    .gap(px(10.))
                    .p(px(16.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(color(theme::LINE))
                    .bg(color(theme::RAISED))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(status),
                    )
                    .children(failure.map(|text| {
                        div()
                            .text_sm()
                            .text_color(color(theme::ACCENT_TEXT))
                            .child(text)
                    }))
                    .children(description)
                    .child(h_flex().gap(px(8.)).children(check).children(action)),
            )
            .when(configured, |page| {
                page.child(
                    h_flex()
                        .gap(px(12.))
                        .p(px(14.))
                        .justify_between()
                        .child(
                            v_flex()
                                .gap(px(4.))
                                .child(div().text_sm().child("自动下载更新"))
                                .child(caption(
                                    "优先 GitHub，失败后使用备用服务器。不会自动重启。".into(),
                                )),
                        )
                        .child(
                            div()
                                .id("update-auto")
                                .test_support()
                                .role(Role::Switch)
                                .aria_label("自动下载更新")
                                .tab_index(0)
                                .focus_visible(|style| style.bg(color(theme::MENU_HOVER)))
                                .cursor_pointer()
                                .child(switch(auto))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_update_download(window, cx)
                                })),
                        ),
                )
            })
            .into_any_element()
    }
}

impl Updates {
    fn pill_label(&self) -> String {
        if self.error.is_some() && matches!(self.phase, Phase::Ready | Phase::Failed) {
            return "更新失败".into();
        }
        match self.phase {
            Phase::Check => "正在检查更新…",
            Phase::Download => match self.progress {
                Some(Progress::Connecting(Source::Server)) => "正在切换备用源…",
                Some(Progress::Downloading { received, total }) => {
                    return format!("正在下载 {}%", received.saturating_mul(100) / total.max(1));
                }
                Some(Progress::Verifying) => "正在校验文件…",
                Some(Progress::Unpacking) => "正在解压…",
                Some(Progress::CheckingApplication) if cfg!(target_os = "macos") => {
                    "正在验证应用签名…"
                }
                Some(Progress::CheckingApplication) => "正在检查安装包…",
                _ => "正在下载…",
            },
            Phase::Ready if self.install_requested => "等待更新",
            Phase::Install => "正在安装并重启…",
            Phase::Failed => "更新失败",
            Phase::Updated => return format!("已更新到 {}", self.version),
            _ => "有更新",
        }
        .into()
    }
}

fn update_nav(first: FocusHandle, second: FocusHandle) -> impl Fn(&mut Window, &mut App) {
    move |window, cx| {
        let target = if first.is_focused(window) {
            &second
        } else {
            &first
        };
        window.focus(target, cx);
    }
}

fn quiet(text: String) -> gpui_kit::Div {
    div()
        .text_sm()
        .text_color(color(theme::MUTED))
        .min_w_0()
        .child(text)
}

fn update_dialog_button(id: &'static str) -> Button {
    Button::new(id)
        .h(px(32.))
        .px(px(14.))
        .rounded(px(8.))
        .text_size(px(13.5))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum NoteKind {
    Features,
    Improvements,
    Performance,
    Fixes,
    Security,
    Providers,
    Changes,
    Documentation,
}

impl NoteKind {
    fn from_heading(heading: &str) -> Self {
        let heading = heading
            .trim_matches(|c: char| matches!(c, '#' | ':' | '：') || c.is_whitespace())
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();
        match heading.as_str() {
            "features" | "feature" | "new features" | "added" | "新增" | "新功能" | "新增功能" => {
                Self::Features
            }
            "improvements" | "improvement" | "enhancements" | "改进" | "优化" | "体验改进"
            | "功能改进" => Self::Improvements,
            "performance improvements" | "performance" | "性能" | "性能改进" | "性能优化" => {
                Self::Performance
            }
            "bug fixes" | "bugfixes" | "fixes" | "fixed" | "修复" | "问题修复" | "错误修复" => {
                Self::Fixes
            }
            "security" | "安全" | "安全更新" | "安全修复" => Self::Security,
            "provider changes" | "providers" | "供应商变更" | "服务商变更" | "提供商变更" => {
                Self::Providers
            }
            "documentation" | "docs" | "文档" | "文档更新" => Self::Documentation,
            _ => Self::Changes,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Features => "features",
            Self::Improvements => "improvements",
            Self::Performance => "performance",
            Self::Fixes => "fixes",
            Self::Security => "security",
            Self::Providers => "providers",
            Self::Changes => "changes",
            Self::Documentation => "documentation",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Features => "新功能",
            Self::Improvements => "改进",
            Self::Performance => "性能优化",
            Self::Fixes => "问题修复",
            Self::Security => "安全",
            Self::Providers => "供应商变更",
            Self::Changes => "其他变更",
            Self::Documentation => "文档",
        }
    }
}

#[derive(Debug)]
struct NoteItem {
    text: String,
    version: String,
}

#[derive(Debug)]
struct NoteGroup {
    kind: NoteKind,
    items: Vec<NoteItem>,
}

/// Fixed sections, newest first within each. Identical items in a section
/// keep their newest attribution, even when present in multiple releases.
fn grouped_notes(releases: &[peregrine_update::ReleaseNote]) -> Vec<NoteGroup> {
    use std::collections::BTreeMap;
    let mut ordered: Vec<_> = releases.iter().collect();
    ordered.sort_by(|a, b| b.version.cmp(&a.version));
    let mut groups = BTreeMap::<NoteKind, (Vec<NoteItem>, HashSet<String>)>::new();
    for release in ordered {
        let version = format!("v{}", release.version);
        let mut kind = NoteKind::Changes;
        let mut leading_bullet = false;
        let mut paragraph = String::new();
        let mut flush = |kind: NoteKind, text: &mut String| {
            if text.is_empty() {
                return;
            }
            let text = std::mem::take(text);
            let (items, seen) = groups.entry(kind).or_default();
            if seen.insert(text.clone()) {
                items.push(NoteItem {
                    text,
                    version: version.clone(),
                });
            }
        };
        for raw in release.notes.lines() {
            let line = raw.trim();
            if line.is_empty() {
                flush(kind, &mut paragraph);
                leading_bullet = false;
                continue;
            }
            let heading = line.trim_start_matches('#');
            let hashes = line.len() - heading.len();
            if (1..=6).contains(&hashes) && heading.starts_with(char::is_whitespace) {
                flush(kind, &mut paragraph);
                kind = NoteKind::from_heading(heading);
                leading_bullet = false;
                continue;
            }
            if let Some(bullet) = line
                .strip_prefix("- ")
                .or_else(|| line.strip_prefix("* "))
                .or_else(|| line.strip_prefix("+ "))
            {
                flush(kind, &mut paragraph);
                paragraph.push_str(bullet.trim());
                leading_bullet = true;
                continue;
            }
            if leading_bullet && raw.len() - raw.trim_start().len() >= 2 {
                if !paragraph.is_empty() {
                    paragraph.push(' ');
                }
                paragraph.push_str(line);
            } else {
                flush(kind, &mut paragraph);
                paragraph.push_str(line);
                leading_bullet = false;
            }
        }
        flush(kind, &mut paragraph);
    }
    groups
        .into_iter()
        .map(|(kind, (items, _))| NoteGroup { kind, items })
        .collect()
}

fn render_note_group(group: &NoteGroup) -> AnyElement {
    let kind = group.kind;
    let rows =
        group.items.iter().enumerate().map(|(index, item)| {
            let mut text = item.text.clone();
            text.push_str("  ");
            let version_start = text.len();
            text.push_str(&item.version);
            let end = text.len();
            h_flex()
                .id(SharedString::from(format!(
                    "update-note-{}-{index}",
                    kind.key()
                )))
                .test_support()
                .min_w_0()
                .items_start()
                .gap(px(6.))
                .text_size(px(13.))
                .line_height(relative(1.55))
                .role(Role::ListItem)
                .aria_label(text.clone())
                .child(div().flex_none().text_color(color(theme::MUTED)).child("•"))
                .child(div().min_w_0().flex_1().child(
                    gpui_kit::StyledText::new(text).with_highlights([(
                        version_start..end,
                        gpui_kit::HighlightStyle {
                            color: Some(color(theme::MUTED)),
                            ..Default::default()
                        },
                    )]),
                ))
        });
    v_flex()
        .id(SharedString::from(format!(
            "update-note-group-{}",
            kind.key()
        )))
        .test_support()
        .min_w_0()
        .gap(px(6.))
        .px(px(13.))
        .py(px(12.))
        .bg(color(theme::RAISED))
        .child(
            h_flex()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(kind.label()),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(color(theme::MUTED))
                        .child(group.items.len().to_string()),
                ),
        )
        .children(rows)
        .into_any_element()
}

fn keyboard_button(
    button: gpui_kit::Stateful<gpui_kit::Div>,
    label: &'static str,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    button
        .role(Role::Button)
        .aria_label(label)
        .tab_index(0)
        .focus_visible(|style| style.border_color(color(theme::ACCENT_TEXT)))
}

#[cfg(test)]
mod release_note_tests {
    use super::*;
    use peregrine_update::ReleaseNote;

    fn release(version: &str, notes: &str) -> ReleaseNote {
        ReleaseNote {
            version: version.parse().unwrap(),
            notes: notes.into(),
        }
    }

    #[test]
    fn merges_by_fixed_category_then_newest_first_with_attribution() {
        let groups = grouped_notes(&[
            release(
                "0.1.1",
                "## 修复\n- 保留草稿\n- 重复修复\n## 其他标题\n独立的一行",
            ),
            release("0.1.2", "## Features\n- 分屏支持\n## Bug Fixes\n- 重复修复"),
            release(
                "0.2.0",
                "## Bug Fixes ###\n* 处理断线\n  后继续下载\n## 新增功能\n+ 更新进度\n## 安全修复\n- 验证更新签名",
            ),
            release("0.1.0", "   "),
        ]);
        assert_eq!(
            groups.iter().map(|g| g.kind).collect::<Vec<_>>(),
            [
                NoteKind::Features,
                NoteKind::Fixes,
                NoteKind::Security,
                NoteKind::Changes
            ]
        );
        assert_eq!(
            groups[0]
                .items
                .iter()
                .map(|i| (i.text.as_str(), i.version.as_str()))
                .collect::<Vec<_>>(),
            [("更新进度", "v0.2.0"), ("分屏支持", "v0.1.2")]
        );
        assert_eq!(
            groups[1]
                .items
                .iter()
                .map(|i| (i.text.as_str(), i.version.as_str()))
                .collect::<Vec<_>>(),
            [
                ("处理断线 后继续下载", "v0.2.0"),
                ("重复修复", "v0.1.2"),
                ("保留草稿", "v0.1.1")
            ]
        );
        assert_eq!(groups[3].items[0].text, "独立的一行");
    }

    #[test]
    fn no_notes_yields_no_empty_sections() {
        assert!(grouped_notes(&[release("0.1.1", "## Features\n\n## Documentation")]).is_empty());
    }
}

#[cfg(all(test, feature = "ui-test"))]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, VisualTestContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn update_popup_stays_on_workspace_and_does_not_arm_restart(cx: &mut TestAppContext) {
        let cwd = tempfile::tempdir().unwrap();
        let (handle, workspace) = cx.update(|cx| {
            gpui_kit::init(cx);
            theme::apply_test(cx);
            cx.bind_keys(crate::workspace::key_bindings());
            cx.set_global(AgentHost::fixture());
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    Workspace::new_with(window, cx, Some(cwd.path().into()), Some(Vec::new()))
                })
            })
            .unwrap()
        });
        let mut window = VisualTestContext::from_window(handle, cx);
        window.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.updates.phase = Phase::Updated;
                cx.notify();
            });
            window.render_frame(cx);
            let pill = window.find("update-entry").bounds();
            let split = window.find("split").bounds();
            assert!(
                pill.origin.x + pill.size.width < split.origin.x,
                "success pill belongs before the window buttons"
            );
            workspace.update(cx, |this, cx| {
                this.updates.phase = Phase::Ready;
                this.updates.offer = Some(Offer {
                    version: "0.2.0".parse().unwrap(),
                    releases: vec![
                        peregrine_update::ReleaseNote {
                            version: "0.2.0".parse().unwrap(),
                            notes: "## Bug Fixes\n- 最新版修复".into(),
                        },
                        peregrine_update::ReleaseNote {
                            version: "0.1.1".parse().unwrap(),
                            notes: "## 修复\n- 中间版本修复".into(),
                        },
                    ],
                    asset: peregrine_update::Asset {
                        target: "test".into(),
                        name: "test.zip".into(),
                        size: 1,
                        sha256: String::new(),
                    },
                    source: Source::Github,
                });
                this.updates.payload_source = Some(Source::Server);
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.find("update-entry").visible());
            window.click("update-entry", cx);
        });
        window.run_until_parked();
        window.simulate_resize(gpui_kit::size(px(900.), px(560.)));
        window.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.find("update-dialog").visible());
            assert!(window.find("update-confirm").visible());
            assert!(window.find("update-note-group-fixes").visible());
            let latest = window.find("update-note-fixes-0");
            let earlier = window.find("update-note-fixes-1");
            assert!(latest.visible() && earlier.visible());
            assert!(latest.label().unwrap().ends_with("v0.2.0"));
            assert!(earlier.label().unwrap().ends_with("v0.1.1"));
            assert!(workspace.read(cx).settings.is_none());
            window.press("enter", cx);
            let state = &workspace.read(cx).updates;
            assert!(state.phase == Phase::Ready);
            assert!(!state.install_requested);
            assert!(
                state.error.is_none(),
                "bare Enter must not dispatch restart"
            );
            window.press("escape", cx);
            assert!(workspace.read(cx).settings.is_none());
            workspace.update(cx, |this, cx| {
                this.updates.phase = Phase::Download;
                this.updates.progress = Some(Progress::Downloading {
                    received: 7,
                    total: 10,
                });
                cx.notify();
            });
            window.render_frame(cx);
            window.click("update-entry", cx);
            window.render_frame(cx);
            window.press("tab", cx);
            window.press("tab", cx);
            window.press("enter", cx);
        });
        window.run_until_parked();
        window.update(|window, cx| {
            window.render_frame(cx);
            assert!(!window.has_active_dialog(cx));
            assert!(window.find("update-entry").visible());
            let work = workspace.read(cx);
            assert!(work.settings.is_none());
            assert!(work.updates.install_requested);
            assert_eq!(work.updates.pill_label(), "正在下载 70%");
        });
    }
}
