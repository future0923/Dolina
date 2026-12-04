//! One conversation: its timeline, and the pi process behind it while it runs.
//!
//! A session without a process can still be read. pi is started on the first
//! prompt (resuming the session file when there is one) and released again
//! once the session is idle and out of view.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui_kit::component::message_scroller::MessageScrollerState;
use gpui_kit::component::text::TextViewState;
use gpui_kit::{AppContext as _, Context, Entity, EventEmitter, SharedString, Subscription, Task};
use pi_rpc::{
    AgentMessage, AssistantMessageEvent, Command, ContentBlock, Event, ExtensionUiRequest, ExtensionUiResponse,
    Incoming, Model, PiClient, QueueContents, SessionState, SessionStats, StreamingBehavior, ThinkingLevel, UiAnswer,
};
use serde_json::Value;

use crate::host::{ApprovalMode, PiHost};
use crate::store;

const APPROVAL_PREFIX: &str = "peregrine-approval:";
/// Tool output kept for display. Older output is dropped from the front.
const MAX_TOOL_OUTPUT: usize = 64 * 1024;
/// Events are applied at most once per frame.
const FRAME: Duration = Duration::from_millis(16);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolState {
    /// The model is still writing the call.
    Pending,
    Running,
    AwaitingApproval,
    Done,
    Failed,
    Denied,
    Stopped,
}

