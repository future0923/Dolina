//! `PiDriver`: pi's RPC frames in, chat items out. It does no I/O; see
//! `agent_core::ChatDriver`.
//!
//! Approvals come from Dolina's pi extension as a `select` dialog titled
//! `dolina-approval:<toolCallId>`, and attach to that tool's item. Other
//! extension dialogs become questions.

mod subagents;

use std::collections::HashMap;
use std::mem::discriminant;

use agent_core::text::{MAX_TOOL_OUTPUT, first_line, tail};
use agent_core::{
    Activity, Answer, ApprovalChoice, ApprovalOutcome, ChatDriver, ChatItem, ChatOption, ChatState, DriverOptions, ItemChange,
    ItemKind, Level, LiveTurn, PermissionMode, Question, QuestionAnswer, QuestionKind, Record, Rejection, ReplyUsage,
    CommandEnd, SessionCommand, Signal, Tool, ToolStatus, TurnSummary, UserMessage,
};
use serde::Deserialize as _;
use serde_json::{Value, json};

use crate::protocol::{
    AgentMessage, AssistantMessageEvent, Command, ContentBlock, Event, ExtensionUiRequest, ExtensionUiResponse, Frame,
    QueueContents, Response, SessionState, SessionStats, StreamingBehavior, UiAnswer, Usage, available_commands, parse_frame,
};

const APPROVAL_PREFIX: &str = "dolina-approval:";
const CONTROL_PREFIX: &str = "dolina-command:";
const RESULT_PREFIX: &str = "dolina-result:";
/// The extension command that switches the permission mode of a running pi.
const MODE_COMMAND: &str = "/dolina-approval ";

/// What an outgoing request was, to read its response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Request {
    Prompt,
    ModeCommand,
    State,
    Commands,
    Stats { compaction: Option<(Option<u64>, bool)> },
    ClearQueue,
    Abort,
    Setting { model: bool },
    Compact,
    Fork,
    ExportHtml,
    Other,
}

/// The value Dolina's extension reads from `DOLINA_APPROVAL` and its mode command.
pub fn mode_arg(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::ReadOnly | PermissionMode::Plan => "read",
        PermissionMode::Ask | PermissionMode::Auto => "ask",
        PermissionMode::AcceptEdits => "edits",
        PermissionMode::Bypass => "full",
    }
}

pub struct PiDriver {
    items: Vec<ChatItem>,
    state: ChatState,
    changes: Vec<ItemChange>,
    signals: Vec<Signal>,
    next_item: u64,
    next_request: u64,
    requests: HashMap<String, Request>,
    pending_prompts: std::collections::BTreeMap<String, String>,
    // RPC acknowledgement and message_start can arrive in either order.
    prompt_echo: Option<(String, String)>,
    native_prompts: HashMap<u64, String>,
    connected: bool,
    running: bool,
    /// A prompt was sent and pi has not confirmed a run yet.
    starting: bool,
    /// Settings chosen while no process was running, sent once one starts.
    setup: Vec<ChatOption>,
    /// The model and usage should be asked again.
    refresh_owed: bool,
    commands_requested: bool,
    model_confirmation_owed: bool,
    compaction_before: Option<u64>,
    compaction_auto: bool,
    compaction_finished: Option<(Option<u64>, bool)>,
    /// Content index of the streaming assistant message -> item index.
    streaming_blocks: HashMap<usize, usize>,
    tool_items: HashMap<String, usize>,
    subagents: subagents::Subagents,
    command_handles: HashMap<u64, String>,
    command_ends: HashMap<u64, CommandEnd>,
}

impl PiDriver {
    pub fn new(options: DriverOptions) -> Self {
        let mut state = ChatState::new(options.mode);
        state.title = options.title;
        state.session_ref = options.resume;
        PiDriver {
            items: Vec::new(),
            state,
            changes: Vec::new(),
            signals: Vec::new(),
            next_item: 0,
            next_request: 1,
            requests: HashMap::new(),
            pending_prompts: std::collections::BTreeMap::new(),
            prompt_echo: None,
            native_prompts: HashMap::new(),
            connected: false,
            running: false,
            starting: false,
            setup: Vec::new(),
            refresh_owed: false,
            commands_requested: false,
            model_confirmation_owed: false,
            compaction_before: None,
            compaction_auto: false,
            compaction_finished: None,
            streaming_blocks: HashMap::new(),
            tool_items: HashMap::new(),
            subagents: Default::default(),
            command_handles: HashMap::new(),
            command_ends: HashMap::new(),
        }
    }

    // -----------------------------------------------------------------------
    // Frames out
    // -----------------------------------------------------------------------

    /// Commands as frames, numbered after the last request sent.
    fn frames(&self, commands: Vec<Command>) -> Vec<Value> {
        commands
            .into_iter()
            .enumerate()
            .map(|(offset, command)| {
                let mut frame = serde_json::to_value(&command).expect("pi commands serialize");
                frame["id"] = Value::String(format!("p{}", self.next_request + offset as u64));
                frame
            })
            .collect()
    }

    fn ui_response(id: &str, answer: UiAnswer) -> Value {
        serde_json::to_value(ExtensionUiResponse { id: id.to_string(), answer }).expect("pi responses serialize")
    }

    fn not_running() -> Rejection {
        Rejection("pi 没有在运行".to_string())
    }

    fn in_turn(&self) -> bool {
        self.running || self.starting
    }

    // -----------------------------------------------------------------------
    // Items
    // -----------------------------------------------------------------------

    fn push(&mut self, kind: ItemKind) -> usize {
        let id = self.next_item;
        self.next_item += 1;
        self.items.push(ChatItem { id, revision: 0, sent_at: None, kind });
        self.changes.push(ItemChange::Added(id));
        self.items.len() - 1
    }

    fn touch(&mut self, index: usize) {
        let item = &mut self.items[index];
        item.revision += 1;
        let change = ItemChange::Updated(item.id);
        if self.changes.last() != Some(&change) {
            self.changes.push(change);
        }
    }

    fn notice(&mut self, level: Level, text: String) {
        self.push(ItemKind::Notice { level, text });
    }

    fn push_user(&mut self, message: &AgentMessage, original: Option<String>) {
        let mut text = message.content.plain_text();
        // Only a suffix beyond the complete local submission belongs to Dolina.
        // A heading pasted by the user, even in an external turn, is ordinary text.
        if let Some(original) = original
            && text.strip_prefix(&original).and_then(|s| s.strip_prefix("\n\n"))
                .is_some_and(|s| s.starts_with(agent_core::REFERENCE_HEADER))
        {
            self.native_prompts.insert(self.next_item, std::mem::replace(&mut text, original));
        }
        let index = self.push(ItemKind::User { text });
        self.items[index].sent_at = message.timestamp;
    }

    fn push_recovered(&mut self, mut kind: ItemKind) {
        match &mut kind {
            ItemKind::Assistant { streaming, .. } | ItemKind::Reasoning { streaming, .. } => *streaming = false,
            ItemKind::Question(question) if question.answer.is_none() => question.answer = Some(QuestionAnswer::Cancelled),
            _ => {}
        }
        let index = self.push(kind);
        if let ItemKind::Tool(tool) = &self.items[index].kind {
            self.tool_items.insert(tool.call_id.clone(), index);
        }
    }

    fn tool_mut(&mut self, index: usize) -> Option<&mut Tool> {
        match &mut self.items[index].kind {
            ItemKind::Tool(tool) => Some(tool),
            _ => None,
        }
    }

    fn stream_item(&mut self, content_index: usize, create: impl FnOnce() -> ItemKind) -> usize {
        if let Some(&index) = self.streaming_blocks.get(&content_index) {
            return index;
        }
        let index = self.push(create());
        self.streaming_blocks.insert(content_index, index);
        index
    }

    fn tool_item(&mut self, call_id: &str, name: &str) -> usize {
        if let Some(&index) = self.tool_items.get(call_id) {
            if let Some(tool) = self.tool_mut(index)
                && tool.name.is_empty()
                && !name.is_empty()
            {
                tool.name = name.to_string();
                self.touch(index);
            }
            return index;
        }
        let index = self.push(ItemKind::Tool(Tool {
            call_id: call_id.to_string(),
            name: name.to_string(),
            input: Value::Null,
            output: String::new(),
            status: ToolStatus::Pending,
            duration_ms: None,
            kind: None,
            locations: vec![],
            diffs: vec![],
            approval_request: None,
            approval_prompt: None,
            approval: None,
        }));
        self.tool_items.insert(call_id.to_string(), index);
        index
    }

    fn begin_tool(&mut self, call_id: &str, name: &str) -> usize {
        if let Some(&index) = self.tool_items.get(call_id)
            && matches!(&self.items[index].kind, ItemKind::Tool(t) if matches!(t.status,
                ToolStatus::Failed | ToolStatus::Done | ToolStatus::Stopped | ToolStatus::Denied))
        {
            self.tool_items.remove(call_id);
        }
        self.tool_item(call_id, name)
    }

    fn approval_index(&self, request_id: &str) -> Option<usize> {
        self.items.iter().position(|item| {
            matches!(&item.kind, ItemKind::Tool(tool) if tool.approval_request.as_deref() == Some(request_id))
        })
    }

    fn open_question_index(&self, request_id: &str) -> Option<usize> {
        self.items.iter().position(|item| {
            matches!(&item.kind, ItemKind::Question(question) if question.request_id == request_id && question.answer.is_none())
        })
    }

    fn settle_open_tools(&mut self) {
        self.command_handles.clear();
        for index in 0..self.items.len() {
            if self.subagents.background.contains(&index) { continue; }
            if let Some(tool) = self.tool_mut(index)
                && matches!(tool.status, ToolStatus::Pending | ToolStatus::Running | ToolStatus::AwaitingApproval)
            {
                tool.status = ToolStatus::Stopped;
                tool.approval_request = None;
                self.touch(index);
            }
        }
    }

    fn end_turn(&mut self, at: u64) {
        if let Some(live) = self.state.live.take() {
            self.state.finish_turn(&self.items, live.summary(at));
        }
    }

    // -----------------------------------------------------------------------
    // Records in
    // -----------------------------------------------------------------------

    fn sent(&mut self, at: u64, frame: &Value) {
        let kind = frame.get("type").and_then(Value::as_str).unwrap_or_default();
        let id = frame.get("id").and_then(Value::as_str);
        if let Some(number) = id.and_then(|id| id.strip_prefix('p')).and_then(|number| number.parse::<u64>().ok()) {
            self.next_request = self.next_request.max(number + 1);
        }
        let request = match kind {
            "prompt" => {
                let message = frame.get("message").and_then(Value::as_str).unwrap_or_default();
                if message.starts_with(MODE_COMMAND) {
                    Request::ModeCommand
                } else {
                    if let Some(id) = id {
                        self.pending_prompts.insert(id.to_owned(), message.to_owned());
                        if frame["streamingBehavior"].is_null() {
                            self.prompt_echo = Some((id.to_owned(), message.to_owned()));
                        }
                    }
                    if self.items.is_empty() && self.state.session_ref.is_none() {
                        self.state.title = Some(first_line(message));
                    }
                    if frame.get("streamingBehavior").is_none() {
                        self.starting = true;
                        self.state.live = Some(LiveTurn::new(at));
                    }
                    Request::Prompt
                }
            }
            "get_state" => Request::State,
            "get_commands" => {
                self.commands_requested = true;
                Request::Commands
            }
            "get_session_stats" => {
                self.refresh_owed = false;
                Request::Stats { compaction: self.compaction_finished.take() }
            }
            "clear_queue" => Request::ClearQueue,
            "abort" => Request::Abort,
            "set_model" | "set_thinking_level" | "set_auto_compaction" => {
                self.setup.retain(|option| setup_kind(option) != kind);
                Request::Setting { model: kind != "set_auto_compaction" }
            }
            "compact" => {
                self.compaction_before = self.context_tokens();
                self.state.compacting = true;
                Request::Compact
            }
            "clone" => Request::Fork,
            "export_html" => Request::ExportHtml,
            "extension_ui_response" => {
                if frame.get("cancelled") == Some(&Value::Bool(true))
                    && let Some(id) = id
                {
                    self.cancelled(id);
                }
                return;
            }
            _ => Request::Other,
        };
        if let Some(id) = id {
            self.requests.insert(id.to_string(), request);
        }
    }

