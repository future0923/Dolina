//! Route one semantic event to either the visible conversation, an in-app
//! toast, or the OS. Never forward arbitrary SessionEvent::Notify strings.
use super::*;
use crate::notifications::{self, Access, Command, Event, Key, Preferences};
use agent_core::ConversationId;
use std::collections::VecDeque;

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) enum Target {
    Chat {
        #[serde(skip)]
        live: Option<WeakEntity<Session>>,
        saved: Option<ConversationId>,
        row: Option<u64>,
    },
    Run(String),
    History(u64),
}

impl Target {
    fn chat(session: &Entity<Session>, row: Option<u64>, cx: &App) -> Self {
        Self::Chat {
            live: Some(session.downgrade()),
            saved: session.read(cx).conversation_id(),
            row,
        }
    }
}

pub(super) struct RunEvent {
    pub id: String,
    pub key: Option<Key>,
    pub project: PathBuf,
    pub origin: Option<Entity<Session>>,
}
impl gpui_kit::EventEmitter<RunEvent> for Workspace {}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Request {
    Approval(u64),
    Question(u64),
    Plugin(u64),
    Delegate(gpui_kit::EntityId),
}
impl Request {
    fn current(s: &Session) -> Option<Self> {
        if s.loading || s.archived() || s.status() != Status::NeedsApproval {
            return None;
        }
        if let Some(p) = s.extension_prompt() {
            return Some(Self::Plugin(p.id));
        }
        if let Some((_, member)) = s.request_owner() { return Some(Self::Delegate(member.entity_id())); }
        match s.pending()? {
            Pending::Approval { item_id, .. } => Some(Self::Approval(item_id)),
            Pending::Dialog { item_id, .. } => Some(Self::Question(item_id)),
        }
    }
}

const TARGETS: &str = "notification-targets.json";
const LIMIT: usize = 128;
type Deliveries = VecDeque<(String, Key, Target)>;

fn restore_targets(dir: &Path) -> Deliveries {
    let mut records: Deliveries = std::fs::read(dir.join(TARGETS))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    records.drain(..records.len().saturating_sub(LIMIT));
    records
}

pub(crate) struct Alerts {
    pub prefs: Preferences,
    pub access: Access,
    pub changed: Option<(Key, Instant)>,
    driver: Option<async_channel::Sender<Command>>,
    requests: HashMap<EntityId, Request>,
    #[cfg(target_os = "macos")]
    badge: usize,
    results: HashMap<EntityId, (usize, Option<u64>)>,
    storage: Option<PathBuf>,
    delivered: Deliveries,
    // A click may already be in transit when an approval is resolved.
    withdrawn: VecDeque<(String, Target)>,
    // Distinguish a repeated activation from a first click on a missing target.
    opened: VecDeque<String>,
}

impl Alerts {
    pub(super) fn new(use_disk: bool, window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let mut state = Self {
            prefs: Preferences::default(),
            access: Access::Ready,
            changed: None,
            driver: None,
            requests: HashMap::new(),
            #[cfg(target_os = "macos")]
            badge: 0,
            results: HashMap::new(),
            storage: None,
            delivered: VecDeque::new(),
            withdrawn: VecDeque::new(),
            opened: VecDeque::new(),
        };
        if use_disk {
            let dir = crate::host::data_dir();
            state.prefs = Preferences::load(&dir);
            // Only macOS can route a response to a newly launched process.
            if cfg!(target_os = "macos") && state.prefs.enabled {
                state.delivered = restore_targets(&dir);
            }
            state.storage = Some(dir);
            let (tx, rx) = async_channel::unbounded();
            state.driver = Some(notifications::start(tx));
            Self::listen(rx, window, cx);
            state.check(false);
        }
        state
    }