pub struct ToolCard {
    pub name: String,
    pub args: Value,
    pub output: String,
    pub state: ToolState,
    pub duration_ms: Option<u64>,
    pub expanded: bool,
    /// How the user answered the approval request, once they did.
    pub approval: Option<ApprovalOutcome>,
    approval_request: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalOutcome {
    Allowed { always: bool, edited: Option<String> },
    Denied { reason: String },
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogAnswer {
    Answered(String),
    Skipped,
    Cancelled,
    TimedOut,
}

/// The request the bottom panel shows in place of the composer.
pub enum Pending<'a> {
    Approval { item_id: u64, tool: &'a ToolCard },
    Dialog { item_id: u64, request: &'a ExtensionUiRequest, deadline: Option<Instant> },
}

/// Timing of the turn in progress, measured by the client.
pub struct LiveTurn {
    pub started: Instant,
    pub first_token: Option<Duration>,
    /// Time spent receiving tokens in finished messages.
    streamed: Duration,
    stream_started: Option<Instant>,
    /// Output tokens of finished messages in this turn.
    output: u64,
    /// Output tokens of the message being streamed.
    message_output: u64,
    message_chars: usize,
    input: u64,
    cache_read: u64,
}

impl LiveTurn {
    fn new() -> Self {
        LiveTurn {
            started: Instant::now(),
            first_token: None,
            streamed: Duration::ZERO,
            stream_started: None,
            output: 0,
            message_output: 0,
            message_chars: 0,
            input: 0,
            cache_read: 0,
        }
    }

    pub fn output_tokens(&self) -> u64 {
        // Providers that report usage only at the end get a rough estimate while streaming.
        let streaming = if self.message_output > 0 { self.message_output } else { (self.message_chars / 3) as u64 };
        self.output + streaming
    }

    fn streaming_time(&self) -> Duration {
        self.streamed + self.stream_started.map(|start| start.elapsed()).unwrap_or_default()
    }

    /// Output tokens per second, counting only time spent receiving tokens.
    pub fn tokens_per_second(&self) -> Option<f64> {
        let seconds = self.streaming_time().as_secs_f64();
        let tokens = self.output_tokens();
        (seconds > 0.3 && tokens > 0).then(|| tokens as f64 / seconds)
    }

    fn token_arrived(&mut self) {
        if self.first_token.is_none() {
            self.first_token = Some(self.started.elapsed());
        }
        if self.stream_started.is_none() {
            self.stream_started = Some(Instant::now());
        }
    }

    fn message_finished(&mut self, usage: Option<&pi_rpc::Usage>) {
        if let Some(start) = self.stream_started.take() {
            self.streamed += start.elapsed();
        }
        match usage {
            Some(usage) => {
                self.output += usage.output;
                self.input += usage.input;
                self.cache_read += usage.cache_read;
            }
            None => self.output += (self.message_chars / 3) as u64,
        }
        self.message_output = 0;
        self.message_chars = 0;
    }

    fn summary(&self) -> TurnSummary {
        let output = self.output_tokens();
        let prompt = self.input + self.cache_read;
        TurnSummary {
            first_token: self.first_token,
            total: self.started.elapsed(),
            tokens_per_second: self.tokens_per_second(),
            cache_hit: (prompt > 0).then(|| self.cache_read as f64 / prompt as f64 * 100.),
            input: prompt,
            output,
        }
    }
}

/// Token totals of one turn read back from the session file. Streaming timings are not stored there.
#[derive(Default)]
struct HistoryTurn {
    started: Option<u64>,
    ended: Option<u64>,
    replies: usize,
    input: u64,
    cache_read: u64,
    output: u64,
}

impl HistoryTurn {
    fn add(&mut self, message: &AgentMessage) {
        self.replies += 1;
        // The timestamp marks when the reply started. pi also records how long it took.
        self.ended = message.timestamp.map(|started| started + message.duration_ms.unwrap_or(0)).or(self.ended);
        if let Some(usage) = &message.usage {
            self.input += usage.input;
            self.cache_read += usage.cache_read;
            self.output += usage.output;
        }
    }

    fn summary(&self) -> Option<TurnSummary> {
        if self.replies == 0 {
            return None;
        }
        let prompt = self.input + self.cache_read;
        let total = match (self.started, self.ended) {
            (Some(started), Some(ended)) => Duration::from_millis(ended.saturating_sub(started)),
            _ => Duration::ZERO,
        };
        Some(TurnSummary {
            first_token: None,
            total,
            tokens_per_second: None,
            cache_hit: (prompt > 0).then(|| self.cache_read as f64 / prompt as f64 * 100.),
            input: prompt,
            output: self.output,
        })
    }
}

/// How the last finished turn went.
#[derive(Debug, Clone, Copy)]
pub struct TurnSummary {
    pub first_token: Option<Duration>,
    pub total: Duration,
    pub tokens_per_second: Option<f64>,
    pub cache_hit: Option<f64>,
    /// Prompt tokens including cache reads.
    pub input: u64,
    pub output: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Info,
    Warning,
    Error,
}

pub enum ItemKind {
    User(SharedString),
    Text(Entity<TextViewState>),
    Thinking { text: String, expanded: bool },
    Tool(ToolCard),
    Notice { text: SharedString, tone: Tone },
    /// A dialog from a pi extension other than Peregrine's approval gate.
    Dialog { request: ExtensionUiRequest, answer: Option<DialogAnswer>, deadline: Option<Instant> },
}

pub struct Item {
    pub id: u64,
    pub kind: ItemKind,
    /// When the item appeared during this run. Items read from history have none and do not animate in.
    pub born: Option<Instant>,
    /// When the item was last expanded or collapsed.
    pub toggled: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Idle,
    Running,
    NeedsApproval,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalChoice {
    Allow,
    AllowForSession,
    Deny,
}

impl ApprovalChoice {
    fn as_value(self) -> &'static str {
        match self {
            ApprovalChoice::Allow => "allow",
            ApprovalChoice::AllowForSession => "allow-session",
            ApprovalChoice::Deny => "deny",
        }
    }
}

pub enum SessionEvent {
    /// A tool that can change files finished, or a run settled.
    FilesMayHaveChanged,
    /// Messages pulled back out of pi's queue by "stop", for the composer.
    RestoreDraft(String),
    Notify(SharedString),
    /// Title, file, status, or model changed: the sidebar should redraw.
    Updated,
    /// A run ended on its own (not stopped by the user).
    Finished,
}

pub struct Session {
    pub cwd: PathBuf,
    pub file: Option<PathBuf>,
    pub title: SharedString,
    pub items: Vec<Item>,
    pub scroller: Entity<MessageScrollerState>,
    pub queue: QueueContents,
    pub model: Option<Model>,
    pub thinking: ThinkingLevel,
    pub approval: ApprovalMode,
    pub context_percent: Option<f64>,
    pub stats: Option<SessionStats>,
    pub auto_compaction: bool,
    pub branch: Option<String>,
    /// Finished while the user was looking elsewhere.
    pub unread: bool,
    pub live: Option<LiveTurn>,
    pub last_turn: Option<TurnSummary>,
    pub loading: bool,
    /// The composer text while another session is in view.
    pub draft: String,
    running: bool,
    /// A prompt was sent and pi has not confirmed a run yet.
    starting: bool,
    client: Option<PiClient>,
    /// Settings chosen while no process was running, applied on the next start.
    pending_setup: Vec<Command>,
    /// Content index of the streaming assistant message -> item index.
    streaming_blocks: HashMap<usize, usize>,
    tool_items: HashMap<String, usize>,
    /// Text deltas for the current frame, per item index.
    pending_text: HashMap<usize, String>,
    changed_rows: BTreeSet<usize>,
    appended_rows: usize,
    next_item_id: u64,
    _subscriptions: Vec<Subscription>,
    _io_task: Option<Task<()>>,
}

impl EventEmitter<SessionEvent> for Session {}

impl Session {
    /// A new conversation in `cwd`. No file exists until the first prompt.
    pub fn new(cwd: PathBuf, cx: &mut Context<Self>) -> Self {
        let host = cx.global::<PiHost>();
        let model = host.default_model.clone();
        let thinking = host.default_thinking;
        Session {
            cwd,
            file: None,
            title: "新对话".into(),
            items: Vec::new(),
            scroller: cx.new(|cx| MessageScrollerState::new(0, cx)),
            queue: QueueContents::default(),
            model,
            thinking,
            approval: ApprovalMode::Ask,
            context_percent: None,
            stats: None,
            auto_compaction: true,
            branch: None,
            unread: false,
            live: None,
            last_turn: None,
            loading: false,
            draft: String::new(),
            running: false,
            starting: false,
            client: None,
            pending_setup: Vec::new(),
            streaming_blocks: HashMap::new(),
            tool_items: HashMap::new(),
            pending_text: HashMap::new(),
            changed_rows: BTreeSet::new(),
            appended_rows: 0,
            next_item_id: 0,
            _subscriptions: Vec::new(),
            _io_task: None,
        }
    }

    /// Read the git branch of the session's folder in the background.
    pub fn refresh_branch(&mut self, cx: &mut Context<Self>) {
        let cwd = self.cwd.clone();
        cx.spawn(async move |this, cx| {
            let branch = cx.background_spawn(async move { crate::git::branch(&cwd) }).await;
            this.update(cx, |this, cx| {
                if this.branch != branch {
                    this.branch = branch;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// An existing session file. History loads in the background.
    pub fn open(summary: &store::SessionSummary, cx: &mut Context<Self>) -> Self {
        let mut session = Session::new(summary.cwd.clone(), cx);
        session.file = Some(summary.path.clone());
        session.title = summary.title.clone().into();
        session.loading = true;

        let path = summary.path.clone();
        cx.spawn(async move |this, cx| {
            let history = cx.background_spawn(async move { store::load_history(&path) }).await;
            this.update(cx, |this, cx| {
                this.loading = false;
                match history {
                    Ok(messages) => this.show_history(messages, cx),
                    Err(error) => this.push_notice(format!("读取会话失败：{error}"), Tone::Error, cx),
                }
                this.finish_frame(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        session
    }

    pub fn status(&self) -> Status {
        if self.pending().is_some() {
            Status::NeedsApproval
        } else if self.running || self.starting {
            Status::Running
        } else {
            Status::Idle
        }
    }

    /// The oldest request still waiting for the user.
    pub fn pending(&self) -> Option<Pending<'_>> {
        self.items.iter().find_map(|item| match &item.kind {
            ItemKind::Tool(tool) if tool.state == ToolState::AwaitingApproval => {
                Some(Pending::Approval { item_id: item.id, tool })
            }
            ItemKind::Dialog { request, answer: None, deadline } => {
                Some(Pending::Dialog { item_id: item.id, request, deadline: *deadline })
            }
            _ => None,
        })
    }

    /// Number of prompts the user has sent.
    pub fn turns(&self) -> usize {
        self.items.iter().filter(|item| matches!(item.kind, ItemKind::User(_))).count()
    }

    /// What the agent is doing right now, for the sidebar's second line.
    pub fn activity(&self) -> Option<String> {
        if let Some(pending) = self.pending() {
            return Some(match pending {
                Pending::Approval { tool, .. } => crate::timeline::tool_activity(tool),
                Pending::Dialog { request, .. } => request.title.clone().unwrap_or_default(),
            });
        }
        if !self.is_running() {
            return None;
        }
        self.items.iter().rev().find_map(|item| match &item.kind {
            ItemKind::Tool(tool) if matches!(tool.state, ToolState::Running | ToolState::Pending) => {
                Some(crate::timeline::tool_activity(tool))
            }
            _ => None,
        })
    }

    pub fn is_running(&self) -> bool {
        self.running || self.starting
    }

    pub fn has_process(&self) -> bool {
        self.client.is_some()
    }

    // -----------------------------------------------------------------------
    // Commands from the UI
    // -----------------------------------------------------------------------

    /// Send composer text. While a run is active the text steers it, or waits
    /// for the run to finish when `follow_up` is set.
    pub fn submit(&mut self, text: String, follow_up: bool, cx: &mut Context<Self>) {
        let client = match self.ensure_client(cx) {
            Ok(client) => client,
            Err(error) => {
                self.push_notice(error, Tone::Error, cx);
                self.finish_frame(cx);
                return;
            }
        };
        let streaming_behavior = self.is_running().then_some(if follow_up {
            StreamingBehavior::FollowUp
        } else {
            StreamingBehavior::Steer
        });
        if self.items.is_empty() && self.file.is_none() {
            self.title = store::first_line(&text).into();
        }
        let setup = std::mem::take(&mut self.pending_setup);
        if streaming_behavior.is_none() {
            self.starting = true;
            self.live = Some(LiveTurn::new());
        }
        cx.emit(SessionEvent::Updated);
        cx.notify();

        cx.spawn(async move |this, cx| {
            for command in setup {
                if let Err(error) = client.request(command).await {
                    log::warn!("applying session settings failed: {error}");
                }
            }
            let prompt = Command::Prompt { message: text, images: Vec::new(), streaming_behavior };
            let result = client.request(prompt).await;
            this.update(cx, |this, cx| {
                this.starting = false;
                match result {
                    Ok(data) if data.get("disposition").and_then(Value::as_str) == Some("started") => {
                        this.running = true;
                    }
                    Ok(_) => {}
                    Err(error) => this.push_notice(format!("发送失败：{error}"), Tone::Error, cx),
                }
                this.finish_frame(cx);
                cx.emit(SessionEvent::Updated);
                cx.notify();
            })
            .ok();
            Self::refresh_state(&this, &client, cx).await;
        })
        .detach();
    }

    /// Stop the run. Queued messages come back to the composer.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        for item in &mut self.items {
            if let ItemKind::Tool(tool) = &mut item.kind
                && let Some(request) = tool.approval_request.take()
            {
                let _ = client.respond_ui(&ExtensionUiResponse { id: request, answer: UiAnswer::Cancelled { cancelled: true } });
                tool.state = ToolState::Stopped;
                tool.approval = Some(ApprovalOutcome::Cancelled);
            }
            if let ItemKind::Dialog { request, answer: answer @ None, .. } = &mut item.kind {
                let _ = client.respond_ui(&ExtensionUiResponse { id: request.id.clone(), answer: UiAnswer::Cancelled { cancelled: true } });
                *answer = Some(DialogAnswer::Cancelled);
            }
        }
        self.changed_rows.extend(0..self.items.len());
        self.finish_frame(cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let queued: Option<QueueContents> = client.request_as(Command::ClearQueue).await.ok();
            if let Err(error) = client.request(Command::Abort).await {
                log::warn!("abort failed: {error}");
            }
            let restored: Vec<String> = queued.into_iter().flat_map(|q| q.steering.into_iter().chain(q.follow_up)).collect();
            if !restored.is_empty() {
                this.update(cx, |_, cx| cx.emit(SessionEvent::RestoreDraft(restored.join("\n\n")))).ok();
            }
        })
        .detach();
    }

    /// Answer an approval request. `edited` replaces the command the agent
    /// proposed. `reason` tells the agent why the user declined.
    pub fn answer_approval(&mut self, item_id: u64, choice: ApprovalChoice, edited: Option<String>, reason: String, cx: &mut Context<Self>) {
        let Some(index) = self.index_of(item_id) else {
            return;
        };
        let ItemKind::Tool(tool) = &mut self.items[index].kind else {
            return;
        };
        let (Some(client), Some(request)) = (self.client.clone(), tool.approval_request.take()) else {
            return;
        };
        let reason = reason.trim().to_string();
        let mut value = serde_json::json!({ "choice": choice.as_value() });
        if let Some(command) = &edited {
            value["command"] = Value::String(command.clone());
            tool.args["command"] = Value::String(command.clone());
        }
        if choice == ApprovalChoice::Deny && !reason.is_empty() {
            value["reason"] = Value::String(reason.clone());
        }
        let answer = UiAnswer::Value { value: value.to_string() };
        if let Err(error) = client.respond_ui(&ExtensionUiResponse { id: request, answer }) {
            log::warn!("approval response failed: {error}");
        }
        tool.state = if choice == ApprovalChoice::Deny { ToolState::Denied } else { ToolState::Running };
        tool.approval = Some(match choice {
            ApprovalChoice::Allow => ApprovalOutcome::Allowed { always: false, edited },
            ApprovalChoice::AllowForSession => ApprovalOutcome::Allowed { always: true, edited },
            ApprovalChoice::Deny => ApprovalOutcome::Denied { reason },
        });
        self.changed_rows.insert(index);
        self.finish_frame(cx);
        cx.emit(SessionEvent::Updated);
        cx.notify();
    }

    pub fn answer_dialog(&mut self, item_id: u64, response: UiAnswer, shown: DialogAnswer, cx: &mut Context<Self>) {
        let Some(index) = self.index_of(item_id) else {
            return;
        };
        let ItemKind::Dialog { request, answer, .. } = &mut self.items[index].kind else {
            return;
        };
        if answer.is_some() {
            return;
        }
        if let Some(client) = &self.client {
            let _ = client.respond_ui(&ExtensionUiResponse { id: request.id.clone(), answer: response });
        }
        *answer = Some(shown);
        self.changed_rows.insert(index);
        self.finish_frame(cx);
        cx.emit(SessionEvent::Updated);
        cx.notify();
    }

    /// pi resolves timed-out dialogs on its own. Mark them so the panel closes.
    pub fn expire_dialogs(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let mut expired = false;
        for (index, item) in self.items.iter_mut().enumerate() {
            if let ItemKind::Dialog { answer: answer @ None, deadline: Some(deadline), .. } = &mut item.kind
                && *deadline <= now
            {
                *answer = Some(DialogAnswer::TimedOut);
                self.changed_rows.insert(index);
                expired = true;
            }
        }
        if expired {
            self.finish_frame(cx);
            cx.emit(SessionEvent::Updated);
            cx.notify();
        }
    }

    pub fn compact(&mut self, instructions: String, cx: &mut Context<Self>) {
        let instructions = instructions.trim().to_string();
        let command = Command::Compact { custom_instructions: (!instructions.is_empty()).then_some(instructions) };
        self.run_command(command, "压缩上下文", cx);
    }

    pub fn set_auto_compaction(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.auto_compaction = enabled;
        self.send_setting(Command::SetAutoCompaction { enabled }, cx);
    }

    /// Duplicate this conversation into a new session file and keep working in the copy.
    pub fn clone_session(&mut self, cx: &mut Context<Self>) {
        self.run_command(Command::Clone, "复制会话", cx);
    }

    pub fn export_html(&mut self, cx: &mut Context<Self>) {
        self.run_command(Command::ExportHtml, "导出 HTML", cx);
    }

    /// Send a one-off command, starting pi if needed, and report the result.
    fn run_command(&mut self, command: Command, what: &'static str, cx: &mut Context<Self>) {
        let client = match self.ensure_client(cx) {
            Ok(client) => client,
            Err(error) => {
                cx.emit(SessionEvent::Notify(error.into()));
                return;
            }
        };
        let is_clone = matches!(command, Command::Clone);
        cx.spawn(async move |this, cx| {
            let result = client.request(command).await;
            this.update(cx, |this, cx| {
                let message = match result {
                    Ok(data) => match data.get("path").and_then(Value::as_str) {
                        Some(path) => format!("已导出到 {path}"),
                        None if is_clone => {
                            this.title = format!("{} 副本", this.title).into();
                            format!("已{what}，接下来在副本里继续")
                        }
                        None => format!("已{what}"),
                    },
                    Err(error) => format!("{what}失败：{error}"),
                };
                cx.emit(SessionEvent::Notify(message.into()));
                cx.emit(SessionEvent::Updated);
            })
            .ok();
            Self::refresh_state(&this, &client, cx).await;
        })
        .detach();
    }

    pub fn toggle_expanded(&mut self, item_id: u64, cx: &mut Context<Self>) {
        let Some(index) = self.index_of(item_id) else {
            return;
        };
        match &mut self.items[index].kind {
            ItemKind::Tool(tool) => tool.expanded = !tool.expanded,
            ItemKind::Thinking { expanded, .. } => *expanded = !*expanded,
            _ => return,
        }
        self.items[index].toggled = Some(Instant::now());
        self.changed_rows.insert(index);
        self.finish_frame(cx);
        cx.notify();
    }

    pub fn set_model(&mut self, model: Model, cx: &mut Context<Self>) {
        let command = Command::SetModel { provider: model.provider.clone(), model_id: model.id.clone() };
        self.model = Some(model);
        self.send_setting(command, cx);
    }

    pub fn set_thinking(&mut self, level: ThinkingLevel, cx: &mut Context<Self>) {
        self.thinking = level;
        self.send_setting(Command::SetThinkingLevel { level }, cx);
    }

    pub fn set_approval(&mut self, mode: ApprovalMode, cx: &mut Context<Self>) {
        self.approval = mode;
        // Without a process the mode goes in through the environment at start.
        if let Some(client) = self.client.clone() {
            let streaming_behavior = self.is_running().then_some(StreamingBehavior::Steer);
            let message = format!("/peregrine-approval {}", mode.as_arg());
            cx.background_spawn(async move {
                let _ = client.request(Command::Prompt { message, images: Vec::new(), streaming_behavior }).await;
            })
            .detach();
        }
        cx.notify();
    }

    /// Stop the pi process when nothing is happening in this session.
    pub fn release_if_idle(&mut self, cx: &mut Context<Self>) {
        if self.status() != Status::Idle {
            return;
        }
        let Some(client) = self.client.take() else {
            return;
        };
        self._io_task = None;
        cx.background_spawn(async move { client.shutdown(Duration::from_secs(2)) }).detach();
        cx.emit(SessionEvent::Updated);
    }

    fn send_setting(&mut self, command: Command, cx: &mut Context<Self>) {
        match self.client.clone() {
            Some(client) => cx
                .background_spawn(async move {
                    if let Err(error) = client.request(command).await {
                        log::warn!("setting failed: {error}");
                    }
                })
                .detach(),
            None => {
                let kind = std::mem::discriminant(&command);
                self.pending_setup.retain(|pending| std::mem::discriminant(pending) != kind);
                self.pending_setup.push(command);
            }
        }
        cx.notify();
    }

    fn ensure_client(&mut self, cx: &mut Context<Self>) -> Result<PiClient, String> {
        if let Some(client) = &self.client {
            return Ok(client.clone());
        }
        let host = cx.global::<PiHost>();
        let config = host
            .config(&self.cwd, self.file.as_deref(), self.approval)
            .ok_or("找不到 pi。运行 script/fetch-pi.sh 下载，或设置 PEREGRINE_PI_BIN。")?;
        let (client, incoming) = PiClient::spawn(&config).map_err(|error| format!("启动 pi 失败：{error}"))?;

        self._io_task = Some(cx.spawn(async move |this, cx| {
            while let Ok(first) = incoming.recv().await {
                let mut batch = vec![first];
                while let Ok(next) = incoming.try_recv() {
                    batch.push(next);
                }
                let applied = this.update(cx, |this, cx| {
                    for message in batch {
                        this.handle_incoming(message, cx);
                    }
                    this.finish_frame(cx);
                    cx.notify();
                });
                if applied.is_err() {
                    break;
                }
                cx.background_executor().timer(FRAME).await;
            }
        }));
        self.client = Some(client.clone());
        Ok(client)
    }

    async fn refresh_state(this: &gpui_kit::WeakEntity<Self>, client: &PiClient, cx: &mut gpui_kit::AsyncApp) {
        let state: Option<SessionState> = client.request_as(Command::GetState).await.ok();
        let stats: Option<SessionStats> = client.request_as(Command::GetSessionStats).await.ok();
        this.update(cx, |this, cx| {
            if let Some(state) = state {
                if let Some(file) = state.session_file {
                    this.file = Some(PathBuf::from(file));
                }
                if let Some(name) = state.session_name {
                    this.title = name.into();
                }
                this.model = state.model.filter(Model::is_configured).or(this.model.take());
                this.thinking = state.thinking_level;
                this.auto_compaction = state.auto_compaction_enabled;
            }
            if let Some(stats) = stats {
                this.context_percent = stats.context_usage.as_ref().and_then(|usage| usage.percent);
                this.stats = Some(stats);
            }
            cx.emit(SessionEvent::Updated);
            cx.notify();
        })
        .ok();
    }

    // -----------------------------------------------------------------------
    // Incoming events
    // -----------------------------------------------------------------------

    fn handle_incoming(&mut self, message: Incoming, cx: &mut Context<Self>) {
        match message {
            Incoming::Event(Event::MessageUpdate { event, usage }) => {
                if let (Some(live), Some(usage)) = (&mut self.live, usage) {
                    live.message_output = usage.output;
                }
                self.handle_stream(event, cx)
            }
            Incoming::Event(event) => {
                self.flush_text(cx);
                self.handle_event(event, cx);
            }
            Incoming::UiRequest(request) => {
                self.flush_text(cx);
                self.handle_ui_request(request, cx);
            }
            Incoming::Unknown(_) => {}
            Incoming::Log(line) => log::debug!("pi: {line}"),
            Incoming::Exited(code) => {
                self.flush_text(cx);
                self.client = None;
                self._io_task = None;
                if self.is_running() {
                    self.push_notice(format!("pi 意外退出（退出码 {code:?}）"), Tone::Error, cx);
                }
                self.running = false;
                self.starting = false;
                self.settle_open_tools();
                self.end_turn();
                cx.emit(SessionEvent::Updated);
            }
        }
    }

    fn end_turn(&mut self) {
        if let Some(live) = self.live.take() {
            self.last_turn = Some(live.summary());
        }
    }

    fn handle_event(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::AgentStart => {
                self.running = true;
                self.starting = false;
                if self.live.is_none() {
                    self.live = Some(LiveTurn::new());
                }
                cx.emit(SessionEvent::Updated);
            }
            Event::AgentSettled { aborted } => {
                self.running = false;
                self.streaming_blocks.clear();
                self.settle_open_tools();
                self.end_turn();
                if aborted {
                    self.push_notice("已停止".to_string(), Tone::Info, cx);
                } else {
                    cx.emit(SessionEvent::Finished);
                }
                cx.emit(SessionEvent::FilesMayHaveChanged);
                cx.emit(SessionEvent::Updated);
                if let Some(client) = self.client.clone() {
                    cx.spawn(async move |this, cx| Self::refresh_state(&this, &client, cx).await).detach();
                }
            }
            Event::MessageStart { message } => match message.role.as_str() {
                "user" => {
                    let text = message.content.plain_text();
                    self.push(ItemKind::User(text.into()), cx);
                }
                "assistant" => self.streaming_blocks.clear(),
                _ => {}
            },
            Event::MessageEnd { message } if message.role == "assistant" => {
                if let Some(live) = &mut self.live {
                    live.message_finished(message.usage.as_ref());
                }
                self.finish_assistant(&message, cx);
                self.streaming_blocks.clear();
            }
            Event::ToolExecutionStart { tool_call_id, tool_name, args } => {
                let index = self.tool_item(&tool_call_id, &tool_name, cx);
                if let ItemKind::Tool(tool) = &mut self.items[index].kind {
                    tool.args = args;
                    if tool.state == ToolState::Pending {
                        tool.state = ToolState::Running;
                    }
                }
                self.changed_rows.insert(index);
            }
            Event::ToolExecutionUpdate { tool_call_id, partial_result } => {
                if let (Some(&index), Some(result)) = (self.tool_items.get(&tool_call_id), partial_result)
                    && let ItemKind::Tool(tool) = &mut self.items[index].kind
                {
                    tool.output = tail(result.content.plain_text());
                    self.changed_rows.insert(index);
                }
            }
            Event::ToolExecutionEnd { tool_call_id, tool_name, result, is_error, duration_ms } => {
                let index = self.tool_item(&tool_call_id, &tool_name, cx);
                if let ItemKind::Tool(tool) = &mut self.items[index].kind {
                    if let Some(result) = result {
                        tool.output = tail(result.content.plain_text());
                    }
                    tool.duration_ms = duration_ms;
                    tool.approval_request = None;
                    tool.state = match (tool.state, is_error) {
                        (ToolState::Denied, _) => ToolState::Denied,
                        (_, true) => ToolState::Failed,
                        (_, false) => ToolState::Done,
                    };
                }
                self.changed_rows.insert(index);
                if matches!(tool_name.as_str(), "edit" | "write" | "bash") {
                    cx.emit(SessionEvent::FilesMayHaveChanged);
                }
            }
            Event::QueueUpdate { steering, follow_up } => {
                self.queue = QueueContents { steering, follow_up };
            }
            Event::SessionInfoChanged { name: Some(name) } => {
                self.title = name.into();
                cx.emit(SessionEvent::Updated);
            }
            Event::ThinkingLevelChanged { level } => self.thinking = level,
            Event::CompactionStart { .. } => self.push_notice("正在压缩上下文…".to_string(), Tone::Info, cx),
            Event::CompactionEnd { error_message: Some(error), .. } => {
                self.push_notice(format!("压缩上下文失败：{error}"), Tone::Error, cx)
            }
            Event::CompactionEnd { aborted: false, .. } => {
                self.push_notice("更早的对话已压缩为摘要".to_string(), Tone::Info, cx);
                if let Some(client) = self.client.clone() {
                    cx.spawn(async move |this, cx| Self::refresh_state(&this, &client, cx).await).detach();
                }
            }
            Event::AutoRetryStart { attempt, max_attempts, error_message } => self.push_notice(
                format!("请求失败，正在重试（{attempt}/{max_attempts}）：{}", error_message.unwrap_or_default()),
                Tone::Warning,
                cx,
            ),
            Event::AutoRetryEnd { success: false, final_error } => {
                self.push_notice(format!("重试失败：{}", final_error.unwrap_or_default()), Tone::Error, cx)
            }
            Event::ExtensionError { extension_path, error } => {
                self.push_notice(format!("扩展出错 {extension_path}：{error}"), Tone::Error, cx)
            }
            _ => {}
        }
    }

    fn handle_stream(&mut self, event: AssistantMessageEvent, cx: &mut Context<Self>) {
        if let Some(live) = &mut self.live {
            match &event {
                AssistantMessageEvent::TextDelta { delta, .. } | AssistantMessageEvent::ThinkingDelta { delta, .. } => {
                    live.token_arrived();
                    live.message_chars += delta.chars().count();
                }
                AssistantMessageEvent::ToolCallStart { .. } => live.token_arrived(),
                _ => {}
            }
        }
        match event {
            AssistantMessageEvent::TextDelta { content_index, delta } => {
                let index = self.stream_item(content_index, cx, |cx| ItemKind::Text(markdown("", cx)));
                self.pending_text.entry(index).or_default().push_str(&delta);
            }
            AssistantMessageEvent::ThinkingDelta { content_index, delta } => {
                let index =
                    self.stream_item(content_index, cx, |_| ItemKind::Thinking { text: String::new(), expanded: false });
                self.pending_text.entry(index).or_default().push_str(&delta);
            }
            AssistantMessageEvent::ToolCallStart { content_index, id, tool_name } => {
                let index = self.tool_item(&id, &tool_name, cx);
                self.streaming_blocks.insert(content_index, index);
            }
            _ => {}
        }
    }

    fn handle_ui_request(&mut self, request: ExtensionUiRequest, cx: &mut Context<Self>) {
        let approval_call = request.title.as_deref().and_then(|title| title.strip_prefix(APPROVAL_PREFIX));
        if let Some(call_id) = approval_call {
            let index = self.tool_item(call_id, "", cx);
            if let ItemKind::Tool(tool) = &mut self.items[index].kind {
                tool.state = ToolState::AwaitingApproval;
                tool.approval_request = Some(request.id);
            }
            self.changed_rows.insert(index);
            cx.emit(SessionEvent::Updated);
            return;
        }
        match request.method.as_str() {
            "notify" => cx.emit(SessionEvent::Notify(request.message.unwrap_or_default().into())),
            _ if request.expects_response() => {
                let deadline = request.timeout.map(|ms| Instant::now() + Duration::from_millis(ms));
                self.push(ItemKind::Dialog { request, answer: None, deadline }, cx);
                cx.emit(SessionEvent::Updated);
            }
            _ => {}
        }
    }

    /// Replace streamed content with the authoritative final message.
    fn finish_assistant(&mut self, message: &AgentMessage, cx: &mut Context<Self>) {
        for (content_index, block) in message.content.blocks().iter().enumerate() {
            match block {
                ContentBlock::Text { text } if !text.is_empty() => {
                    let index = self.stream_item(content_index, cx, |cx| ItemKind::Text(markdown("", cx)));
                    if let ItemKind::Text(state) = &self.items[index].kind {
                        state.update(cx, |state, cx| state.set_text(text, cx));
                    }
                }
                ContentBlock::Thinking { thinking } if !thinking.is_empty() => {
                    let index =
                        self.stream_item(content_index, cx, |_| ItemKind::Thinking { text: String::new(), expanded: false });
                    if let ItemKind::Thinking { text, .. } = &mut self.items[index].kind {
                        text.clone_from(thinking);
                    }
                    self.changed_rows.insert(index);
                }
                ContentBlock::ToolCall { id, name, arguments } => {
                    let index = self.tool_item(id, name, cx);
                    if let ItemKind::Tool(tool) = &mut self.items[index].kind {
                        tool.args = arguments.clone();
                    }
                    self.changed_rows.insert(index);
                }
                _ => {}
            }
        }
        if message.stop_reason.as_deref() == Some("error") {
            let error = message.error_message.clone().unwrap_or_else(|| "未知错误".to_string());
            self.push_notice(error, Tone::Error, cx);
        }
    }

    fn show_history(&mut self, messages: Vec<AgentMessage>, cx: &mut Context<Self>) {
        let first_new = self.items.len();
        // Totals of the last turn, so the status line has numbers for a reopened conversation.
        let mut turn = HistoryTurn::default();
        for message in messages {
            match message.role.as_str() {
                "user" => {
                    let text = message.content.plain_text();
                    self.push(ItemKind::User(text.into()), cx);
                    turn = HistoryTurn { started: message.timestamp, ..HistoryTurn::default() };
                }
                "assistant" => {
                    turn.add(&message);
                    self.streaming_blocks.clear();
                    self.finish_assistant(&message, cx);
                    for &index in self.streaming_blocks.values() {
                        if let ItemKind::Tool(tool) = &mut self.items[index].kind {
                            tool.state = ToolState::Done;
                        }
                    }
                    if message.stop_reason.as_deref() == Some("aborted") {
                        self.push_notice("已停止".to_string(), Tone::Info, cx);
                    }
                }
                "toolResult" => {
                    if let Some(&index) = message.tool_call_id.as_ref().and_then(|id| self.tool_items.get(id))
                        && let ItemKind::Tool(tool) = &mut self.items[index].kind
                    {
                        tool.output = tail(message.content.plain_text());
                        tool.state = if message.is_error { ToolState::Failed } else { ToolState::Done };
                        tool.duration_ms = message.duration_ms;
                    }
                }
                "bashExecution" => {
                    let call_id = format!("user-bash-{}", self.next_item_id);
                    let index = self.tool_item(&call_id, "bash", cx);
                    if let ItemKind::Tool(tool) = &mut self.items[index].kind {
                        tool.args = serde_json::json!({ "command": message.command.unwrap_or_default() });
                        tool.output = tail(message.output.unwrap_or_default());
                        tool.state = if message.exit_code.unwrap_or(0) == 0 { ToolState::Done } else { ToolState::Failed };
                    }
                }
                "compactionSummary" | "branchSummary" => {
                    self.push_notice("更早的对话已压缩为摘要".to_string(), Tone::Info, cx)
                }
                _ => {}
            }
        }
        self.streaming_blocks.clear();
        self.last_turn = turn.summary();
        // History appears as a whole, without the entrance new items get.
        for item in &mut self.items[first_new..] {
            item.born = None;
        }
    }

    // -----------------------------------------------------------------------
    // Timeline bookkeeping
    // -----------------------------------------------------------------------

    fn push(&mut self, kind: ItemKind, cx: &mut Context<Self>) -> usize {
        let id = self.next_item_id;
        self.next_item_id += 1;
        if let ItemKind::Text(state) = &kind {
            // Markdown parses in the background, so its row height changes later.
            let subscription = cx.observe(state, move |this, _, cx| {
                if let Some(index) = this.index_of(id) {
                    this.scroller.update(cx, |scroller, cx| {
                        scroller.remeasure_items(index..index + 1, cx);
                    });
                }
            });
            self._subscriptions.push(subscription);
        }
        self.items.push(Item { id, kind, born: Some(Instant::now()), toggled: None });
        self.appended_rows += 1;
        self.items.len() - 1
    }

    fn push_notice(&mut self, text: String, tone: Tone, cx: &mut Context<Self>) {
        self.push(ItemKind::Notice { text: text.into(), tone }, cx);
    }

    fn stream_item(
        &mut self,
        content_index: usize,
        cx: &mut Context<Self>,
        create: impl FnOnce(&mut Context<Self>) -> ItemKind,
    ) -> usize {
        if let Some(&index) = self.streaming_blocks.get(&content_index) {
            return index;
        }
        let kind = create(cx);
        let index = self.push(kind, cx);
        self.streaming_blocks.insert(content_index, index);
        index
    }

    fn tool_item(&mut self, call_id: &str, name: &str, cx: &mut Context<Self>) -> usize {
        if let Some(&index) = self.tool_items.get(call_id) {
            if let ItemKind::Tool(tool) = &mut self.items[index].kind
                && tool.name.is_empty()
            {
                tool.name = name.to_string();
            }
            return index;
        }
        let card = ToolCard {
            name: name.to_string(),
            args: Value::Null,
            output: String::new(),
            state: ToolState::Pending,
            duration_ms: None,
            expanded: false,
            approval: None,
            approval_request: None,
        };
        let index = self.push(ItemKind::Tool(card), cx);
        // Consecutive reads and edits are drawn as one step on the first row of the run.
        if let Some(head) = crate::timeline::group_head(&self.items, index)
            && head != index
        {
            self.changed_rows.insert(head);
        }
        self.tool_items.insert(call_id.to_string(), index);
        index
    }

    fn settle_open_tools(&mut self) {
        for (index, item) in self.items.iter_mut().enumerate() {
            if let ItemKind::Tool(tool) = &mut item.kind
                && matches!(tool.state, ToolState::Pending | ToolState::Running | ToolState::AwaitingApproval)
            {
                tool.state = ToolState::Stopped;
                tool.approval_request = None;
                self.changed_rows.insert(index);
            }
        }
    }

    fn flush_text(&mut self, cx: &mut Context<Self>) {
        for (index, delta) in self.pending_text.drain() {
            match &mut self.items[index].kind {
                ItemKind::Text(state) => state.update(cx, |state, cx| state.push_str(&delta, cx)),
                ItemKind::Thinking { text, .. } => text.push_str(&delta),
                _ => {}
            }
            self.changed_rows.insert(index);
        }
    }

    /// Apply this frame's text and tell the virtual list what changed.
    fn finish_frame(&mut self, cx: &mut Context<Self>) {
        self.flush_text(cx);
        let appended = std::mem::take(&mut self.appended_rows);
        let first_new_row = self.items.len() - appended;
        let changed: Vec<usize> =
            std::mem::take(&mut self.changed_rows).into_iter().filter(|&row| row < first_new_row).collect();
        self.scroller.update(cx, |scroller, cx| {
            if appended > 0 {
                scroller.append(appended, cx);
            }
            if let (Some(&first), Some(&last)) = (changed.first(), changed.last()) {
                scroller.remeasure_items(first..last + 1, cx);
            }
        });
    }

    pub fn index_of(&self, item_id: u64) -> Option<usize> {
        self.items.binary_search_by_key(&item_id, |item| item.id).ok()
    }
}

fn markdown(text: &str, cx: &mut Context<Session>) -> Entity<TextViewState> {
    cx.new(|cx| TextViewState::markdown(text, cx))
}

fn tail(mut text: String) -> String {
    if text.len() > MAX_TOOL_OUTPUT {
        let mut cut = text.len() - MAX_TOOL_OUTPUT;
        while !text.is_char_boundary(cut) {
            cut += 1;
        }
        text.replace_range(..cut, "…\n");
    }
    text
}