    /// A request still waiting for the user was cancelled by a stop.
    fn cancelled(&mut self, request_id: &str) {
        if let Some(index) = self.approval_index(request_id) {
            if let Some(tool) = self.tool_mut(index) {
                tool.status = ToolStatus::Stopped;
                tool.approval = Some(ApprovalOutcome::Cancelled);
                tool.approval_request = None;
            }
            self.touch(index);
        } else if let Some(index) = self.open_question_index(request_id) {
            if let ItemKind::Question(question) = &mut self.items[index].kind {
                question.answer = Some(QuestionAnswer::Cancelled);
            }
            self.touch(index);
        }
    }

    fn received(&mut self, at: u64, frame: &Value) {
        self.widget(frame);
        match parse_frame(frame) {
            Frame::Response(response) => self.response(response),
            Frame::Event(Event::MessageUpdate { event, usage }) => {
                if let (Some(live), Some(usage)) = (&mut self.state.live, usage) {
                    live.set_message_output(usage.output);
                }
                self.stream(at, event);
            }
            Frame::Event(event) => self.event(at, event),
            Frame::UiRequest(request) => self.ui_request(request),
            Frame::Unknown(_) => {}
        }
    }

    fn response(&mut self, response: Response) {
        let request = response.id.as_ref().and_then(|id| self.requests.remove(id)).unwrap_or(Request::Other);
        let failure = format!("{} failed: {}", response.command, response.error.clone().unwrap_or_default());
        match request {
            Request::Prompt => {
                self.starting = false;
                let text = response.id.as_ref().and_then(|id| self.pending_prompts.remove(id));
                if !response.success {
                    if self.prompt_echo.as_ref().is_some_and(|(id, _)| Some(id) == response.id.as_ref()) {
                        self.prompt_echo = None;
                    }
                    if let Some(text) = text { self.signals.push(Signal::RestoreDraft(text)); }
                    self.notice(Level::Error, format!("发送失败：{failure}"));
                } else if response.data.get("disposition").and_then(Value::as_str) == Some("started") {
                    self.running = true;
                }
                self.refresh_owed = true;
            }
            Request::ModeCommand => {}
            Request::State => {
                if response.success
                    && let Ok(state) = SessionState::deserialize(&response.data)
                {
                    if let Some(file) = state.session_file {
                        self.state.session_ref = Some(file);
                        self.state.provider_session_id = Some(state.session_id).filter(|id| !id.trim().is_empty());
                        self.state.native_confirmed = true;
                    }
                    if let Some(name) = state.session_name {
                        self.state.title = Some(name);
                    }
                    let model = state.model.filter(|model| model.is_configured());
                    let confirmed = model.is_some();
                    self.state.model = model.or(self.state.model.take());
                    self.state.effort = Some(state.thinking_level);
                    self.state.auto_compaction = state.auto_compaction_enabled;
                    if confirmed && std::mem::take(&mut self.model_confirmation_owed) {
                        self.signals.push(Signal::ModelConfirmed);
                    }
                }
            }
            Request::Commands => {
                if response.success && let Some(commands) = available_commands(&response.data, true) {
                    self.state.commands = commands;
                }
            }
            Request::Stats { compaction } => {
                let stats = response.success.then(|| SessionStats::deserialize(&response.data).ok()).flatten();
                let after = stats.as_ref().and_then(|stats| stats.context_usage.as_ref()).and_then(|usage| usage.tokens);
                if let Some(stats) = stats {
                    if after.is_some() { self.state.context_after_compaction = false; }
                    self.state.stats = Some(stats);
                } else if compaction.is_some()
                    && let Some(stats) = &mut self.state.stats
                {
                    stats.context_usage = None;
                }
                if let Some((before, auto)) = compaction {
                    self.state.compacting = false;
                    self.state.compacted(after);
                    self.signals.push(Signal::Compacted { before, after, auto });
                }
                self.state.synced = true;
            }
            Request::ClearQueue => {
                if response.success
                    && let Ok(queue) = QueueContents::deserialize(&response.data)
                {
                    let restored: Vec<String> = queue.steering.into_iter().chain(queue.follow_up).collect();
                    if !restored.is_empty() {
                        self.signals.push(Signal::RestoreDraft(restored.join("\n\n")));
                    }
                }
            }
            Request::Compact => {
                self.refresh_owed = true;
                // Session statistics settle the one timeline entry after
                // the native operation; don't announce it a second time.
                if response.success {
                    let before = response.data["tokensBefore"].as_u64().or(self.compaction_before.take());
                    self.compaction_finished = Some((before, false));
                } else {
                    self.compaction_before = None;
                    self.compaction_finished = None;
                    if std::mem::take(&mut self.state.compacting) {
                        self.signals.push(Signal::CompactionFailed(failure));
                    }
                }
            }
            Request::Fork | Request::ExportHtml => {
                let what = if request == Request::Fork { "复制会话" } else { "导出 HTML" };
                let message = if !response.success {
                    format!("{what}失败：{failure}")
                } else if request == Request::Fork && response.data["cancelled"].as_bool() == Some(true) {
                    "已取消复制会话".into()
                } else if let Some(path) = response.data.get("path").and_then(Value::as_str) {
                    format!("已导出到 {path}")
                } else if request == Request::Fork {
                    let title = self.state.title.as_deref().unwrap_or("新对话");
                    self.state.title = Some(format!("{title} 副本"));
                    self.signals.push(Signal::Forked);
                    format!("已{what}，接下来在副本里继续")
                } else {
                    format!("已{what}")
                };
                self.signals.push(Signal::Notify(message));
                self.refresh_owed = true;
            }
            Request::Setting { model } => {
                self.model_confirmation_owed |= model && response.success;
                self.refresh_owed |= model;
                if !response.success {
                    self.notice(Level::Error, format!("切换设置失败：{failure}"));
                }
            }
            Request::Abort | Request::Other => {
                if !response.success {
                    log::warn!("pi request failed: {failure}");
                }
            }
        }
    }

    fn event(&mut self, at: u64, event: Event) {
        match event {
            Event::AgentStart => {
                self.running = true;
                self.starting = false;
                if self.state.live.is_none() {
                    self.state.live = Some(LiveTurn::new(at));
                }
            }
            Event::AgentSettled { aborted } => {
                self.prompt_echo = None;
                self.running = false;
                self.streaming_blocks.clear();
                self.settle_open_tools();
                self.end_turn(at);
                if aborted {
                    self.notice(Level::Info, "已停止".to_string());
                } else {
                    self.signals.push(Signal::Finished);
                }
                self.signals.push(Signal::FilesChanged);
                self.refresh_owed = true;
            }
            Event::MessageStart { message } => match message.role.as_str() {
                "user" => {
                    let original = self.prompt_echo.take().map(|(_, text)| text);
                    self.push_user(&message, original);
                }
                "assistant" => self.streaming_blocks.clear(),
                _ => {}
            },
            Event::MessageEnd { message } if message.role == "assistant" => {
                if let Some(live) = &mut self.state.live {
                    live.message_finished(at, message.usage.as_ref().map(reply_usage));
                }
                self.finish_assistant(&message);
                self.streaming_blocks.clear();
            }
            Event::ToolExecutionStart { tool_call_id, tool_name, args } => {
                let index = self.begin_tool(&tool_call_id, &tool_name);
                if let Some(tool) = self.tool_mut(index) {
                    tool.input = args;
                    if tool.status == ToolStatus::Pending {
                        tool.status = ToolStatus::Running;
                    }
                }
                self.touch(index);
            }
            Event::ToolExecutionUpdate { tool_call_id, partial_result } => {
                if let (Some(&index), Some(result)) = (self.tool_items.get(&tool_call_id), partial_result)
                    && let Some(tool) = self.tool_mut(index)
                {
                    tool.output = tail(result.content.plain_text());
                    self.touch(index);
                    self.subagent_results(index, &result.details, false, false);
                }
            }
            Event::ToolExecutionEnd { tool_call_id, tool_name, result, is_error, duration_ms } => {
                let index = self.tool_item(&tool_call_id, &tool_name);
                let id = self.items[index].id;
                self.command_handles.remove(&id);
                if !is_error { self.command_ends.remove(&id); }
                let end = self.command_ends.get(&id).copied();
                if let Some(tool) = self.tool_mut(index) {
                    if let Some(result) = &result && end.is_none() {
                        tool.output = tail(result.content.plain_text());
                    }
                    tool.duration_ms = duration_ms;
                    tool.approval_request = None;
                    tool.status = match (tool.status, is_error) {
                        (ToolStatus::Denied, _) => ToolStatus::Denied,
                        (_, true) if end == Some(CommandEnd::Stopped) => ToolStatus::Stopped,
                        (_, true) => ToolStatus::Failed,
                        (_, false) => ToolStatus::Done,
                    };
                }
                self.touch(index);
                self.subagent_results(index, result.as_ref().map_or(&Value::Null, |r| &r.details), true, is_error);
                if matches!(tool_name.as_str(), "edit" | "write" | "bash") {
                    self.signals.push(Signal::FilesChanged);
                }
            }
            Event::QueueUpdate { steering, follow_up } => self.state.queue = QueueContents { steering, follow_up },
            Event::SessionInfoChanged { name: Some(name) } => self.state.title = Some(name),
            Event::ThinkingLevelChanged { level } => self.state.effort = Some(level),
            Event::CompactionStart { reason } => {
                self.compaction_auto = reason != "manual";
                self.compaction_before = self.context_tokens();
                self.state.compacting = true;

            }
            Event::CompactionEnd { error_message: Some(error), .. } => {
                self.compaction_before = None;
                self.state.compacting = false;
                self.signals.push(Signal::CompactionFailed(error));
            }
            Event::CompactionEnd { aborted: false, .. } => {
                if !self.requests.values().any(|request| *request == Request::Compact) {
                    self.compaction_finished = Some((self.compaction_before.take(), self.compaction_auto));
                    self.refresh_owed = true;
                }
            }
            Event::CompactionEnd { aborted: true, .. } => {
                self.compaction_before = None;
                self.state.compacting = false;
                self.signals.push(Signal::CompactionFailed("已取消".into()));
            }
            Event::AutoRetryStart { attempt, max_attempts, error_message } => self.notice(
                Level::Warning,
                format!("请求失败，正在重试（{attempt}/{max_attempts}）：{}", error_message.unwrap_or_default()),
            ),
            Event::AutoRetryEnd { success: false, final_error } => {
                self.notice(Level::Error, format!("重试失败：{}", final_error.unwrap_or_default()))
            }
            Event::ExtensionError { extension_path, error } => {
                self.notice(Level::Error, format!("扩展出错 {extension_path}：{error}"))
            }
            _ => {}
        }
    }