    fn listen(
        rx: async_channel::Receiver<Event>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        cx.spawn_in(window, async move |ws, cx| {
            while let Ok(event) = rx.recv().await {
                if ws
                    .update_in(cx, |this, w, cx| this.native_event(event, w, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn save_targets(&self) {
        if cfg!(target_os = "macos")
            && let Some(dir) = &self.storage
            && let Err(error) = notifications::save_local(dir, TARGETS, &self.delivered)
        {
            log::warn!("notification targets: {error}");
        }
    }
    fn send(&self, cmd: Command) {
        if let Some(driver) = &self.driver {
            let _ = driver.try_send(cmd);
        }
    }
    fn sync_badge(&mut self) {
        #[cfg(target_os = "macos")]
        {
            // Count conversations, including foreground ones. Opening a banner
            // removes its delivery record but does not resolve the request.
            let count = if self.prefs.enabled && self.access.can_send() {
                self.requests
                    .values()
                    .filter(|req| {
                        self.prefs.get(match req {
                            Request::Question(_) => Key::Question,
                            Request::Approval(_) | Request::Plugin(_) | Request::Delegate(_) => Key::Approval,
                        })
                    })
                    .count()
            } else {
                0
            };
            if count != self.badge {
                self.badge = count;
                self.send(Command::Badge(count));
            }
        }
    }
    pub(crate) fn check(&mut self, request: bool) {
        if self.prefs.enabled && self.driver.is_some() && self.access != Access::Checking {
            if request {
                self.access = Access::Checking;
            }
            self.send(Command::Check { request });
        }
    }
    fn remove_where(&mut self, mut matches: impl FnMut(Key, &Target) -> bool) {
        let count = self.delivered.len();
        let driver = &self.driver;
        self.delivered.retain(|(tag, key, target)| {
            if !matches(*key, target) {
                return true;
            }
            if let Some(driver) = driver {
                let _ = driver.try_send(Command::Remove(tag.clone()));
            }
            if matches!(key, Key::Approval | Key::Question)
                && self.prefs.enabled
                && self.prefs.get(*key)
            {
                if self.withdrawn.len() == LIMIT {
                    self.withdrawn.pop_front();
                }
                self.withdrawn.push_back((tag.clone(), target.clone()));
            }
            false
        });
        if count != self.delivered.len() {
            self.save_targets();
        }
    }
    pub(crate) fn toggle(&mut self, key: Key, window: &mut Window, cx: &mut Context<Workspace>) {
        if key != Key::Enabled && !self.prefs.enabled {
            return;
        }
        let mut next = self.prefs.clone();
        next.toggle(key);
        if let Some(dir) = &self.storage
            && let Err(err) = next.save(dir)
        {
            window.push_notification(format!("无法保存通知偏好：{err}"), cx);
            return;
        }
        self.prefs = next;
        self.changed = Some((key, Instant::now()));
        if !self.prefs.get(key) {
            self.remove_where(|kind, _| key == Key::Enabled || key == kind || key == Key::Project);
        }
        if key == Key::Enabled {
            self.check(true)
        }
        self.sync_badge();
        cx.notify();
    }
    pub(crate) fn test(&self) {
        if self.prefs.enabled && self.access.can_send() {
            self.send(Command::Remove("test".into()));
            self.send(Command::Show {
                tag: "test".into(),
                body: "这是一条测试通知".into(),
                sound: self.prefs.sound,
            });
        }
    }
    pub(super) fn track(&mut self, session: &Entity<Session>, cx: &App) {
        if let Some(req) = Request::current(session.read(cx)) {
            self.requests.insert(session.entity_id(), req);
            self.sync_badge();
        }
    }
    pub(super) fn forget(&mut self, session: &Entity<Session>) {
        if self.requests.remove(&session.entity_id()).is_some() {
            self.sync_badge();
        }
        self.results.remove(&session.entity_id());
    }
}

// A conversation without a project may still run in the user's home directory.
// Only use a project visible in the sidebar, never infer a label from the cwd.
fn notification_project(projects: &[Project], cwd: &Path) -> Option<String> {
    let project = store::owning_project(projects, cwd)?;
    if project.config.hidden
        || store::is_chat_dir(&project.cwd)
        || (project.cwd == store::home_dir() && project.config.name.is_none())
    {
        return None;
    }
    Some(project.name())
}

#[derive(PartialEq, Debug)]
enum Channel {
    Silent,
    Toast,
    Desktop,
}
fn route(front: bool, shown: bool, enabled: bool) -> Channel {
    match (front, shown, enabled) {
        (true, true, _) => Channel::Silent,
        (true, false, _) => Channel::Toast,
        (false, _, true) => Channel::Desktop,
        _ => Channel::Silent,
    }
}
impl Workspace {
    pub(super) fn in_front(&self, window: &Window) -> bool {
        // Headless fixture windows have no OS activation.
        self.alerts.driver.is_none() || (window.is_window_active() && window.is_visible())
    }
    pub(super) fn chats_visible(&self, window: &Window) -> bool {
        !self.overview.is_open()
            && self.settings.is_none()
            && self.crew.opened.is_none()
            && self.automation.opened.is_none()
            && !self.plugin_surface.is_open()
            && !(self.review_open
                && (self.review_wide
                    || self
                        .review_overlays(self.pane_room(f32::from(window.viewport_size().width)))))
    }
    pub(super) fn window_returned(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.in_front(window) {
            return;
        }
        // Returning from System Settings or opening a banner can change the
        // native badge preference without changing the pending request count.
        if self.settings == Some(SettingsTab::Notifications)
            || (cfg!(target_os = "macos") && !self.alerts.requests.is_empty()) {
            self.alerts.check(false)
        }
        if self.chats_visible(window) {
            self.read_visible_sessions(cx);
        }
        cx.notify();
    }

    fn announce(
        &mut self,
        key: Key,
        target: Target,
        session: Option<&Entity<Session>>,
        project: &Path,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let front = self.in_front(window);
        let shown = self.chats_visible(window) && session.is_some_and(|s| self.is_visible(s, cx));
        if front && shown {
            return;
        }
        if matches!(key, Key::Reply | Key::Automation | Key::Team)
            && let Some(s) = session
        {
            s.update(cx, |state, cx| {
                state.unread = true;
                cx.notify()
            });
        }
        let enabled = self.alerts.prefs.enabled
            && self.alerts.prefs.get(key)
            && self.alerts.access.can_send();
        match route(front, shown, enabled) {
            Channel::Silent => {}
            Channel::Toast => self.alert_toast(
                key,
                target,
                format!("「{title}」{}", key.label()),
                window,
                cx,
            ),
            Channel::Desktop => {
                let name = notification_project(&self.projects, project);
                let body = self.alerts.prefs.text(key, name.as_deref());
                let tag = uuid::Uuid::new_v4().simple().to_string();
                if self.alerts.delivered.len() >= LIMIT
                    && let Some((old, ..)) = self.alerts.delivered.pop_front()
                {
                    self.alerts.send(Command::Remove(old));
                }
                self.alerts.delivered.push_back((tag.clone(), key, target));
                self.alerts.save_targets();
                self.alerts.send(Command::Show {
                    tag,
                    body,
                    sound: self.alerts.prefs.sound,
                });
            }
        }
        cx.notify();
    }

    pub(super) fn request_changed(
        &mut self,
        session: &Entity<Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = session.entity_id();
        let next = Request::current(session.read(cx));
        if next == self.alerts.requests.get(&id).copied() {
            return;
        }
        self.alerts.requests.remove(&id);
        self.alerts.remove_where(|key, t| {
            matches!(key, Key::Approval | Key::Question)
                && matches!(t,Target::Chat{live:Some(live),..} if live.entity_id()==id)
        });
        self.clear_request_toast(id, cx);
        if let Some(req) = next {
            self.alerts.requests.insert(id, req);
            let (key, row) = match req {
                Request::Question(id) => (Key::Question, Some(id)),
                Request::Approval(id) => (Key::Approval, Some(id)),
                Request::Plugin(_) | Request::Delegate(_) => (Key::Approval, None),
            };
            self.chat_alert(key, session, row, window, cx);
        }
        self.alerts.sync_badge();
    }

    pub(super) fn chat_alert(
        &mut self,
        key: Key,
        session: &Entity<Session>,
        row: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let s = session.read(cx);
        if s.loading || s.archived() {
            return;
        }
        if matches!(key, Key::Reply | Key::Failure) {
            let result = (s.turns(), row);
            if self.alerts.results.insert(session.entity_id(), result) == Some(result) {
                return;
            }
        }
        let project = s.project().to_owned();
        self.announce(
            key,
            Target::chat(session, row, cx),
            Some(session),
            &project,
            s.title().to_string(),
            window,
            cx,
        );
    }

    pub(super) fn notify_automation_result(
        &mut self,
        success: bool,
        task: u64,
        session: Option<Entity<Session>>,
        project: &Path,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = if success {
            Key::Automation
        } else {
            Key::Failure
        };
        let target = session
            .as_ref()
            .map_or(Target::History(task), |s| Target::chat(s, None, cx));
        self.announce(key, target, session.as_ref(), project, title, window, cx);
    }
    pub(super) fn run_event(
        &mut self,
        _: &Entity<Self>,
        event: &RunEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.alerts
            .remove_where(|_, t| matches!(t,Target::Run(id) if id==&event.id));
        let Some(key) = event.key else { return };
        let title = event
            .origin
            .as_ref()
            .map(|s| s.read(cx).title().to_string())
            .unwrap_or_else(|| "团队任务".into());
        self.announce(
            key,
            Target::Run(event.id.clone()),
            event.origin.as_ref(),
            &event.project,
            title,
            window,
            cx,
        );
    }

    fn native_event(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Access(access) => {
                self.alerts.access = access;
                self.alerts.sync_badge();
                cx.notify();
            }
            #[cfg(target_os = "linux")]
            Event::Closed(tag) => self.alerts.delivered.retain(|(key, ..)| *key != tag),
            Event::Open(tag) => {
                if tag == "test" || self.alerts.opened.contains(&tag) {
                    return;
                }
                if self.alerts.opened.len() == LIMIT {
                    self.alerts.opened.pop_front();
                }
                self.alerts.opened.push_back(tag.clone());
                cx.activate(true);
                window.activate_window();
                if let Some(i) = self
                    .alerts
                    .delivered
                    .iter()
                    .position(|(key, ..)| *key == tag)
                {
                    let (_, _, target) = self.alerts.delivered.remove(i).unwrap();
                    self.alerts.save_targets();
                    self.alerts.send(Command::Remove(tag));
                    self.open_alert(target, window, cx);
                } else if let Some(i) = self
                    .alerts
                    .withdrawn
                    .iter()
                    .position(|(key, _)| *key == tag)
                {
                    let (_, target) = self.alerts.withdrawn.remove(i).unwrap();
                    self.open_alert(target, window, cx);
                } else {
                    self.unavailable_alert(window, cx)
                }
            }
        }
    }
    pub(super) fn unavailable_alert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_overview(window, cx);
        window.push_notification("这条记录已不可用", cx);
    }
    pub(super) fn open_alert(
        &mut self,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.review_wide
            || self.review_overlays(self.pane_room(f32::from(window.viewport_size().width)))
        {
            self.review_open = false;
            self.review_wide = false;
        }
        match target {
            Target::Chat { live, saved, row } => {
                let session = live
                    .and_then(|weak| weak.upgrade())
                    .filter(|s| self.open_sessions.contains(s))
                    .or_else(|| {
                        let record = store::conversation_store().load(saved?).ok()?;
                        if record.archived_at().is_some() {
                            return None;
                        }
                        self.stored_session(&SessionSummary::from_record(record), window, cx)
                    });
                let Some(session) = session.filter(|s| !s.read(cx).archived()) else {
                    return self.unavailable_alert(window, cx);
                };
                self.open_session(session.clone(), window, cx);
                if let Some(id) = row
                    && session.read(cx).pending().is_none()
                {
                    session.update(cx, |s, cx| s.jump_to_message(id, cx));
                }
            }
            Target::Run(id) => self.open_run_alert(&id, window, cx),
            Target::History(task) => {
                self.open_automation_alert(task, window, cx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "ui-test")]
    #[gpui_kit::test]
    fn notification_for_host_question_is_private_and_withdrawn_on_answer(cx: &mut gpui_kit::TestAppContext) {
        use crate::extensions::approval::Gate;
        use gpui_kit::WindowVisibility;
        ui_tests::palette_host(cx);
        let cwd = tempfile::tempdir().unwrap();
        let (mut window, workspace) = ui_tests::fixture_window(cx, cwd.path());
        let (commands, sent) = async_channel::unbounded();
        let session = window.update(|_, cx| {
            workspace.update(cx, |ws, _| {
                ws.alerts.driver = Some(commands);
                ws.alerts.prefs.enabled = true;
            });
            workspace.read(cx).focused_session(cx).unwrap()
        });
        window.simulate_visibility_change(WindowVisibility::Hidden);
        let gate = Gate::listen().unwrap();
        gate.begin_turn(true, true, Some(uuid::Uuid::new_v4()), false);
        gate.enable_questions();
        let answer = gate.question_for_test(serde_json::json!({"question":"private details"}));
        window.update(|_, cx| session.update(cx, |s,cx| s.attach_gate_for_test(gate, cx)));
        ui_tests::wait_loopback(&mut window, "waiting for user", |w| {
            w.update(|_, cx| session.read(cx).pending().is_some())
        });
        window.update(|_, cx| session.update(cx, |_,cx| cx.emit(SessionEvent::Updated)));
        window.run_until_parked();
        let sent_commands: Vec<_> = std::iter::from_fn(|| sent.try_recv().ok()).collect();
        #[cfg(target_os = "macos")]
        assert!(sent_commands.iter().any(|cmd| matches!(cmd, Command::Badge(1))));
        let shows: Vec<_> = sent_commands.into_iter().filter_map(|cmd| match cmd {
            Command::Show { tag, body, .. } => {
                assert!(body.contains("等待回答") && !body.contains("private details"));
                Some(tag)
            }
            _ => None,
        }).collect();
        assert_eq!(shows.len(), 1);
        window.update(|_, cx| session.update(cx, |s,cx| {
            let Some(Pending::Dialog { item_id, .. }) = s.pending() else { panic!() };
            s.answer_dialog(item_id, agent_core::QuestionAnswer::Skipped, cx);
        }));
        window.run_until_parked();
        let after: Vec<_> = std::iter::from_fn(|| sent.try_recv().ok()).collect();
        assert!(after.iter().any(|cmd| matches!(cmd, Command::Remove(tag) if tag == &shows[0])));
        #[cfg(target_os = "macos")]
        assert!(after.iter().any(|cmd| matches!(cmd, Command::Badge(0))));
        assert_eq!(answer.join().unwrap().unwrap()["userAnswer"]["kind"], "skipped");
    }

    #[test]
    fn notification_cold_start_keeps_only_recent_local_destinations() {
        let dir = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4();
        let mut queue = Deliveries::new();
        for i in 0..=LIMIT {
            queue.push_back((
                i.to_string(),
                Key::Approval,
                Target::Chat {
                    live: None,
                    saved: Some(id),
                    row: Some(i as u64),
                },
            ));
        }
        notifications::save_local(dir.path(), TARGETS, &queue).unwrap();
        let restored = restore_targets(dir.path());
        assert_eq!(restored.len(), LIMIT);
        assert!(
            matches!(&restored[0],(tag, Key::Approval, Target::Chat{live:None,saved:Some(saved),row:Some(1)}) if tag=="1" && *saved==id)
        );
        std::fs::write(dir.path().join(TARGETS), b"{").unwrap();
        assert!(restore_targets(dir.path()).is_empty());
    }

    #[cfg(feature = "ui-test")]
    #[gpui_kit::test]
    fn notification_duplicate_request_and_completion_do_not_send_twice(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use crate::host::AgentStatus;
        use agent_core::Record;
        use gpui_kit::test::TestWindowExt as _;
        let cwd = tempfile::tempdir().unwrap();
        ui_tests::open_code_host(cx, AgentStatus::Ready);
        let (mut window, ws) = ui_tests::fixture_window(cx, cwd.path());
        let records: Vec<Record> =
            include_str!("../../../agent_acp/fixtures/opencode-session.jsonl")
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
        let permission = records
            .iter()
            .position(|record| {
                matches!(record,
            Record::In { frame, .. } if frame["method"] == "session/request_permission")
            })
            .unwrap();
        let end = records
            .iter()
            .position(|record| {
                matches!(record,
            Record::In { frame, .. } if frame["result"]["stopReason"] == "end_turn")
            })
            .unwrap();
        let (tx, rx) = async_channel::unbounded();
        let session = window.update(|_, cx| {
            let session = ws.read(cx).focused_session(cx).unwrap();
            ws.update(cx, |ws, _| {
                ws.alerts.driver = Some(tx);
                ws.alerts.prefs.enabled = true;
                ws.alerts.prefs.toggle(Key::Project);
            });
            session.update(cx, |s, cx| {
                s.apply_records_for_test(&records[..=permission], false, cx)
            });
            session
        });
        window.run_until_parked();
        let tag = window.update(|w, cx| {
            ws.update(cx, |ws, cx| {
                ws.request_changed(&session, w, cx);
                ws.request_changed(&session, w, cx);
            });
            let Ok(Command::Show { tag, body, sound }) = rx.try_recv() else {
                panic!("missing approval")
            };
            assert!(!sound);
            assert_eq!(body, "需要审批");
            #[cfg(target_os = "macos")]
            assert!(matches!(rx.try_recv(), Ok(Command::Badge(1))));
            assert!(rx.is_empty());
            // Exercise both settings pages while the original tab is still active.
            // Keep the OS entry around to exercise withdrawal below.
            for tab in [SettingsTab::General, SettingsTab::Notifications] {
                ws.update(cx, |ws, cx| ws.show_settings(tab, w, cx));
                w.render_frame(cx);
                ws.update(cx, |ws, cx| {
                    let target = ws.alerts.delivered.front().unwrap().2.clone();
                    ws.open_alert(target, w, cx);
                });
                w.render_frame(cx);
                w.press("enter", cx);
                assert!(ws.read(cx).settings.is_none());
                assert_eq!(ws.read(cx).focused_session(cx), Some(session.clone()));
                assert!(session.read(cx).pending().is_some());
            }
            assert!(matches!(
                rx.try_recv(),
                Ok(Command::Check { request: false })
            ));
            assert!(rx.is_empty());
            session.update(cx, |s, cx| {
                s.apply_records_for_test(&records[permission + 1..=end], false, cx)
            });
            tag
        });
        window.run_until_parked();
        window.update(|w, cx| {
            ws.update(cx, |ws, cx| {
                ws.on_session_event(&session, &SessionEvent::Finished, w, cx)
            });
            let mut removed = false;
            #[cfg(target_os = "macos")]
            let mut cleared = false;
            let mut completion = None;
            while let Ok(cmd) = rx.try_recv() {
                match cmd {
                    #[cfg(target_os = "macos")]
                    Command::Badge(0) => {
                        assert!(!cleared);
                        cleared = true;
                    }
                    Command::Remove(t) => {
                        assert_eq!(t, tag);
                        removed = true;
                    }
                    Command::Show { body, tag, .. } => {
                        assert_eq!(body, "回复完成");
                        assert!(completion.replace(tag).is_none());
                    }
                    _ => unreachable!(),
                }
            }
            assert!(removed);
            #[cfg(target_os = "macos")]
            assert!(cleared);
            assert!(session.read(cx).unread);
            ws.update(cx, |ws, cx| ws.native_event(Event::Open(tag), w, cx));
            assert!(!ws.read(cx).overview.is_open());
            assert!(session.read(cx).pending().is_none());
            ws.update(cx, |ws, cx| {
                ws.native_event(Event::Open(completion.unwrap()), w, cx)
            });
            assert_eq!(ws.read(cx).focused_session(cx), Some(session.clone()));
            assert!(session.read(cx).pending().is_none());
            ws.update(cx, |ws, cx| {
                ws.native_event(Event::Open("unknown".into()), w, cx)
            });
            assert!(ws.read(cx).overview.is_open());
        });
    }

    #[cfg(all(feature = "ui-test", target_os = "macos"))]
    #[gpui_kit::test]
    fn notification_badge_follows_live_sessions_and_settings(cx: &mut gpui_kit::TestAppContext) {
        let cwd = tempfile::tempdir().unwrap();
        ui_tests::palette_host(cx);
        let (mut window, ws) = ui_tests::fixture_window(cx, cwd.path());
        let (tx, rx) = async_channel::unbounded();
        window.update(|w, cx| {
            let first = ws.read(cx).focused_session(cx).unwrap();
            let second = cx.new(|cx| Session::new(cwd.path().into(), cx));
            ws.update(cx, |ws, cx| {
                let alerts = &mut ws.alerts;
                alerts.driver = Some(tx);
                alerts.prefs.enabled = true;
                alerts.requests.insert(first.entity_id(), Request::Plugin(1));
                alerts.requests.insert(second.entity_id(), Request::Question(1));
                alerts.sync_badge();
                alerts.requests.insert(first.entity_id(), Request::Approval(2));
                alerts.sync_badge();
                assert!(matches!(rx.try_recv(), Ok(Command::Badge(2))));
                assert!(rx.is_empty());
                alerts.toggle(Key::Approval, w, cx);
                assert!(matches!(rx.try_recv(), Ok(Command::Badge(1))));
                alerts.toggle(Key::Question, w, cx);
                assert!(matches!(rx.try_recv(), Ok(Command::Badge(0))));
                alerts.toggle(Key::Approval, w, cx);
                assert!(matches!(rx.try_recv(), Ok(Command::Badge(1))));
                ws.native_event(Event::Access(Access::Blocked), w, cx);
                assert!(matches!(rx.try_recv(), Ok(Command::Badge(0))));
                ws.native_event(Event::Access(Access::Ready), w, cx);
                assert!(matches!(rx.try_recv(), Ok(Command::Badge(1))));
                ws.alerts.forget(&first);
                assert!(matches!(rx.try_recv(), Ok(Command::Badge(0))));
                ws.alerts.toggle(Key::Question, w, cx);
                assert!(matches!(rx.try_recv(), Ok(Command::Badge(1))));
                ws.alerts.toggle(Key::Enabled, w, cx);
                assert!(matches!(rx.try_recv(), Ok(Command::Badge(0))));
                assert!(rx.is_empty());
            })
        });
    }

    #[cfg(feature = "ui-test")]
    #[gpui_kit::test]
    fn notification_categories_respect_switches_and_denied_access(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let cwd = tempfile::tempdir().unwrap();
        ui_tests::open_code_host(cx, crate::host::AgentStatus::Ready);
        let (mut window, ws) = ui_tests::fixture_window(cx, cwd.path());
        let (tx, rx) = async_channel::unbounded();
        window.update(|w, cx| {
            ws.update(cx, |ws, cx| {
                ws.alerts.driver = Some(tx);
                ws.alerts.prefs.enabled = true;
                ws.alerts.prefs.sound = true;
                ws.projects.push(Project::new(PathBuf::from("Demo")));
                for key in [
                    Key::Approval,
                    Key::Question,
                    Key::Failure,
                    Key::Reply,
                    Key::Team,
                    Key::Automation,
                ] {
                    let mut emit = |ws: &mut Workspace| {
                        ws.announce(
                            key,
                            Target::History(1),
                            None,
                            Path::new("Demo"),
                            "secret".into(),
                            w,
                            cx,
                        )
                    };
                    ws.alerts.prefs.toggle(key);
                    emit(ws);
                    assert!(rx.is_empty());
                    ws.alerts.prefs.toggle(key);
                    ws.alerts.access = Access::Blocked;
                    emit(ws);
                    assert!(rx.is_empty());
                    ws.alerts.access = Access::Ready;
                    emit(ws);
                    let Ok(Command::Show { body, sound, .. }) = rx.try_recv() else {
                        panic!("missing {key:?}")
                    };
                    assert!(sound);
                    assert_eq!(body, format!("Demo · {}", key.label()));
                    assert!(rx.is_empty());
                }
            })
        });
    }

    #[test]
    fn notification_project_does_not_expose_unassociated_or_hidden_directories() {
        let home = store::home_dir();
        let unknown = home.join("private-directory");
        let chat = store::new_chat_dir();
        let mut projects = vec![
            Project::new(home.clone()),
            Project::new(store::chats_root()),
        ];
        for cwd in [&home, &unknown, &chat] {
            assert_eq!(notification_project(&projects, cwd), None);
        }
        projects[0].config.name = Some("Personal".into());
        assert_eq!(
            notification_project(&projects, &home).as_deref(),
            Some("Personal")
        );
        let mut project = Project::new(unknown.clone());
        project.config.name = Some("Team".into());
        project.config.previous_roots.push(home.join("old-name"));
        projects.push(project);
        assert_eq!(
            notification_project(&projects, &home.join("old-name")).as_deref(),
            Some("Team")
        );
        projects[2].config.hidden = true;
        assert_eq!(notification_project(&projects, &unknown), None);
    }

    #[cfg(feature = "ui-test")]
    #[gpui_kit::test]
    fn notification_approval_returns_from_settings_via_native_listener(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use agent_core::Record;
        use gpui_kit::{WindowVisibility, test::TestWindowExt as _};
        use serde_json::json;

        ui_tests::palette_host(cx);
        let cwd = tempfile::tempdir().unwrap();
        let approval = [
            Record::In {
                at: 1,
                frame: json!({
                    "type":"tool_execution_start", "toolCallId":"cmd", "toolName":"bash",
                    "args":{"command":"echo mock"}
                }),
            },
            Record::In {
                at: 2,
                frame: json!({
                    "type":"extension_ui_request", "id":"ask", "method":"select",
                    "title":"dolina-approval:cmd", "options":["allow","allow-session","deny"]
                }),
            },
        ];
        let scenarios = [SettingsTab::Agents, SettingsTab::Notifications]
            .into_iter()
            .flat_map(|tab| [false, true].into_iter().map(move |closed| (tab, closed)));
        for (tab, close_original) in scenarios {
            for (settings_first, visible_first) in
                [(false, false), (false, true), (true, false), (true, true)]
            {
                let (mut window, workspace) = ui_tests::fixture_window(cx, cwd.path());
                let (commands, sent) = async_channel::unbounded();
                let (events, incoming) = async_channel::unbounded();
                let session = window.update(|w, cx| {
                    let session = workspace.read(cx).focused_session(cx).unwrap();
                    workspace.update(cx, |ws, cx| {
                        ws.alerts.driver = Some(commands);
                        ws.alerts.prefs.enabled = true;
                        Alerts::listen(incoming, w, cx);
                        if settings_first {
                            ws.show_settings(tab, w, cx);
                        }
                    });
                    w.render_frame(cx);
                    session
                });
                window.simulate_visibility_change(WindowVisibility::Hidden);
                window.update(|_, cx| {
                    session.update(cx, |s, cx| s.apply_records_for_test(&approval, false, cx))
                });
                window.run_until_parked();
                let tag = std::iter::from_fn(|| sent.try_recv().ok())
                    .find_map(|cmd| match cmd {
                        Command::Show { tag, .. } => Some(tag),
                        _ => None,
                    })
                    .expect("approval not sent");
                window.update(|w, cx| {
                    workspace.update(cx, |ws, cx| {
                        if close_original {
                            ws.close_tab(ws.panes[0].entity_id(), &session, w, cx);
                        }
                        if !settings_first {
                            ws.open_agent_settings(w, cx);
                        }
                    });
                    w.render_frame(cx);
                    if !settings_first && tab == SettingsTab::Notifications {
                        w.click("settings-nav-通知", cx);
                        w.render_frame(cx);
                    }
                    assert!(workspace.read(cx).settings == Some(tab));
                });
                if visible_first {
                    window.simulate_visibility_change(WindowVisibility::Visible);
                }
                events.try_send(Event::Open(tag.clone())).unwrap();
                window.run_until_parked();
                if !visible_first {
                    window.simulate_visibility_change(WindowVisibility::Visible);
                }
                window.update(|w, cx| {
                    w.render_frame(cx);
                    assert_eq!(
                        workspace.read(cx).focused_session(cx).as_ref(),
                        Some(&session)
                    );
                    assert!(!workspace.read(cx).overview.is_open());
                });
                // Re-delivery of an already handled activation must not change pages.
                events.try_send(Event::Open(tag)).unwrap();
                window.executor().advance_clock(Duration::from_millis(350));
                window.run_until_parked();
                window.update(|w, cx| {
                    w.render_frame(cx);
                    let ws = workspace.read(cx);
                    assert!(ws.settings.is_none() && !ws.overview.is_open());
                    assert_eq!(ws.focused_session(cx).as_ref(), Some(&session));
                    assert_eq!(ws.panes[0].read(cx).tabs.len(), 1);
                    #[cfg(target_os = "macos")]
                    assert_eq!(ws.alerts.badge, 1);
                    w.press("enter", cx);
                    assert!(matches!(
                        session.read(cx).pending(),
                        Some(Pending::Approval { .. })
                    ));
                    w.remove_window();
                });
            }
        }
    }

    #[test]
    fn notification_channels_are_exclusive() {
        for on in [true, false] {
            assert_eq!(route(true, true, on), Channel::Silent);
            assert_eq!(route(true, false, on), Channel::Toast);
            for tab_visible in [true, false] {
                assert_eq!(
                    route(false, tab_visible, on),
                    if on {
                        Channel::Desktop
                    } else {
                        Channel::Silent
                    }
                );
            }
        }
    }
}