    fn context_tokens(&self) -> Option<u64> {
        self.state.stats.as_ref()?.context_usage.as_ref()?.tokens
    }

    fn stream(&mut self, at: u64, event: AssistantMessageEvent) {
        if let Some(live) = &mut self.state.live {
            match &event {
                AssistantMessageEvent::TextDelta { delta, .. } | AssistantMessageEvent::ThinkingDelta { delta, .. } => {
                    live.token_arrived(at);
                    live.add_chars(delta.chars().count());
                }
                AssistantMessageEvent::ToolCallStart { .. } => live.token_arrived(at),
                _ => {}
            }
        }
        match event {
            AssistantMessageEvent::TextDelta { content_index, delta } => {
                let index = self.stream_item(content_index, || ItemKind::Assistant { text: String::new(), streaming: true });
                if let ItemKind::Assistant { text, .. } = &mut self.items[index].kind {
                    text.push_str(&delta);
                }
                self.touch(index);
            }
            AssistantMessageEvent::ThinkingDelta { content_index, delta } => {
                let index = self.stream_item(content_index, || ItemKind::Reasoning { text: String::new(), streaming: true });
                if let ItemKind::Reasoning { text, .. } = &mut self.items[index].kind {
                    text.push_str(&delta);
                }
                self.touch(index);
            }
            AssistantMessageEvent::ToolCallStart { content_index, id, tool_name } => {
                let index = self.begin_tool(&id, &tool_name);
                self.streaming_blocks.insert(content_index, index);
            }
            _ => {}
        }
    }

    fn ui_request(&mut self, request: ExtensionUiRequest) {
        if request.method == "select"
            && let Some(call) = request.title.as_deref().and_then(|s| s.strip_prefix(CONTROL_PREFIX))
        {
            if self.connected && request.options == ["stop"] && !request.id.is_empty()
                && let Some(&index) = self.tool_items.get(call)
                && matches!(&self.items[index].kind, ItemKind::Tool(t) if t.name == "bash" && t.status == ToolStatus::Running)
            {
                self.command_handles.entry(self.items[index].id).or_insert(request.id);
                self.touch(index);
            }
            return;
        }
        if request.method == "setStatus"
            && let Some(call) = request.status_key.as_deref().and_then(|s| s.strip_prefix(RESULT_PREFIX))
        {
            if let Some(&index) = self.tool_items.get(call)
                && matches!(&self.items[index].kind, ItemKind::Tool(t) if t.name == "bash" && t.status == ToolStatus::Running)
            {
                let end = match request.status_text.as_deref() {
                    Some("stopped") => CommandEnd::Stopped,
                    Some("timeout") => CommandEnd::TimedOut,
                    _ => return,
                };
                let id = self.items[index].id;
                self.command_handles.remove(&id);
                self.command_ends.insert(id, end);
            }
            return;
        }
        let approval_call = request.title.as_deref().and_then(|title| title.strip_prefix(APPROVAL_PREFIX));
        if let Some(call_id) = approval_call {
            let index = self.tool_item(call_id, "");
            if let Some(tool) = self.tool_mut(index) {
                tool.status = ToolStatus::AwaitingApproval;
                tool.approval_request = Some(request.id);
            }
            self.touch(index);
            return;
        }
        let kind = match request.method.as_str() {
            "notify" => {
                self.signals.push(Signal::Notify(request.message.unwrap_or_default()));
                return;
            }
            "select" => QuestionKind::Select,
            "confirm" => QuestionKind::Confirm,
            "input" => QuestionKind::Input,
            "editor" => QuestionKind::Editor,
            _ => return,
        };
        self.push(ItemKind::Question(Question {
            request_id: request.id,
            kind,
            title: request.title.unwrap_or_default(),
            message: request.message,
            options: request.options,
            placeholder: request.placeholder,
            prefill: request.prefill,
            timeout_ms: request.timeout,
            answer: None,
        }));
    }

    /// Replace streamed content with the authoritative final message.
    fn finish_assistant(&mut self, message: &AgentMessage) {
        for (content_index, block) in message.content.blocks().iter().enumerate() {
            match block {
                ContentBlock::Text { text } if !text.is_empty() => {
                    let index = self.stream_item(content_index, || ItemKind::Assistant { text: String::new(), streaming: false });
                    if let ItemKind::Assistant { text: shown, streaming } = &mut self.items[index].kind {
                        shown.clone_from(text);
                        *streaming = false;
                    }
                    self.touch(index);
                }
                ContentBlock::Thinking { thinking } if !thinking.is_empty() => {
                    let index = self.stream_item(content_index, || ItemKind::Reasoning { text: String::new(), streaming: false });
                    if let ItemKind::Reasoning { text, streaming } = &mut self.items[index].kind {
                        text.clone_from(thinking);
                        *streaming = false;
                    }
                    self.touch(index);
                }
                ContentBlock::ToolCall { id, name, arguments } => {
                    let index = self.begin_tool(id, name);
                    if let Some(tool) = self.tool_mut(index) {
                        tool.input = arguments.clone();
                    }
                    self.touch(index);
                }
                _ => {}
            }
        }
        let streamed: Vec<usize> = self.streaming_blocks.values().copied().collect();
        for index in streamed {
            if let ItemKind::Assistant { streaming, .. } | ItemKind::Reasoning { streaming, .. } = &mut self.items[index].kind
                && *streaming
            {
                *streaming = false;
                self.touch(index);
            }
        }
        if message.stop_reason.as_deref() == Some("error") {
            let error = message.error_message.clone().unwrap_or_else(|| "未知错误".to_string());
            self.notice(Level::Error, error);
        }
    }

    /// Messages already in the session file, oldest first.
    fn import(&mut self, frame: &Value) {
        self.import_with_questions(frame, HashMap::new(), Vec::new(), HashMap::new());
    }

    fn import_with_questions(&mut self, frame: &Value, mut questions: HashMap<(u64, String), Vec<Question>>,
        mut feedback: Vec<(Option<(u64, String)>, String)>, mut originals: HashMap<(u64, String), String>) {
        let messages: Vec<AgentMessage> = frame
            .get("messages")
            .and_then(Value::as_array)
            .map(|messages| messages.iter().filter_map(|message| AgentMessage::deserialize(message).ok()).collect())
            .unwrap_or_default();
        // Totals of the last turn, so the status line has numbers for a reopened conversation.
        let mut turn = HistoryTurn::default();
        let mut anchor = None;
        for message in messages {
            match message.role.as_str() {
                "user" => {
                    feedback.retain(|(after, text)| {
                        if *after == anchor {
                            self.notice(Level::Info, text.clone());
                            false
                        } else { true }
                    });
                    anchor = message.timestamp.map(|at| (at, message.content.plain_text()));
                    self.push_user(&message, anchor.as_ref().and_then(|key| originals.remove(key)));
                    if let Some(key) = &anchor
                        && let Some(answers) = questions.remove(key)
                    {
                        for question in answers { self.push(ItemKind::Question(question)); }
                    }
                    turn = HistoryTurn { started: message.timestamp, ..HistoryTurn::default() };
                }
                "assistant" => {
                    turn.add(&message);
                    self.streaming_blocks.clear();
                    self.finish_assistant(&message);
                    let blocks: Vec<usize> = self.streaming_blocks.values().copied().collect();
                    for index in blocks {
                        if let Some(tool) = self.tool_mut(index) {
                            tool.status = ToolStatus::Done;
                        }
                    }
                    if message.stop_reason.as_deref() == Some("aborted") {
                        self.notice(Level::Info, "已停止".to_string());
                    }
                }
                "toolResult" => {
                    if let Some(&index) = message.tool_call_id.as_ref().and_then(|id| self.tool_items.get(id))
                        && let Some(tool) = self.tool_mut(index)
                    {
                        tool.output = tail(message.content.plain_text());
                        tool.status = if message.is_error { ToolStatus::Failed } else { ToolStatus::Done };
                        tool.duration_ms = message.duration_ms;
                        self.subagent_results(index, &message.details, true, message.is_error);
                    }
                }
                "bashExecution" => {
                    let call_id = format!("user-bash-{}", self.next_item);
                    let index = self.tool_item(&call_id, "bash");
                    if let Some(tool) = self.tool_mut(index) {
                        tool.input = json!({ "command": message.command.unwrap_or_default() });
                        tool.output = tail(message.output.unwrap_or_default());
                        tool.status = if message.exit_code.unwrap_or(0) == 0 { ToolStatus::Done } else { ToolStatus::Failed };
                    }
                }
                "compactionSummary" | "branchSummary" => self.notice(Level::Info, "更早的对话已压缩为摘要".to_string()),
                _ => {}
            }
        }
        for (_, text) in feedback { self.notice(Level::Info, text); }
        self.streaming_blocks.clear();
        match turn.summary() {
            Some(summary) => self.state.finish_turn(&self.items, summary),
            None => self.state.last_turn = None,
        }
    }

    fn answered(&mut self, request_id: &str, answer: &Answer) {
        match answer {
            Answer::Approval { choice, edited, reason } => {
                let Some(index) = self.approval_index(request_id) else {
                    return;
                };
                if let Some(tool) = self.tool_mut(index) {
                    if let Some(command) = edited {
                        tool.input["command"] = Value::String(command.clone());
                    }
                    tool.status = if *choice == ApprovalChoice::Deny { ToolStatus::Denied } else { ToolStatus::Running };
                    tool.approval = Some(match choice {
                        ApprovalChoice::Allow => ApprovalOutcome::Allowed { always: false, edited: edited.clone() },
                        ApprovalChoice::AllowForSession => ApprovalOutcome::Allowed { always: true, edited: edited.clone() },
                        ApprovalChoice::Deny => ApprovalOutcome::Denied { reason: reason.clone() },
                    });
                    tool.approval_request = None;
                }
                self.touch(index);
            }
            Answer::Question { answer } => {
                let Some(index) = self.open_question_index(request_id) else {
                    return;
                };
                if let ItemKind::Question(question) = &mut self.items[index].kind {
                    question.answer = Some(answer.clone());
                }
                self.touch(index);
            }
        }
    }

    fn exited(&mut self, at: u64, code: Option<i32>) {
        self.prompt_echo = None;
        self.connected = false;
        if self.in_turn() {
            self.notice(Level::Error, code.map_or_else(|| "pi 意外退出。".to_owned(),
                |code| format!("pi 意外退出（退出码 {code}）")));
        }
        self.running = false;
        self.starting = false;
        self.requests.clear();
        for (_, message) in std::mem::take(&mut self.pending_prompts).into_iter().rev() {
            self.signals.push(Signal::RestoreDraft(message));
        }
        self.model_confirmation_owed = false;
        self.compaction_before = None;
        self.compaction_finished = None;
        self.state.compacting = false;
        self.refresh_owed = false;
        self.streaming_blocks.clear();
        self.subagents = Default::default();
        self.settle_open_tools();
        for index in 0..self.items.len() {
            if let ItemKind::Question(question) = &mut self.items[index].kind
                && question.answer.is_none()
            {
                question.answer = Some(QuestionAnswer::Cancelled);
                self.touch(index);
            }
        }
        self.end_turn(at);
        // Nothing more will come: stop waiting for the saved model and usage.
        self.state.synced = true;
    }

    fn setting(&mut self, option: &ChatOption) {
        match option {
            ChatOption::Mode(mode) => self.state.mode = *mode,
            ChatOption::Model(model) => self.state.model = Some(model.clone()),
            ChatOption::Effort(effort) => self.state.effort = Some(*effort),
            ChatOption::AutoCompaction(enabled) => self.state.auto_compaction = *enabled,
        }
        // Without a process the mode goes in through the environment at start; the rest waits for it.
        if !self.connected && !matches!(option, ChatOption::Mode(_)) {
            self.setup.retain(|pending| discriminant(pending) != discriminant(option));
            self.setup.push(option.clone());
        }
    }
}

/// The command that applies a setting, and its wire name.
fn setup_command(option: &ChatOption) -> Option<Command> {
    match option {
        ChatOption::Model(model) => Some(Command::SetModel { provider: model.provider.clone(), model_id: model.id.clone() }),
        ChatOption::Effort(level) => Some(Command::SetThinkingLevel { level: *level }),
        ChatOption::AutoCompaction(enabled) => Some(Command::SetAutoCompaction { enabled: *enabled }),
        ChatOption::Mode(_) => None,
    }
}

fn setup_kind(option: &ChatOption) -> &'static str {
    match option {
        ChatOption::Model(_) => "set_model",
        ChatOption::Effort(_) => "set_thinking_level",
        ChatOption::AutoCompaction(_) => "set_auto_compaction",
        ChatOption::Mode(_) => "",
    }
}

fn reply_usage(usage: &Usage) -> ReplyUsage {
    ReplyUsage { input: usage.input, output: usage.output, cache_read: usage.cache_read }
}

fn logged_stream_update(frame: &Value) -> Option<Value> {
    match Event::deserialize(frame).ok()? {
        Event::MessageUpdate { event, usage } => {
            let update = match event {
                AssistantMessageEvent::TextDelta { content_index, delta } => {
                    json!({ "type": "text_delta", "contentIndex": content_index, "delta": delta })
                }
                AssistantMessageEvent::ThinkingDelta { content_index, delta } => {
                    json!({ "type": "thinking_delta", "contentIndex": content_index, "delta": delta })
                }
                AssistantMessageEvent::ToolCallStart { content_index, id, tool_name } => {
                    json!({ "type": "toolcall_start", "contentIndex": content_index, "id": id, "toolName": tool_name })
                }
                _ if usage.is_some() => json!({ "type": "usage_only" }),
                _ => return None,
            };
            let usage = usage.map(|usage| json!({ "output": usage.output }));
            Some(json!({ "type": "message_update", "assistantMessageEvent": update, "usage": usage }))
        }
        Event::ToolExecutionUpdate { tool_call_id, partial_result: Some(result) } => {
            let text = result.content.plain_text();
            let start = text.floor_char_boundary(text.len().saturating_sub(MAX_TOOL_OUTPUT + 1));
            Some(json!({ "type": "tool_execution_update", "toolCallId": tool_call_id,
                "partialResult": { "content": &text[start..] } }))
        }
        _ => None,
    }
}

impl ChatDriver for PiDriver {
    fn restore(&mut self, native: Option<Value>, stages: &[Vec<Record>]) {
        let mut recorded = PiDriver::new(DriverOptions {
            title: self.state.title.clone(), resume: None, mode: self.state.mode,
        });
        for stage in stages {
            agent_core::replay(&mut recorded, stage);
            // An app/process crash may leave the stage without an exit frame.
            if let Some(last) = stage.last() && !matches!(last, Record::Exit { .. }) {
                recorded.exited(last.at(), None);
            }
        }
        if let Some(native) = native {
            // Native Pi messages are authoritative (including external turns,
            // branches and compaction). Local approvals belong on the same
            // tool call, not on a duplicate transcript from the stage log.
            let mut questions = HashMap::<_, Vec<Question>>::new();
            let mut originals = HashMap::new();
            let mut feedback = Vec::new();
            let mut anchor = None;
            for item in &recorded.items {
                match &item.kind {
                    ItemKind::User { text } => {
                        let native = recorded.native_prompts.get(&item.id);
                        anchor = item.sent_at.map(|at| (at, native.unwrap_or(text).clone()));
                        if let (Some(_), Some(key)) = (native, &anchor) {
                            originals.insert(key.clone(), text.clone());
                        }
                    }
                    ItemKind::Question(question) if let Some(key) = &anchor => {
                        let mut question = question.clone();
                        if question.answer.is_none() { question.answer = Some(QuestionAnswer::Cancelled); }
                        questions.entry(key.clone()).or_default().push(question);
                    }
                    ItemKind::Notice { level: Level::Info, text } if agent_core::text::is_context_feedback(text) => {
                        feedback.push((anchor.clone(), text.clone()));
                    }
                    _ => {}
                }
            }
            self.import_with_questions(&native, questions, feedback, originals);
            for item in &recorded.items {
                if let ItemKind::Tool(saved) = &item.kind
                    && let Some(&index) = self.tool_items.get(&saved.call_id)
                    && let Some(tool) = self.tool_mut(index)
                {
                    tool.approval.clone_from(&saved.approval);
                    match &tool.approval {
                        Some(ApprovalOutcome::Denied { .. }) => tool.status = ToolStatus::Denied,
                        // Pi writes a toolResult with isError=true when we cancel an approval.
                        Some(ApprovalOutcome::Cancelled) => tool.status = ToolStatus::Stopped,
                        Some(ApprovalOutcome::Allowed { edited: Some(command), .. }) => {
                            tool.input["command"] = Value::String(command.clone());
                        }
                        _ => {}
                    }
                    if tool.status == ToolStatus::Pending
                        && matches!(saved.status, ToolStatus::Done | ToolStatus::Failed)
                    {
                        // A terminal RPC frame can reach the stage log before Pi saves the result.
                        tool.status = saved.status;
                        tool.output.clone_from(&saved.output);
                    }
                    tool.duration_ms = tool.duration_ms.or(saved.duration_ms);
                    if let Some(&end) = recorded.command_ends.get(&item.id) {
                        tool.status = saved.status;
                        tool.output.clone_from(&saved.output);
                        self.command_ends.insert(self.items[index].id, end);
                    }
                    self.touch(index);
                }
            }
            // A crash can leave Pi with only the user message on disk while
            // the stage has streamed output. Restore that tail only if the
            // exact same user message is last in both sources.
            if let Some(last) = native["messages"].as_array().and_then(|messages| messages.last())
                && let Ok(user) = AgentMessage::deserialize(last)
                && user.role == "user"
                && let Some(at) = user.timestamp
                && let Some((index, ItemKind::User { text })) = recorded.items.iter().enumerate().rev()
                    .find_map(|(index, item)| matches!(item.kind, ItemKind::User { .. }).then_some((index, &item.kind)))
                && recorded.items[index].sent_at == Some(at)
                && *recorded.native_prompts.get(&recorded.items[index].id).unwrap_or(text) == user.content.plain_text()
            {
                for item in recorded.items.drain(index + 1..) {
                    if !matches!(&item.kind, ItemKind::Question(_))
                        && !matches!(&item.kind, ItemKind::Notice { level: Level::Info, text } if agent_core::text::is_context_feedback(text))
                    {
                        self.push_recovered(item.kind);
                        if let Some(&end) = recorded.command_ends.get(&item.id) {
                            self.command_ends.insert(self.items.last().unwrap().id, end);
                        }
                    }
                }
                if let Some(summary) = recorded.state.last_turn { self.state.finish_turn(&self.items, summary); }
            }
        } else {
            // No native file: local output is still useful to read, but the
            // host must not restart the conversation from these frames.
            for item in recorded.items {
                if let Some(native) = recorded.native_prompts.remove(&item.id) {
                    self.native_prompts.insert(self.next_item, native);
                }
                self.push_recovered(item.kind);
                if let Some(&end) = recorded.command_ends.get(&item.id) {
                    self.command_ends.insert(self.items.last().unwrap().id, end);
                }
                if let Some(row) = self.items.last_mut() { row.sent_at = item.sent_at; }
            }
            if let Some(summary) = recorded.state.last_turn { self.state.finish_turn(&self.items, summary); }
        }
        // A bare tool call can survive on disk without a result, but it cannot
        // still be running or waiting for approval in a restored transcript.
        self.subagents = Default::default();
        self.settle_open_tools();
    }

    fn apply(&mut self, record: &Record) {
        match record {
            Record::Launch { .. } | Record::Interrupt { .. } | Record::Queue { .. } | Record::CancelQueued { .. } => {}
            Record::Start { .. } => {
                self.command_handles.clear();
                self.connected = true;
                self.commands_requested = false;
                self.state.native_confirmed = false;
                // A reopened session: ask for its saved model and usage straight away.
                if self.state.session_ref.is_some() {
                    self.state.synced = false;
                    self.refresh_owed = true;
                }
            }
            Record::In { at, frame } => self.received(*at, frame),
            Record::Out { at, frame } => self.sent(*at, frame),
            Record::Import { frame, .. } => self.import(frame),
            Record::Note { level, text, .. } => self.notice(*level, text.clone()),
            Record::Setting { option, .. } => self.setting(option),
            Record::Answer { request_id, answer, .. } => self.answered(request_id, answer),
            Record::Exit { at, code, .. } => self.exited(*at, *code),
        }
        self.state.running = self.in_turn();
    }

    fn due(&self) -> Vec<Value> {
        if !self.connected {
            return Vec::new();
        }
        let mut commands: Vec<Command> = self.setup.iter().filter_map(setup_command).collect();
        if self.refresh_owed {
            commands.push(Command::GetState);
            commands.push(Command::GetSessionStats);
            if !self.commands_requested {
                commands.push(Command::GetCommands);
            }
        }
        self.frames(commands)
    }

    fn ready(&self) -> bool {
        self.connected
    }

    fn items(&self) -> &[ChatItem] {
        &self.items
    }

    fn native_fork_prompt(&self, id: u64) -> Option<&str> {
        self.native_prompts.get(&id).map(String::as_str)
    }

    fn state(&self) -> &ChatState {
        &self.state
    }

    fn activity(&self) -> Activity {
        let waiting = self.items.iter().any(|item| match &item.kind {
            ItemKind::Tool(tool) => tool.status == ToolStatus::AwaitingApproval,
            ItemKind::Question(question) => question.answer.is_none(),
            _ => false,
        });
        if waiting {
            Activity::Waiting
        } else if self.in_turn() || self.state.compacting {
            Activity::Running
        } else {
            Activity::Idle
        }
    }

    fn take_changes(&mut self) -> Vec<ItemChange> {
        std::mem::take(&mut self.changes)
    }

    fn take_signals(&mut self) -> Vec<Signal> {
        std::mem::take(&mut self.signals)
    }

    fn send(&self, message: &UserMessage) -> Result<Vec<Value>, Rejection> {
        if !self.connected {
            return Err(Self::not_running());
        }
        let streaming_behavior = self.in_turn().then_some(if message.follow_up {
            StreamingBehavior::FollowUp
        } else {
            StreamingBehavior::Steer
        });
        let images = message.images.iter().map(|image| crate::protocol::ImageContent {
            data: image.data.clone(), mime_type: image.mime_type.clone(),
        }).collect();
        Ok(self.frames(vec![Command::Prompt { message: message.text.clone(), images, streaming_behavior }]))
    }

    fn respond(&self, request_id: &str, answer: &Answer) -> Result<Vec<Value>, Rejection> {
        let handled = || Rejection("这个请求已经处理过了".to_string());
        let reply = match answer {
            Answer::Approval { choice, edited, reason } => {
                self.approval_index(request_id).ok_or_else(handled)?;
                let choice_value = match choice {
                    ApprovalChoice::Allow => "allow",
                    ApprovalChoice::AllowForSession => "allow-session",
                    ApprovalChoice::Deny => "deny",
                };
                let mut value = json!({ "choice": choice_value });
                if let Some(command) = edited {
                    value["command"] = Value::String(command.clone());
                }
                if *choice == ApprovalChoice::Deny && !reason.is_empty() {
                    value["reason"] = Value::String(reason.clone());
                }
                Some(UiAnswer::Value { value: value.to_string() })
            }
            Answer::Question { answer } => {
                self.open_question_index(request_id).ok_or_else(handled)?;
                match answer {
                    QuestionAnswer::Chosen(value) | QuestionAnswer::Entered(value) => Some(UiAnswer::Value { value: value.clone() }),
                    QuestionAnswer::Confirmed(confirmed) => Some(UiAnswer::Confirmed { confirmed: *confirmed }),
                    QuestionAnswer::Skipped | QuestionAnswer::Cancelled => Some(UiAnswer::Cancelled { cancelled: true }),
                    // pi resolves a dialog that timed out on its own.
                    QuestionAnswer::TimedOut => None,
                }
            }
        };
        Ok(reply.filter(|_| self.connected).map(|reply| Self::ui_response(request_id, reply)).into_iter().collect())
    }

    fn interrupt(&self) -> Vec<Value> {
        if !self.connected {
            return Vec::new();
        }
        let cancel = || UiAnswer::Cancelled { cancelled: true };
        let mut frames: Vec<Value> = self
            .items
            .iter()
            .filter_map(|item| match &item.kind {
                ItemKind::Tool(tool) => tool.approval_request.as_deref(),
                ItemKind::Question(question) if question.answer.is_none() => Some(question.request_id.as_str()),
                _ => None,
            })
            .map(|request_id| Self::ui_response(request_id, cancel()))
            .collect();
        frames.extend(self.frames(vec![Command::ClearQueue, Command::Abort]));
        frames
    }

    fn set_option(&self, option: &ChatOption) -> Result<Vec<Value>, Rejection> {
        if !self.connected {
            return Ok(Vec::new());
        }
        let command = match option {
            ChatOption::Mode(mode) => Command::Prompt {
                message: format!("{MODE_COMMAND}{}", mode_arg(*mode)),
                images: Vec::new(),
                streaming_behavior: self.in_turn().then_some(StreamingBehavior::Steer),
            },
            other => setup_command(other).expect("every other option has a command"),
        };
        Ok(self.frames(vec![command]))
    }

    fn command(&self, command: &SessionCommand) -> Result<Vec<Value>, Rejection> {
        if !self.connected {
            return Err(Self::not_running());
        }
        let command = match command {
            SessionCommand::Compact { instructions } => Command::Compact { custom_instructions: instructions.clone() },
            SessionCommand::Fork => Command::Clone,
            SessionCommand::ExportHtml => Command::ExportHtml,
        };
        Ok(self.frames(vec![command]))
    }

    fn command_handle(&self, item: u64) -> Option<&str> {
        self.command_handles.get(&item).map(String::as_str)
    }

    fn take_command_stop(&mut self, item: u64, handle: &str) -> Option<Value> {
        if self.command_handle(item)? != handle { return None; }
        self.command_handles.remove(&item);
        Some(Self::ui_response(handle, UiAnswer::Value { value: "stop".into() }))
    }

    fn command_end(&self, item: u64) -> Option<CommandEnd> {
        self.command_ends.get(&item).copied()
    }

    fn runtime_reply(&mut self, frame: &Value, probe: &mut agent_core::runtime::SearchProbe) -> Option<Value> {
        if frame["type"] != "extension_ui_request" || frame["method"] != "select"
            || frame["title"] != "dolina-runtime:v1"
        {
            return None;
        }
        let refresh = match frame["options"].as_array()?.as_slice() {
            [option] if option == "refresh" => true,
            [option] if option == "search" => false,
            _ => return None,
        };
        Some(Self::ui_response(frame["id"].as_str()?, UiAnswer::Value { value: probe.local_search(refresh).to_string() }))
    }

    fn logged(&self, frame: &Value) -> Option<Value> {
        let role = || frame.get("message").and_then(|message| message.get("role")).and_then(Value::as_str);
        match frame.get("type").and_then(Value::as_str) {
            Some("extension_ui_request") if frame["title"].as_str().is_some_and(|s| s.starts_with(CONTROL_PREFIX)) => None,
            Some("tool_execution_update") if frame["toolCallId"].as_str().and_then(|id| self.tool_items.get(id))
                .is_some_and(|&index| self.is_subagent(index)) => {
                let mut logged = logged_stream_update(frame)?;
                logged["partialResult"]["details"] = subagents::compact(&frame["partialResult"]["details"]);
                Some(logged)
            }
            Some("message_update" | "tool_execution_update") => logged_stream_update(frame),
            // Repeats of messages already logged one by one.
            Some("agent_end" | "turn_end") => None,
            // System prompts and tool results: the timeline takes neither from messages.
            Some("message_start" | "message_end") if !matches!(role(), Some("user" | "assistant")) => None,
            _ => Some(frame.clone()),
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
            (Some(started), Some(ended)) => std::time::Duration::from_millis(ended.saturating_sub(started)),
            _ => std::time::Duration::ZERO,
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

#[cfg(test)]
mod tests {
    use agent_core::replay;

    use super::*;

    fn options(resume: Option<&str>) -> DriverOptions {
        DriverOptions { title: None, resume: resume.map(str::to_string), mode: PermissionMode::AcceptEdits }
    }

    /// Feeds a live driver every frame, and keeps the log the way `StageRunner` writes it.
    struct Stage {
        options: DriverOptions,
        live: PiDriver,
        log: Vec<Record>,
        at: u64,
    }

    impl Stage {
        fn new(options: DriverOptions) -> Self {
            Stage { live: PiDriver::new(options.clone()), options, log: Vec::new(), at: 1_000 }
        }

        fn record(&mut self, record: Record) {
            self.live.apply(&record);
            self.log.push(record);
        }

        fn tick(&mut self) -> u64 {
            self.at += 10;
            self.at
        }

        fn start(&mut self) {
            let at = self.tick();
            self.record(Record::Start { at });
            self.pump();
        }

        fn pump(&mut self) {
            for frame in self.live.due() {
                self.out(frame);
            }
        }

        fn out(&mut self, frame: Value) {
            let at = self.tick();
            self.record(Record::Out { at, frame });
        }

        fn input(&mut self, frame: Value) {
            let at = self.tick();
            let kept = self.live.logged(&frame);
            self.live.apply(&Record::In { at, frame });
            if let Some(frame) = kept {
                self.log.push(Record::In { at, frame });
            }
            self.pump();
        }

        fn send(&mut self, text: &str) {
            for frame in self.live.send(&UserMessage { text: text.into(), follow_up: false, references: vec![], images: Vec::new() }).unwrap() {
                self.out(frame);
            }
        }

        fn respond(&mut self, request_id: &str, answer: Answer) -> Vec<Value> {
            let frames = self.live.respond(request_id, &answer).unwrap();
            let at = self.tick();
            self.record(Record::Answer { at, request_id: request_id.into(), answer });
            for frame in frames.clone() {
                self.out(frame);
            }
            frames
        }

        fn interrupt(&mut self) -> Vec<Value> {
            let frames = self.live.interrupt();
            for frame in frames.clone() {
                self.out(frame);
            }
            frames
        }

        fn sent(&self) -> Vec<Value> {
            self.log.iter().filter_map(|record| if let Record::Out { frame, .. } = record { Some(frame.clone()) } else { None }).collect()
        }

        fn assert_replays(&self) {
            let mut rebuilt = PiDriver::new(self.options.clone());
            replay(&mut rebuilt, &self.log);
            assert_eq!(kinds(&rebuilt), kinds(&self.live), "replay differs from the live stage");
            assert_eq!(rebuilt.state(), self.live.state(), "replay state differs from the live stage");
            assert_eq!(rebuilt.activity(), self.live.activity());
        }
    }

    fn kinds(driver: &PiDriver) -> Vec<(u64, ItemKind)> {
        driver.items().iter().map(|item| (item.id, item.kind.clone())).collect()
    }

    fn tool(driver: &PiDriver, index: usize) -> &Tool {
        match &driver.items()[index].kind {
            ItemKind::Tool(tool) => tool,
            other => panic!("expected a tool, got {other:?}"),
        }
    }

    #[test]
    fn pi_members_track_parallel_results_without_reopening_finished_steps() {
        let mut stage = Stage::new(options(None));
        stage.input(json!({"type":"tool_execution_start","toolCallId":"p","toolName":"subagent"}));
        let update = json!({"type":"tool_execution_update","toolCallId":"p","partialResult":{"details":{"results":[
            {"agent":"scout","task":"read","step":1,"finished":true,"stderr":"warning",
                "messages":[{"role":"assistant","content":[{"type":"text","text":"found it"}]}]},
            {"agent":"review","task":"check","step":2,"messages":[{"role":"assistant","content":"working"}]},
            {"agent":"missing task"}]}}});
        stage.input(update.clone());
        stage.input(update);
        assert_eq!(stage.live.items.len(), 3);
        assert_eq!(tool(&stage.live, 0).name, "subagent");
        assert_eq!(tool(&stage.live, 1).name, "Task");
        assert_eq!(tool(&stage.live, 1).input["subagent_type"], "scout");
        assert_eq!(tool(&stage.live, 1).output, "found it");
        assert_eq!(tool(&stage.live, 2).status, ToolStatus::Running);
        stage.assert_replays();
        stage.input(json!({"type":"tool_execution_end","toolCallId":"p","toolName":"subagent",
            "isError":true,"result":{"content":"provider refused"}}));
        assert_eq!(tool(&stage.live, 1).status, ToolStatus::Done);
        assert_eq!(tool(&stage.live, 2).status, ToolStatus::Failed);
        assert_eq!(tool(&stage.live, 2).output, "provider refused");
        stage.assert_replays();
    }

    #[test]
    fn pi_member_status_requires_a_real_subagent_result() {
        let mut stage = Stage::new(options(None));
        let result = json!({"details":{"results":[{"agent":"read","task":"audit","exitCode":1,"stderr":"failed"}]}});
        for name in ["read", "subagent"] {
            stage.input(json!({"type":"tool_execution_end","toolCallId":name,"toolName":name,"result":result}));
        }
        assert_eq!(stage.live.items.len(), 3);
        assert_eq!(tool(&stage.live, 2).status, ToolStatus::Failed);
        assert_eq!(tool(&stage.live, 2).output, "failed");
        stage.input(json!({"type":"tool_execution_start","toolCallId":"subagent","toolName":"subagent"}));
        stage.input(json!({"type":"tool_execution_end","toolCallId":"subagent","toolName":"subagent",
            "result":{"details":{"results":[{"agent":"read","task":"new","stopReason":"aborted"}]}}}));
        assert_eq!(tool(&stage.live, 4).status, ToolStatus::Stopped);
        stage.assert_replays();
    }

    #[test]
    fn pi_same_step_members_need_individual_success_evidence() {
        let mut stage = Stage::new(options(None));
        stage.input(json!({"type":"tool_execution_end","toolCallId":"p","toolName":"subagent",
            "result":{"details":{"results":[{"step":1,"agent":"a","task":"read","exitCode":0},
                {"step":1,"agent":"b","task":"check","error":true},{"step":1,"agent":"c","task":"lost"}]}}}));
        assert_eq!(tool(&stage.live, 1).status, ToolStatus::Done);
        assert_eq!(tool(&stage.live, 2).status, ToolStatus::Failed);
        assert_eq!(tool(&stage.live, 3).status, ToolStatus::Stopped);
        stage.assert_replays();
    }

    #[test]
    fn pi_async_members_require_a_matching_launch_and_outlive_the_turn() {
        let mut stage = Stage::new(options(None));
        let widget = |state: &str| {
            let snapshot = json!({"kind":"pi-subagents.async-status-snapshot","version":1,"runs":[
                {"id":"other","state":"running","children":[{"kind":"step","id":"1","agent":"other","state":"running"}]},
                {"id":"ours","state":"complete","children":[{"kind":"step","id":"1","agent":"scout","state":state}]}]});
            json!({"type":"extension_ui_request","id":"w","method":"setWidget","widgetKey":"subagent-async",
                "widgetLines":[format!("PI_SUBAGENT_ASYNC_JSON:{snapshot}")]})
        };
        stage.input(widget("queued"));
        assert!(stage.live.items.is_empty());
        stage.input(json!({"type":"tool_execution_end","toolCallId":"a","toolName":"subagent",
            "result":{"details":{"results":[],"asyncId":"ours"}}}));
        assert_eq!(tool(&stage.live, 1).status, ToolStatus::Pending);
        stage.input(widget("running"));
        stage.input(json!({"type":"agent_settled","aborted":false}));
        assert_eq!(tool(&stage.live, 1).status, ToolStatus::Running);
        stage.input(widget("complete"));
        stage.input(widget("running"));
        assert_eq!(stage.live.items.len(), 2);
        assert_eq!(tool(&stage.live, 1).status, ToolStatus::Done);
        stage.assert_replays();
    }

    fn response(id: &str, command: &str, data: Value) -> Value {
        json!({ "type": "response", "id": id, "command": command, "success": true, "data": data })
    }

    fn user_message(text: &str) -> Value {
        json!({ "type": "message_start", "message": { "role": "user", "content": [{ "type": "text", "text": text }], "timestamp": 1 } })
    }

    fn delta(kind: &str, index: usize, delta: &str) -> Value {
        json!({ "type": "message_update", "assistantMessageEvent": { "type": kind, "contentIndex": index, "delta": delta } })
    }

    fn approval_request(id: &str, call: &str) -> Value {
        json!({ "type": "extension_ui_request", "id": id, "method": "select", "title": format!("dolina-approval:{call}"), "options": ["allow", "allow-session", "deny"] })
    }

    fn state_data() -> Value {
        json!({
            "model": { "id": "m1", "name": "Model One", "provider": "prov", "contextWindow": 1000 },
            "thinkingLevel": "high", "isStreaming": false, "sessionFile": "/sessions/a.jsonl",
            "sessionId": "a", "autoCompactionEnabled": false
        })
    }

    #[test]
    fn command_stop_is_per_invocation_and_only_the_outcome_replays() {
        let mut stage = Stage::new(options(None));
        stage.start();
        let start = |id: &str| json!({"type":"tool_execution_start","toolName":"bash","toolCallId":id,"args":{"command":"sleep 5"}});
        let bind = |id: &str, nonce: &str| json!({"type":"extension_ui_request","method":"select","id":nonce,
            "title":format!("dolina-command:{id}"),"options":["stop"]});
        for id in ["a", "b"] {
            stage.input(start(id));
            stage.input(bind(id, &format!("nonce-{id}")));
        }
        let a = stage.live.items[0].id;
        let b = stage.live.items[1].id;
        assert!(stage.live.take_command_stop(a, "nonce-b").is_none());
        assert_eq!(stage.live.take_command_stop(a, "nonce-a").unwrap(), json!({"type":"extension_ui_response","id":"nonce-a","value":"stop"}));
        assert!(stage.live.take_command_stop(a, "nonce-a").is_none());
        assert_eq!(stage.live.command_handle(b), Some("nonce-b"));
        for (call, result) in [("a","stopped"), ("b","timeout")] {
            stage.input(json!({"type":"tool_execution_update","toolCallId":call,"partialResult":{"content":"START"}}));
            stage.input(json!({"type":"extension_ui_request","method":"setStatus","id":"status",
                "statusKey":format!("dolina-result:{call}"),"statusText":result}));
            stage.input(json!({"type":"tool_execution_end","toolName":"bash","toolCallId":call,"isError":true,"result":{"content":"error"}}));
        }
        assert!(!serde_json::to_string(&stage.log).unwrap().contains("nonce-"));
        let mut restored = PiDriver::new(options(None));
        restored.restore(None, &[stage.log.clone()]);
        assert_eq!(restored.command_end(a), Some(CommandEnd::Stopped));
        assert_eq!(restored.command_end(b), Some(CommandEnd::TimedOut));
        assert_eq!(tool(&restored, 0).output, "START");
        assert!(restored.command_handle(b).is_none());
        stage.input(start("a"));
        stage.input(bind("a","new"));
        assert!(stage.live.take_command_stop(a, "new").is_none());
        let new = stage.live.items.last().unwrap().id;
        assert_ne!(a, new);
        assert!(stage.live.take_command_stop(new, "new").is_some());
        stage.input(json!({"type":"tool_execution_end","toolName":"bash","toolCallId":"a","isError":false,"result":{"content":"done"}}));
        assert_eq!(stage.live.command_end(new), None);
        stage.assert_replays();
    }

    #[test]
    fn a_turn_with_an_approval_replays_from_its_log() {
        let mut stage = Stage::new(options(None));
        stage.start();
        stage.send("run it");
        assert_eq!(stage.live.state().title.as_deref(), Some("run it"));
        assert_eq!(stage.live.activity(), Activity::Running);
        stage.input(response("p1", "prompt", json!({ "disposition": "started" })));
        // The prompt's answer asks for the model and usage.
        let sent = stage.sent();
        assert_eq!(sent[1]["type"], "get_state");
        assert_eq!(sent[2]["type"], "get_session_stats");
        stage.input(json!({ "type": "agent_start" }));
        stage.input(user_message("run it"));
        stage.input(delta("thinking_delta", 0, "hm"));
        stage.input(delta("text_delta", 1, "Let me "));
        stage.input(delta("text_delta", 1, "run it"));
        stage.input(json!({ "type": "message_update", "assistantMessageEvent": { "type": "toolcall_start", "contentIndex": 2, "id": "c1", "toolName": "bash" } }));
        stage.at += 400;
        stage.input(json!({ "type": "message_end", "message": { "role": "assistant", "stopReason": "toolUse",
            "usage": { "input": 10, "output": 5, "cacheRead": 30 },
            "content": [
                { "type": "thinking", "thinking": "hmm" },
                { "type": "text", "text": "Let me run it" },
                { "type": "toolCall", "id": "c1", "name": "bash", "arguments": { "command": "echo hi" } }
            ] } }));
        stage.input(json!({ "type": "tool_execution_start", "toolCallId": "c1", "toolName": "bash", "args": { "command": "echo hi" } }));
        stage.input(approval_request("u1", "c1"));
        assert_eq!(stage.live.activity(), Activity::Waiting);
        assert_eq!(tool(&stage.live, 3).status, ToolStatus::AwaitingApproval);

        let answer = Answer::Approval { choice: ApprovalChoice::Allow, edited: Some("echo hello".into()), reason: String::new() };
        let frames = stage.respond("u1", answer);
        assert_eq!(frames, vec![json!({ "type": "extension_ui_response", "id": "u1", "value": r#"{"choice":"allow","command":"echo hello"}"# })]);
        assert_eq!(tool(&stage.live, 3).input["command"], "echo hello");
        assert_eq!(tool(&stage.live, 3).status, ToolStatus::Running);
        assert!(stage.live.respond("u1", &Answer::Approval { choice: ApprovalChoice::Deny, edited: None, reason: String::new() }).is_err());

        stage.input(json!({ "type": "tool_execution_update", "toolCallId": "c1", "partialResult": { "content": [{ "type": "text", "text": "hel" }] } }));
        assert_eq!(tool(&stage.live, 3).output, "hel");
        stage.input(json!({ "type": "tool_execution_end", "toolCallId": "c1", "toolName": "bash", "isError": false, "durationMs": 6,
            "result": { "content": [{ "type": "text", "text": "hello\n" }] } }));
        stage.input(json!({ "type": "message_start", "message": { "role": "assistant", "content": [] } }));
        stage.input(delta("text_delta", 0, "DONE"));
        stage.input(json!({ "type": "message_end", "message": { "role": "assistant", "content": [{ "type": "text", "text": "DONE" }], "usage": { "output": 1 } } }));
        stage.input(json!({ "type": "agent_end", "messages": [] }));
        stage.input(json!({ "type": "agent_settled", "aborted": false }));
        stage.input(response("p2", "get_state", state_data()));
        stage.input(response("p3", "get_session_stats", json!({ "contextUsage": { "tokens": 10, "contextWindow": 1000, "percent": 1.0 }, "cost": 0.5 })));
        stage.input(response("p4", "get_commands", json!({ "commands": [] })));
        stage.input(response("p5", "get_state", state_data()));
        stage.input(response("p6", "get_session_stats", json!({ "contextUsage": { "tokens": 20, "contextWindow": 1000, "percent": 2.0 }, "cost": 0.7 })));

        let live = &stage.live;
        let shapes: Vec<&str> = live
            .items()
            .iter()
            .map(|item| match &item.kind {
                ItemKind::User { .. } => "user",
                ItemKind::Reasoning { .. } => "reasoning",
                ItemKind::Assistant { .. } => "assistant",
                ItemKind::Tool(_) => "tool",
                ItemKind::Question(_) => "question",
                ItemKind::Todos(_) => "todos",
                ItemKind::Notice { .. } => "notice",
            })
            .collect();
        assert_eq!(shapes, ["user", "reasoning", "assistant", "tool", "assistant"]);
        assert_eq!(live.items()[2].kind, ItemKind::Assistant { text: "Let me run it".into(), streaming: false });
        let finished = tool(live, 3);
        assert_eq!((finished.status, finished.output.as_str(), finished.duration_ms), (ToolStatus::Done, "hello\n", Some(6)));
        assert_eq!(finished.approval, Some(ApprovalOutcome::Allowed { always: false, edited: Some("echo hello".into()) }));
        assert_eq!(live.activity(), Activity::Idle);
        assert!(live.state().synced);
        assert_eq!(live.state().context_percent(), Some(2.0));
        assert_eq!(live.state().model.as_ref().map(|model| model.id.as_str()), Some("m1"));
        assert_eq!(live.state().effort, Some(agent_core::Effort::High));
        assert_eq!(live.state().session_ref.as_deref(), Some("/sessions/a.jsonl"));
        assert!(!live.state().auto_compaction);
        let summary = live.state().last_turn.expect("a finished turn");
        assert_eq!((summary.input, summary.output, summary.cache_hit.map(f64::round)), (40, 6, Some(75.)));
        assert!(summary.first_token.is_some());
        assert!(summary.tokens_per_second.is_some());
        let signals = stage.live.take_signals();
        assert!(signals.contains(&Signal::Finished) && signals.contains(&Signal::FilesChanged));

        assert!(!stage.log.iter().any(|record| matches!(record, Record::In { frame, .. }
            if frame["type"] == "agent_end")));
        stage.assert_replays();
        let mut reopened = PiDriver::new(options(Some("/sessions/a.jsonl")));
        reopened.restore(Some(json!({ "messages": [
            { "role": "user", "content": "run it" },
            { "role": "assistant", "content": [
                { "type": "thinking", "thinking": "hmm" },
                { "type": "text", "text": "Let me run it" },
                { "type": "toolCall", "id": "c1", "name": "bash", "arguments": { "command": "echo hi" } }
            ] },
            { "role": "toolResult", "toolCallId": "c1", "content": "hello\n" },
            { "role": "assistant", "content": [{ "type": "text", "text": "DONE" }] },
            { "role": "user", "content": "external turn" },
            { "role": "assistant", "content": [{ "type": "text", "text": "external answer" }] }
        ] })), &[stage.log]);
        assert_eq!(reopened.items().len(), 7);
        assert_eq!(reopened.items().iter().filter(|i| matches!(i.kind, ItemKind::Tool(_))).count(), 1);
        let saved = tool(&reopened, 3);
        assert_eq!(saved.input["command"], "echo hello");
        assert_eq!(saved.approval, Some(ApprovalOutcome::Allowed { always: false, edited: Some("echo hello".into()) }));
        assert_eq!(saved.approval_request, None);
        assert_eq!(reopened.activity(), Activity::Idle);
    }

    #[test]
    fn restore_stops_historical_calls_without_a_result() {
        let assistant = json!({"role":"assistant","stopReason":"toolUse","content":[
            {"type":"toolCall","id":"done","name":"bash","arguments":{"command":"echo done"}},
            {"type":"toolCall","id":"failed","name":"bash","arguments":{"command":"false"}},
            {"type":"toolCall","id":"waiting","name":"bash","arguments":{"command":"pwd"}},
            {"type":"toolCall","id":"rpc-done","name":"bash","arguments":{"command":"echo rpc"}}
        ]});
        let mut stage = Stage::new(options(None));
        stage.start();
        stage.input(user_message("run commands"));
        stage.input(json!({"type":"message_end","message":assistant}));
        stage.input(approval_request("u1", "waiting"));
        stage.input(json!({"type":"tool_execution_end","toolCallId":"rpc-done","toolName":"bash",
            "result":{"content":"rpc output"},"isError":false,"durationMs":4}));
        assert_eq!(stage.live.activity(), Activity::Waiting);

        let mut restored = PiDriver::new(options(Some("/sessions/a.jsonl")));
        restored.restore(Some(json!({"messages":[user_message("run commands")["message"], assistant,
            {"role":"toolResult","toolCallId":"done","content":"done","durationMs":5},
            {"role":"toolResult","toolCallId":"failed","content":"failed","isError":true}
        ]})), &[stage.log]);
        assert_eq!(restored.items().len(), 5);
        assert_eq!((tool(&restored, 1).status, tool(&restored, 1).duration_ms), (ToolStatus::Done, Some(5)));
        assert_eq!((tool(&restored, 2).status, tool(&restored, 2).output.as_str()), (ToolStatus::Failed, "failed"));
        let stopped = tool(&restored, 3);
        assert_eq!(stopped.status, ToolStatus::Stopped);
        assert_eq!(stopped.approval_request, None);
        assert_eq!(stopped.approval, None);
        assert_eq!((tool(&restored, 4).status, tool(&restored, 4).output.as_str()), (ToolStatus::Done, "rpc output"));
        assert_eq!(restored.activity(), Activity::Idle);
    }

    #[test]
    fn restore_preserves_a_handoff_cancel_even_when_pi_serializes_an_abort_result() {
        let assistant = json!({"role":"assistant","stopReason":"toolUse","content":[
            {"type":"toolCall","id":"cmd","name":"bash","arguments":{"command":"pwd"}}
        ]});
        let mut stage = Stage::new(options(None));
        stage.start();
        stage.input(user_message("list directory"));
        stage.input(json!({"type":"message_end","message":assistant}));
        stage.input(approval_request("u1", "cmd"));
        stage.interrupt();
        stage.input(json!({"type":"tool_execution_end","toolCallId":"cmd","toolName":"bash",
            "result":{"content":"Operation aborted"},"isError":true}));
        stage.input(json!({"type":"agent_settled","aborted":true}));

        let mut restored = PiDriver::new(options(None));
        restored.restore(Some(json!({"messages":[user_message("list directory")["message"], assistant,
            {"role":"toolResult","toolCallId":"cmd","content":"Operation aborted","isError":true}
        ]})), &[stage.log]);
        let stopped = tool(&restored, 1);
        assert_eq!(stopped.status, ToolStatus::Stopped);
        assert_eq!(stopped.approval, Some(ApprovalOutcome::Cancelled));
        assert_eq!(stopped.approval_request, None);
        assert_eq!(restored.activity(), Activity::Idle);
    }

    #[test]
    fn prompt_context_is_native_only_during_live_replay_and_restore() {
        let original = "继续\n\n【Dolina · 参考上下文】\n我自己粘贴的内容";
        let wire = format!("{original}\n\n{}历史摘要", agent_core::REFERENCE_HEADER);
        let mut stage = Stage::new(options(None));
        stage.start();
        stage.send(original);
        stage.input(response("p1", "prompt", json!({"disposition":"started"})));
        stage.input(json!({"type":"agent_start"}));
        let echo = user_message(&wire);
        stage.input(echo.clone());
        stage.input(json!({"type":"message_end","message":echo["message"]}));
        let check = |driver: &PiDriver| {
            let row = &driver.items()[0];
            assert_eq!(row.kind, ItemKind::User { text: original.into() });
            assert_eq!(driver.native_fork_prompt(row.id), Some(wire.as_str()));
        };
        check(&stage.live);
        stage.assert_replays();
        for native in [None, Some(json!({"messages":[echo["message"],
            {"role":"user","timestamp":2,"content":wire}]}))] {
            let mut reopened = PiDriver::new(options(None));
            reopened.restore(native.clone(), std::slice::from_ref(&stage.log));
            check(&reopened);
            if native.is_some() {
                assert_eq!(reopened.items()[1].kind, ItemKind::User { text: wire.clone() });
            }
        }
    }

    #[test]
    fn ordinary_and_queued_prompts_keep_literal_context_headings() {
        let literal = "继续\n\n【Dolina · 参考上下文】\n例子";
        let mut stage = Stage::new(options(None));
        stage.start();
        stage.send(literal);
        stage.input(user_message(literal));
        stage.input(json!({"type":"agent_start"}));
        stage.send("继续");
        stage.send(literal);
        stage.input(user_message("继续"));
        stage.input(user_message(literal));
        let users: Vec<_> = stage.live.items().iter().filter_map(|item| match &item.kind {
            ItemKind::User { text } => Some(text.as_str()),
            _ => None,
        }).collect();
        assert_eq!(users, [literal, "继续", literal]);
        assert!(stage.live.native_prompts.is_empty());
        stage.assert_replays();
    }

    #[test]
    fn restore_merges_an_unfinished_tail_only_for_the_same_native_turn() {
        let mut stage = Stage::new(options(None));
        stage.start();
        stage.send("repeat");
        stage.input(user_message("repeat"));
        stage.input(delta("text_delta", 0, "partial"));
        let mut reopened = PiDriver::new(options(None));
        reopened.restore(Some(json!({ "messages": [user_message("repeat")["message"]] })), &[stage.log.clone()]);
        assert_eq!(reopened.items().len(), 3); // user, partial reply, exit notice
        assert_eq!(reopened.items()[1].kind, ItemKind::Assistant { text: "partial".into(), streaming: false });
        let mut other = PiDriver::new(options(None));
        other.restore(Some(json!({ "messages": [
            { "role": "user", "content": "repeat", "timestamp": 2 },
        ] })), &[stage.log]);
        assert_eq!(other.items().len(), 1);
    }

    #[test]
    fn replay_keeps_unfinished_streams_without_logging_accumulated_snapshots() {
        let mut stage = Stage::new(options(None));
        stage.start();
        stage.send("stream");
        stage.input(json!({ "type": "agent_start" }));
        stage.input(json!({ "type": "tool_execution_start", "toolCallId": "c1", "toolName": "bash", "args": {} }));
        let output = format!("{}末尾", "中".repeat(agent_core::text::MAX_TOOL_OUTPUT));
        stage.input(json!({
            "type": "tool_execution_update", "toolCallId": "c1",
            "partialResult": { "content": [{ "type": "text", "text": output }], "details": { "omitted": true } }
        }));
        stage.input(json!({
            "type": "message_update",
            "message": { "omitted": true },
            "assistantMessageEvent": { "type": "text_delta", "contentIndex": 0, "delta": "还没写完", "partial": { "omitted": true } }
        }));
        stage.input(json!({ "type": "message_update", "usage": { "output": 11 }, "assistantMessageEvent": { "type": "done" } }));
        assert_eq!(stage.live.state().live.as_ref().unwrap().output_tokens(), 11);
        stage.assert_replays();

        let at = stage.tick();
        stage.record(Record::Exit { at, code: Some(1), stderr: String::new() });
        stage.assert_replays();
        assert_eq!(tool(&stage.live, 0).output, tail(output));
        assert!(matches!(&stage.live.items()[1].kind, ItemKind::Assistant { text, .. } if text == "还没写完"));
        assert!(stage.log.iter().all(|record| !serde_json::to_string(record).unwrap().contains("omitted")));
        assert!(stage.log.iter().all(|record| serde_json::to_string(record).unwrap().len() < 70_000));
    }

    #[test]
    fn stop_cancels_what_waits_and_gives_back_the_queue() {
        let mut stage = Stage::new(options(None));
        stage.start();
        stage.send("go");
        stage.input(response("p1", "prompt", json!({ "disposition": "started" })));
        stage.input(json!({ "type": "agent_start" }));
        stage.input(approval_request("u1", "c9"));
        stage.input(json!({ "type": "extension_ui_request", "id": "u2", "method": "confirm", "title": "Sure?", "timeout": 5000 }));
        stage.input(json!({ "type": "queue_update", "steering": ["later"], "followUp": [] }));
        assert_eq!(stage.live.state().queue.steering, ["later"]);
        assert_eq!(stage.live.activity(), Activity::Waiting);

        let frames = stage.interrupt();
        let kinds: Vec<&str> = frames.iter().map(|frame| frame["type"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["extension_ui_response", "extension_ui_response", "clear_queue", "abort"]);
        assert_eq!(frames[0], json!({ "type": "extension_ui_response", "id": "u1", "cancelled": true }));
        let stopped = tool(&stage.live, 0);
        assert_eq!((stopped.status, stopped.approval.clone()), (ToolStatus::Stopped, Some(ApprovalOutcome::Cancelled)));
        assert!(matches!(&stage.live.items()[1].kind, ItemKind::Question(question) if question.answer == Some(QuestionAnswer::Cancelled)));

        let clear_id = frames[2]["id"].as_str().unwrap().to_string();
        stage.input(response(&clear_id, "clear_queue", json!({ "steering": ["later"], "followUp": ["after"] })));
        stage.input(json!({ "type": "agent_settled", "aborted": true }));
        assert_eq!(stage.live.items().last().unwrap().kind, ItemKind::Notice { level: Level::Info, text: "已停止".into() });
        let signals = stage.live.take_signals();
        assert!(signals.contains(&Signal::RestoreDraft("later\n\nafter".into())));
        assert!(!signals.contains(&Signal::Finished));
        stage.assert_replays();
    }

    #[test]
    fn questions_keep_how_they_were_answered() {
        let mut stage = Stage::new(options(None));
        stage.start();
        stage.input(json!({ "type": "extension_ui_request", "id": "q1", "method": "confirm", "title": "Continue?" }));
        stage.input(json!({ "type": "extension_ui_request", "id": "q2", "method": "input", "title": "Name", "prefill": "x" }));
        stage.input(json!({ "type": "extension_ui_request", "id": "q3", "method": "select", "title": "Pick", "options": ["a", "b"], "timeout": 10 }));
        stage.input(json!({ "type": "extension_ui_request", "id": "n1", "method": "notify", "message": "hello" }));
        assert_eq!(stage.live.items().len(), 3);
        assert_eq!(stage.live.take_signals(), vec![Signal::Notify("hello".into())]);

        let confirmed = stage.respond("q1", Answer::Question { answer: QuestionAnswer::Confirmed(false) });
        assert_eq!(confirmed, vec![json!({ "type": "extension_ui_response", "id": "q1", "confirmed": false })]);
        let skipped = stage.respond("q2", Answer::Question { answer: QuestionAnswer::Skipped });
        assert_eq!(skipped, vec![json!({ "type": "extension_ui_response", "id": "q2", "cancelled": true })]);
        assert!(stage.respond("q3", Answer::Question { answer: QuestionAnswer::TimedOut }).is_empty());

        let answers: Vec<Option<QuestionAnswer>> = stage
            .live
            .items()
            .iter()
            .map(|item| match &item.kind {
                ItemKind::Question(question) => question.answer.clone(),
                _ => None,
            })
            .collect();
        // A skip goes out as a cancel, but stays a skip.
        assert_eq!(
            answers,
            [Some(QuestionAnswer::Confirmed(false)), Some(QuestionAnswer::Skipped), Some(QuestionAnswer::TimedOut)]
        );
        assert_eq!(stage.live.activity(), Activity::Idle);
        stage.assert_replays();
    }

    #[test]
    fn settings_chosen_before_start_go_out_once_it_starts() {
        let mut stage = Stage::new(options(None));
        let model = agent_core::ModelInfo { id: "m2".into(), provider: "prov".into(), ..Default::default() };
        let other = agent_core::ModelInfo { id: "m3".into(), provider: "prov".into(), ..Default::default() };
        for option in [
            ChatOption::Model(model),
            ChatOption::Effort(agent_core::Effort::Low),
            ChatOption::Model(other),
            ChatOption::Mode(PermissionMode::Bypass),
        ] {
            assert!(stage.live.set_option(&option).unwrap().is_empty());
            stage.record(Record::Setting { at: 1, option });
        }
        assert!(stage.live.due().is_empty());
        assert_eq!(stage.live.state().mode, PermissionMode::Bypass);
        assert_eq!(stage.live.state().model.as_ref().map(|model| model.id.as_str()), Some("m3"));

        stage.start();
        let sent = stage.sent();
        assert_eq!(sent, vec![
            json!({ "type": "set_thinking_level", "level": "low", "id": "p1" }),
            json!({ "type": "set_model", "provider": "prov", "modelId": "m3", "id": "p2" }),
        ]);
        assert!(stage.live.due().is_empty());

        // While running, the mode goes to the extension as a command, not a turn.
        let frames = stage.live.set_option(&ChatOption::Mode(PermissionMode::ReadOnly)).unwrap();
        assert_eq!(frames, vec![json!({ "type": "prompt", "message": "/dolina-approval read", "id": "p3" })]);
        stage.record(Record::Setting { at: 2, option: ChatOption::Mode(PermissionMode::ReadOnly) });
        stage.out(frames[0].clone());
        assert_eq!(stage.live.activity(), Activity::Idle);
        assert_eq!(stage.live.state().title, None);
        stage.assert_replays();
    }

    #[test]
    fn a_reopened_session_shows_its_history_then_reads_its_state() {
        let mut stage = Stage::new(options(Some("/sessions/a.jsonl")));
        let at = stage.tick();
        stage.record(Record::Import { at, frame: json!({ "messages": [
            { "role": "user", "content": "first", "timestamp": 1000 },
            { "role": "assistant", "timestamp": 2000, "durationMs": 500, "usage": { "input": 5, "output": 7, "cacheRead": 5 },
              "content": [{ "type": "text", "text": "sure" }, { "type": "toolCall", "id": "c1", "name": "read", "arguments": { "path": "a.rs" } }] },
            { "role": "toolResult", "toolCallId": "c1", "content": [{ "type": "text", "text": "fn main() {}" }], "isError": false, "durationMs": 3 },
            { "role": "bashExecution", "command": "ls", "output": "a.rs", "exitCode": 1 },
            { "role": "compactionSummary", "summary": "s" },
            { "role": "assistant", "content": [], "stopReason": "aborted", "timestamp": 3000 }
        ] }) });
        let live = &stage.live;
        assert_eq!(live.items().len(), 6);
        assert_eq!(tool(live, 2).status, ToolStatus::Done);
        assert_eq!(tool(live, 2).output, "fn main() {}");
        assert_eq!((tool(live, 3).name.as_str(), tool(live, 3).status), ("bash", ToolStatus::Failed));
        assert_eq!(live.items()[5].kind, ItemKind::Notice { level: Level::Info, text: "已停止".into() });
        let summary = live.state().last_turn.expect("history totals");
        assert_eq!((summary.input, summary.output, summary.total.as_millis()), (10, 7, 2000));
        assert!(!live.state().synced);

        stage.start();
        let kinds: Vec<Value> = stage.sent().iter().map(|frame| frame["type"].clone()).collect();
        assert_eq!(kinds, [json!("get_state"), json!("get_session_stats"), json!("get_commands")]);
        stage.input(response("p1", "get_state", state_data()));
        assert!(!stage.live.state().synced);
        stage.input(json!({ "type": "response", "id": "p2", "command": "get_session_stats", "success": false, "error": "no" }));
        stage.input(response("p3", "get_commands", json!({ "commands": [
            { "name": "skill:diff-review", "description": "Review changes", "source": "skill" },
            { "name": "dolina-approval", "source": "extension" }
        ] })));
        assert!(stage.live.state().synced);
        assert_eq!(stage.live.state().commands, [agent_core::AgentCommand {
            name: "skill:diff-review".into(), description: "Review changes".into(), hint: None,
        }]);
        assert_eq!(stage.live.state().model.as_ref().map(|model| model.id.as_str()), Some("m1"));
        stage.assert_replays();
    }

    #[test]
    fn an_exit_mid_turn_settles_everything() {
        let mut stage = Stage::new(options(None));
        stage.start();
        stage.send("go");
        stage.input(json!({ "type": "agent_start" }));
        stage.input(json!({ "type": "tool_execution_start", "toolCallId": "c1", "toolName": "bash", "args": { "command": "sleep 9" } }));
        let at = stage.tick();
        stage.record(Record::Exit { at, code: Some(1), stderr: "boom".into() });
        let live = &stage.live;
        assert_eq!(tool(live, 0).status, ToolStatus::Stopped);
        assert_eq!(live.items()[1].kind, ItemKind::Notice { level: Level::Error, text: "pi 意外退出（退出码 1）".into() });
        assert_eq!(live.activity(), Activity::Idle);
        assert!(live.state().last_turn.is_some());
        assert!(live.send(&UserMessage { text: "again".into(), follow_up: false, references: vec![], images: Vec::new() }).is_err());
        stage.assert_replays();
    }

    #[test]
    fn a_failed_prompt_and_session_commands_report_back() {
        let mut stage = Stage::new(options(None));
        stage.start();
        stage.send("hi");
        stage.input(json!({ "type": "response", "id": "p1", "command": "prompt", "success": false, "error": "no model" }));
        assert_eq!(stage.live.items()[0].kind, ItemKind::Notice { level: Level::Error, text: "发送失败：prompt failed: no model".into() });
        assert_eq!(stage.live.activity(), Activity::Idle);

        let fork = stage.live.command(&SessionCommand::Fork).unwrap();
        let id = fork[0]["id"].as_str().unwrap().to_string();
        stage.out(fork[0].clone());
        stage.input(response(&id, "clone", json!({ "cancelled": false })));
        assert_eq!(stage.live.state().title.as_deref(), Some("hi 副本"));
        let export = stage.live.command(&SessionCommand::ExportHtml).unwrap();
        let id = export[0]["id"].as_str().unwrap().to_string();
        stage.out(export[0].clone());
        stage.input(response(&id, "export_html", json!({ "path": "/tmp/a.html" })));
        let signals = stage.live.take_signals();
        assert_eq!(signals, vec![Signal::RestoreDraft("hi".into()), Signal::Forked, Signal::Notify("已复制会话，接下来在副本里继续".into()), Signal::Notify("已导出到 /tmp/a.html".into())]);
        stage.assert_replays();
    }

    #[test]
    fn compaction_reports_only_measured_usage_and_survives_native_reopen_once() {
        let mut stage = Stage::new(options(None));
        stage.start();
        let user = json!({"role":"user","content":[{"type":"text","text":"first"}],"timestamp":1001});
        stage.input(json!({"type":"message_start","message":user}));
        let compact = stage.live.command(&SessionCommand::Compact { instructions: None }).unwrap().remove(0);
        let id = compact["id"].as_str().unwrap().to_owned();
        stage.out(compact);
        assert_eq!(stage.live.activity(), Activity::Running);
        stage.input(json!({"type":"compaction_start","reason":"manual"}));
        stage.input(json!({"type":"compaction_end","aborted":false}));
        assert!(!stage.sent().iter().any(|frame| frame["type"] == "get_session_stats"));
        stage.input(response(&id, "compact", json!({"tokensBefore":12000})));
        let stats = stage.sent().into_iter().rev().find(|frame| frame["type"] == "get_session_stats").unwrap();
        assert!(!stage.live.take_signals().iter().any(|signal| matches!(signal, Signal::Compacted { .. })));
        stage.input(response(stats["id"].as_str().unwrap(), "get_session_stats",
            json!({"contextUsage":{"tokens":null,"contextWindow":64000,"percent":null}})));
        assert_eq!(stage.live.take_signals(), vec![Signal::Compacted { before: Some(12000), after: None, auto: false }]);
        assert_eq!(stage.live.activity(), Activity::Idle);
        let note = "已压缩上下文 12k → —".to_string();
        stage.record(Record::Note { at: 1099, level: Level::Info, text: note.clone() });
        let mut restored = PiDriver::new(options(None));
        restored.restore(Some(json!({"messages":[user]})), &[stage.log]);
        assert_eq!(restored.items().iter().filter(|item| matches!(&item.kind,
            ItemKind::Notice { text, .. } if text == &note)).count(), 1);
    }
}
