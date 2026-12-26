use std::collections::{BTreeMap, VecDeque};

use agent_core::*;
use serde_json::{Value, json};

use crate::{mode_from_native, mode_name, models, valid_session};

pub fn control(id: &str, request: Value) -> Value {
    json!({"type":"control_request","request_id":id,"request":request})
}

fn permission(id: &str, decision: Value) -> Value {
    json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":decision}})
}

fn deny(id: &str, reason: &str) -> Value {
    permission(id, json!({"behavior":"deny","message":reason}))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Offline,
    Start,
    Initializing,
    Ready,
}

struct Approval {
    item: usize,
    input: Value,
    tool_id: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Block {
    Text,
    Thinking,
}

struct Streamed {
    kind: Block,
    item: usize,
    finalized: bool,
}

pub struct ClaudeDriver {
    preferences: Option<String>,
    runtime: Option<SearchHooks>,
    phase: Phase,
    state: ChatState,
    start_error: Option<String>,
    want_mode: Option<PermissionMode>,
    want_model: Option<ModelInfo>,
    setting: Option<ChatOption>,
    setting_id: u64,
    resume: Option<String>,
    items: Vec<ChatItem>,
    changes: Vec<ItemChange>,
    signals: Vec<Signal>,
    parent_stream: String,
    blocks: BTreeMap<u64, Streamed>,
    tools: BTreeMap<String, usize>,
    subagents: BTreeMap<String, Value>,
    subagent_started: BTreeMap<usize, u64>,
    task_calls: BTreeMap<String, String>,
    approvals: BTreeMap<String, Approval>,
    owed: Vec<Value>,
    queue: VecDeque<(u64, UserMessage)>,
    next_queue: u64,
    stopping: bool,
    interrupt_sent: bool,
    answered: bool,
    context_due: bool,
    manual_compaction: bool,
    compact_boundary_seen: bool,
}

impl ClaudeDriver {
    pub fn new(options: DriverOptions) -> Self {
        let mut state = ChatState::new(options.mode);
        state.title = options.title;
        Self {
            phase: Phase::Offline,
            state,
            start_error: None,
            preferences: None,
            runtime: None,
            resume: options.resume,
            want_mode: None,
            want_model: None,
            setting: None,
            setting_id: 0,
            items: vec![],
            changes: vec![],
            signals: vec![],
            parent_stream: String::new(),
            blocks: BTreeMap::new(),
            tools: BTreeMap::new(),
            subagents: BTreeMap::new(),
            subagent_started: BTreeMap::new(),
            task_calls: BTreeMap::new(),
            approvals: BTreeMap::new(),
            owed: vec![],
            queue: VecDeque::new(),
            next_queue: 0,
            stopping: false,
            interrupt_sent: false,
            answered: false,
            context_due: false,
            manual_compaction: false,
            compact_boundary_seen: false,
        }
    }

    fn add(&mut self, kind: ItemKind) -> usize {
        let item = self.items.len();
        let id = item as u64 + 1;
        self.items.push(ChatItem {
            id,
            revision: 0,
            sent_at: None,
            kind,
        });
        self.changes.push(ItemChange::Added(id));
        item
    }

    fn changed(&mut self, item: usize) {
        self.items[item].revision += 1;
        self.changes.push(ItemChange::Updated(self.items[item].id));
    }

    fn notice(&mut self, level: Level, text: impl Into<String>) {
        self.add(ItemKind::Notice {
            level,
            text: text.into(),
        });
    }

    fn update_block(&mut self, item: usize, body: &str, replace: bool, done: bool) {
        if let ItemKind::Assistant { text, streaming } | ItemKind::Reasoning { text, streaming } =
            &mut self.items[item].kind
        {
            if replace {
                text.clear();
            }
            text.push_str(body);
            *streaming = !done;
            self.changed(item);
        }
    }

    fn finish_blocks(&mut self) {
        for (_, block) in std::mem::take(&mut self.blocks) {
            if !block.finalized {
                self.update_block(block.item, "", false, true);
            }
        }
    }

    fn new_block(&mut self, kind: Block, text: &str, streaming: bool) -> usize {
        if kind == Block::Text && !text.is_empty() {
            self.answered = true;
        }
        self.add(match kind {
            Block::Text => ItemKind::Assistant {
                text: text.into(),
                streaming,
            },
            Block::Thinking => ItemKind::Reasoning {
                text: text.into(),
                streaming,
            },
        })
    }

    fn stream(&mut self, at: u64, event: &Value) {
        if event["type"] == "message_start" {
            self.finish_blocks();
            self.parent_stream = event["message"]["id"].as_str().unwrap_or_default().into();
            return;
        }
        let Some(index) = event["index"].as_u64() else {
            return;
        };
        let block = &event["content_block"];
        let delta = &event["delta"];
        let (kind, text) = match (
            event["type"].as_str(),
            block["type"].as_str(),
            delta["type"].as_str(),
        ) {
            (Some("content_block_start"), Some("text"), _) => (Block::Text, &block["text"]),
            (Some("content_block_start"), Some("thinking"), _) => {
                (Block::Thinking, &block["thinking"])
            }
            (Some("content_block_delta"), _, Some("text_delta")) => (Block::Text, &delta["text"]),
            (Some("content_block_delta"), _, Some("thinking_delta")) => {
                (Block::Thinking, &delta["thinking"])
            }
            _ => return,
        };
        let Some(text) = text.as_str().filter(|text| !text.is_empty()) else {
            return;
        };
        if let Some(live) = &mut self.state.live {
            live.token_arrived(at);
            live.add_chars(text.chars().count());
        }
        if kind == Block::Text {
            self.answered = true;
        }
        match self.blocks.get(&index) {
            Some(block) if !block.finalized => self.update_block(block.item, text, false, false),
            Some(_) => {}
            None => {
                let item = self.new_block(kind, text, true);
                self.blocks.insert(
                    index,
                    Streamed {
                        kind,
                        item,
                        finalized: false,
                    },
                );
            }
        }
    }

    fn assistant(&mut self, at: u64, message: &Value, parent: Option<&str>) {
        let is_main = parent.is_none();
        let is_streamed_message =
            is_main && message["id"].as_str() == Some(self.parent_stream.as_str());
        for block in message["content"].as_array().into_iter().flatten() {
            let (kind, text) = match block["type"].as_str() {
                Some("tool_use") => {
                    if let (Some(id), Some(name)) = (block["id"].as_str(), block["name"].as_str()) {
                        let item = self.ensure_tool(id, name, &block["input"]);
                        if let ItemKind::Tool(tool) = &mut self.items[item].kind {
                            if matches!(name, "Agent" | "Task") && tool.status == ToolStatus::Running {
                                self.subagent_started.entry(item).or_insert(at);
                            }
                            if let Some(parent) = parent.filter(|p| *p != id)
                                && tool.input.is_object() && tool.input["parent_tool_use_id"] != parent
                            {
                                tool.input["parent_tool_use_id"] = json!(parent);
                                self.changed(item);
                            }
                        }
                    }
                    continue;
                }
                Some("text") if is_main => (Block::Text, &block["text"]),
                Some("thinking") if is_main => (Block::Thinking, &block["thinking"]),
                _ => continue,
            };
            let Some(text) = text.as_str().filter(|text| !text.is_empty()) else {
                continue;
            };
            if kind == Block::Text {
                self.answered = true;
            }
            let streamed = is_streamed_message
                .then(|| {
                    self.blocks
                        .values_mut()
                        .find(|block| block.kind == kind && !block.finalized)
                })
                .flatten();
            if let Some(streamed) = streamed {
                streamed.finalized = true;
                let item = streamed.item;
                self.update_block(item, text, true, true);
            } else {
                self.new_block(kind, text, false);
            }
        }
        if is_main {
            self.state
                .stats
                .get_or_insert_with(Stats::default)
                .assistant_messages += 1;
        }
    }

    fn ensure_tool(&mut self, id: &str, name: &str, input: &Value) -> usize {
        if let Some(&item) = self.tools.get(id) {
            // The system announcement may precede the assistant's complete tool input.
            if matches!(name, "Agent" | "Task")
                && let ItemKind::Tool(tool) = &mut self.items[item].kind
                && matches!(tool.name.as_str(), "Agent" | "Task")
                && let Some(fields) = input.as_object()
            {
                let mut merged = tool.input.clone();
                for (key, value) in fields {
                    if !value.is_null() && (merged[key].is_null()
                        || key == "subagent_type" && merged[key] == "general-purpose")
                    {
                        merged[key] = value.clone();
                    }
                }
                if let Some(display) = merged["subagent_type"].as_str().and_then(|t| self.subagents.get(t)) {
                    merged["dolina_subagent"] = display.clone();
                }
                if merged["run_in_background"] == true {
                    merged["background_subagent"] = json!(true);
                }
                if merged != tool.input {
                    tool.input = merged;
                    self.changed(item);
                }
            }
            return item;
        }
        let (name, kind) = match name {
            "Bash" => ("bash", ToolKind::Execute),
            "Read" => ("read", ToolKind::Read),
            "Edit" | "MultiEdit" => ("edit", ToolKind::Edit),
            "Write" => ("write", ToolKind::Edit),
            "Glob" | "Grep" => (name, ToolKind::Search),
            "WebFetch" | "WebSearch" => (name, ToolKind::Fetch),
            _ => (name, ToolKind::Other),
        };
        let mut normalized = input.clone();
        if matches!(name, "Agent" | "Task") {
            if !normalized.is_object() {
                normalized = json!({});
            }
            let agent = input["subagent_type"].as_str().filter(|s| !s.is_empty()).unwrap_or("general-purpose");
            normalized["subagent_type"] = json!(agent);
            if input["run_in_background"] == true {
                normalized["background_subagent"] = json!(true);
            }
            if let Some(display) = self.subagents.get(agent) {
                normalized["dolina_subagent"] = display.clone();
            }
        }
        let locations = input["file_path"]
            .as_str()
            .map(|path| {
                normalized["path"] = json!(path);
                vec![ToolLocation {
                    path: path.into(),
                    line: None,
                }]
            })
            .unwrap_or_default();
        let item = self.add(ItemKind::Tool(Tool {
            call_id: id.into(),
            name: name.into(),
            input: normalized,
            output: String::new(),
            status: ToolStatus::Running,
            duration_ms: None,
            kind: Some(kind),
            locations,
            diffs: vec![],
            approval_request: None,
            approval_prompt: None,
            approval: None,
        }));
        self.tools.insert(id.into(), item);
        self.state
            .stats
            .get_or_insert_with(Stats::default)
            .tool_calls += 1;
        item
    }

    fn tool_results(&mut self, at: u64, message: &Value) {
        for block in message["content"].as_array().into_iter().flatten() {
            if block["type"] != "tool_result" {
                continue;
            }
            let Some(&item) = block["tool_use_id"]
                .as_str()
                .and_then(|id| self.tools.get(id))
            else {
                continue;
            };
            if let ItemKind::Tool(tool) = &mut self.items[item].kind {
                if matches!(tool.name.as_str(), "Agent" | "Task") {
                    if tool.input["background_subagent"] == true && block["is_error"] != true {
                        continue;
                    }
                    if matches!(tool.status, ToolStatus::Done | ToolStatus::Failed | ToolStatus::Stopped | ToolStatus::Denied) {
                        // A foreground status patch can arrive before the actual answer.
                        if tool.status == ToolStatus::Done && tool.output.is_empty() && block["is_error"] != true {
                            tool.output = content_text(&block["content"]);
                            self.changed(item);
                        }
                        continue;
                    }
                }
                if tool.status != ToolStatus::Denied {
                    tool.status = if block["is_error"] == true {
                        ToolStatus::Failed
                    } else {
                        ToolStatus::Done
                    };
                }
                tool.output = content_text(&block["content"]);
                if let Some(start) = self.subagent_started.remove(&item) {
                    tool.duration_ms = Some(at.saturating_sub(start));
                }
                self.changed(item);
            }
        }
    }

    fn subagent_event(&mut self, at: u64, frame: &Value) {
        let start = frame["subtype"] == "task_started";
        let data = if frame["subtype"] == "task_updated" { &frame["patch"] } else { frame };
        let role = data["subagent_type"].as_str().or_else(|| data["agent_type"].as_str());
        let agent = match data["task_type"].as_str() {
            Some("local_agent" | "local_subagent" | "subagent" | "teammate") => true,
            Some(_) => return, // Shell, monitor and workflow frames share this protocol.
            None => role.is_some(),
        };
        if frame["ambient"] == true || frame["skip_transcript"] == true { return; }
        let task = frame["task_id"].as_str().filter(|id| !id.is_empty());
        let known = task.and_then(|key| self.task_calls.get(key));
        let call = frame["tool_use_id"].as_str().or_else(|| data["tool_use_id"].as_str())
            .filter(|id| !id.is_empty());
        // Resuming a task mints a new tool call. Late events from its old call
        // must not finish the new one.
        if !start && call.zip(known).is_some_and(|(id, current)| id != current && Some(current.as_str()) != task) {
            return;
        }
        let known = known.map(String::as_str);
        let id = if start {
            call.or(known).or(task)
        } else {
            known.or(call)
        };
        let Some(id) = id.map(str::to_owned) else { return; };
        let bind_task = known != Some(id.as_str());
        let existing = self.tools.get(&id).copied();
        if let Some(item) = existing {
            if !matches!(&self.items[item].kind, ItemKind::Tool(t) if matches!(t.name.as_str(), "Agent" | "Task")) {
                return;
            }
        } else if !start || !agent {
            return;
        }
        let parent = frame["parent_tool_use_id"].as_str().or_else(|| {
            self.task_calls.get(frame["parent_task_id"].as_str()?).map(String::as_str)
        });
        let item = if let Some(item) = existing && !start && role.is_none() && parent.is_none() {
            // Frequent progress frames do not change the prompt or identity.
            item
        } else {
            let mut input = json!({"subagent_type":role, "parent_tool_use_id":parent.filter(|p| *p != id)});
            if start {
                input["description"] = data["description"].clone();
                input["prompt"] = data["prompt"].clone();
            }
            self.ensure_tool(&id, "Agent", &input)
        };
        if let Some(key) = task && bind_task {
            self.task_calls.insert(key.into(), id);
        }
        let ItemKind::Tool(tool) = &mut self.items[item].kind else { return; };
        if tool.status == ToolStatus::Denied { return; }
        if tool.status == ToolStatus::Running {
            self.subagent_started.entry(item).or_insert(at);
            if data["is_backgrounded"] == true && tool.input["background_subagent"] != true {
                tool.input["background_subagent"] = json!(true);
                self.changed(item);
            }
        }
        let ItemKind::Tool(tool) = &mut self.items[item].kind else { return; };
        let notification = frame["subtype"] == "task_notification";
        if !notification && (frame["subtype"] != "task_updated"
            || tool.input["background_subagent"] == true || tool.status != ToolStatus::Running)
        {
            return;
        }
        let status = match data["status"].as_str() {
            Some("completed") => ToolStatus::Done,
            Some("failed") => ToolStatus::Failed,
            Some("stopped" | "killed") => ToolStatus::Stopped,
            _ => return,
        };
        let duration = data["usage"]["duration_ms"].as_u64().or(tool.duration_ms)
            .or_else(|| self.subagent_started.get(&item).map(|start| at.saturating_sub(*start)));
        self.subagent_started.remove(&item);
        let summary = data["summary"].as_str().or_else(|| data["error"].as_str()).filter(|s| !s.is_empty());
        if tool.status != status || tool.duration_ms != duration || summary.is_some_and(|s| s != tool.output) {
            tool.status = status;
            tool.duration_ms = duration;
            if let Some(summary) = summary { tool.output = summary.into(); }
            self.changed(item);
        }
    }

    fn background_work(&self, item: usize) -> bool {
        let ItemKind::Tool(tool) = &self.items[item].kind else { return false; };
        if tool.status != ToolStatus::Running { return false; }
        let mut current = tool;
        // Bound traversal even for a malformed cyclic parent graph.
        for _ in 0..=self.subagent_started.len() {
            if current.input["background_subagent"] == true && matches!(current.name.as_str(), "Agent" | "Task") {
                return true;
            }
            let Some(parent) = current.input["parent_tool_use_id"].as_str().and_then(|id| self.tools.get(id)) else { break; };
            let ItemKind::Tool(owner) = &self.items[*parent].kind else { break; };
            if owner.status != ToolStatus::Running { break; }
            current = owner;
        }
        false
    }

    fn request_approval(&mut self, frame: &Value) {
        let Some(id) = frame["request_id"].as_str() else {
            return;
        };
        let request = &frame["request"];
        let Some(name) = request["tool_name"]
            .as_str()
            .filter(|_| request["subtype"] == "can_use_tool")
        else {
            self.owed.push(
                json!({"type":"control_response","response":{"subtype":"error","request_id":id,
                "error":"Dolina does not implement this host request"}}),
            );
            return;
        };
        if self.stopping || name == "AskUserQuestion" {
            self.owed.push(deny(
                id,
                if self.stopping {
                    "The user stopped the turn."
                } else {
                    "Ask the user in a regular chat message instead."
                },
            ));
            return;
        }
        if self.approvals.contains_key(id) {
            return;
        }
        let input = request["input"].clone();
        let tool_id = request["tool_use_id"].as_str().map(str::to_owned);
        let item = self.ensure_tool(tool_id.as_deref().unwrap_or(id), name, &input);
        if let ItemKind::Tool(tool) = &mut self.items[item].kind {
            tool.status = ToolStatus::AwaitingApproval;
            tool.approval_request = Some(id.into());
            tool.approval_prompt = Some(ApprovalPrompt {
                title: if name == "ExitPlanMode" {
                    "批准 Claude Code 的计划".into()
                } else {
                    format!("允许 Claude Code 使用 {name}？")
                },
                target: input["command"]
                    .as_str()
                    .or(input["file_path"].as_str())
                    .unwrap_or(name)
                    .into(),
                detail: input["plan"]
                    .as_str()
                    .or(request["description"].as_str())
                    .or(request["decision_reason"].as_str())
                    .unwrap_or_default()
                    .into(),
                choices: vec![ApprovalChoice::Allow, ApprovalChoice::Deny],
                denial_stops_turn: false,
                allow_for_turn: false,
            });
            self.changed(item);
        }
        self.approvals.insert(
            id.into(),
            Approval {
                item,
                input,
                tool_id,
            },
        );
        self.signals
            .push(Signal::Notify("Claude Code 正在等待你的确认".into()));
    }

    fn resolve(&mut self, id: &str, outcome: ApprovalOutcome) {
        if let Some(approval) = self.approvals.remove(id)
            && let ItemKind::Tool(tool) = &mut self.items[approval.item].kind
        {
            tool.status = match &outcome {
                ApprovalOutcome::Allowed { .. } => ToolStatus::Running,
                ApprovalOutcome::Denied { .. } => ToolStatus::Denied,
                ApprovalOutcome::Cancelled => ToolStatus::Stopped,
            };
            tool.approval = Some(outcome);
            tool.approval_request = None;
            self.changed(approval.item);
        }
    }

    fn finish(&mut self, at: u64, result: Option<&Value>) {
        self.finish_blocks();
        for request in self.approvals.keys().cloned().collect::<Vec<_>>() {
            self.resolve(&request, ApprovalOutcome::Cancelled);
        }
        let failed = result.is_some_and(|result| {
            result["is_error"] == true
                || result["subtype"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("error"))
        });
        if let Some(result) = result {
            let usage = &result["usage"];
            let tokens = |key: &str| usage[key].as_u64().unwrap_or_default();
            let (input, output, cache_read, cache_write) = (
                tokens("input_tokens"),
                tokens("output_tokens"),
                tokens("cache_read_input_tokens"),
                tokens("cache_creation_input_tokens"),
            );
            if usage.is_object() {
                let stats = self.state.stats.get_or_insert_with(Stats::default);
                TokenTotals::add(&mut stats.tokens.input, usage["input_tokens"].as_u64());
                TokenTotals::add(&mut stats.tokens.output, usage["output_tokens"].as_u64());
                TokenTotals::add(&mut stats.tokens.cache_read, usage["cache_read_input_tokens"].as_u64());
                TokenTotals::add(&mut stats.tokens.cache_write, usage["cache_creation_input_tokens"].as_u64());
                if stats.tokens.input.is_some() && stats.tokens.output.is_some() {
                    stats.tokens.total = Some([stats.tokens.input, stats.tokens.output, stats.tokens.cache_read,
                        stats.tokens.cache_write].into_iter().flatten().fold(0, u64::saturating_add));
                }
            }
            if let Some(cost) = result["total_cost_usd"].as_f64() {
                self.state.stats.get_or_insert_with(Stats::default).cost = Some(cost);
            }
            if let Some(mut live) = self.state.live.take() {
                live.message_finished(
                    at,
                    Some(ReplyUsage {
                        input: input + cache_write,
                        output,
                        cache_read,
                    }),
                );
                self.state.finish_turn(&self.items, live.summary(at));
            }
            if failed && !self.stopping {
                let error = result["errors"]
                    .as_array()
                    .map(|errors| {
                        errors
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .filter(|s| !s.is_empty());
                self.notice(
                    Level::Error,
                    error
                        .as_deref()
                        .or(result["result"].as_str())
                        .unwrap_or("Claude Code 未能完成回复。"),
                );
            } else if !self.answered
                && !self.stopping
                && let Some(text) = result["result"].as_str().filter(|text| !text.is_empty())
            {
                self.new_block(Block::Text, text, false);
            }
        }
        for &item in &self.tools.values().copied().collect::<Vec<_>>() {
            if result.is_some() && !self.stopping && self.background_work(item) {
                continue;
            }
            if let ItemKind::Tool(tool) = &mut self.items[item].kind
                && matches!(tool.status, ToolStatus::Running | ToolStatus::Pending)
            {
                if let Some(start) = self.subagent_started.remove(&item) {
                    tool.duration_ms = Some(at.saturating_sub(start));
                }
                tool.status = if self.stopping || result.is_none() {
                    ToolStatus::Stopped
                } else if failed {
                    ToolStatus::Failed
                } else {
                    ToolStatus::Done
                };
                self.changed(item);
            }
        }
        let was_running = self.state.running;
        self.state.running = false;
        self.state.live = None;
        if was_running {
            self.signals.push(Signal::FilesChanged);
            if !self.stopping && result.is_some() {
                self.signals.push(Signal::Finished);
            }
        }
        self.stopping = false;
        self.interrupt_sent = false;
    }

    fn confirm_session(&mut self, frame: &Value) {
        let Some(id) = frame["session_id"].as_str().filter(|id| valid_session(id)) else {
            return;
        };
        if self
            .resume
            .as_deref()
            .is_some_and(|expected| id != expected)
        {
            self.state.native_confirmed = false;
            self.start_error = Some("Claude Code 返回了不同的会话 ID，已停止续聊。".into());
            self.phase = Phase::Offline;
            return;
        }
        self.state.provider_session_id = Some(id.into());
        self.state.native_confirmed = true;
    }

    fn received(&mut self, at: u64, frame: &Value) {
        match frame["type"].as_str() {
            Some("control_response") => {
                let response = &frame["response"];
                let success = response["subtype"] == "success";
                if response["request_id"] == "initialize" {
                    if success {
                        let data = &response["response"];
                        let catalog = models(data);
                        self.state.commands = catalog.commands;
                        if let Some(mode) = mode_from_native(&data["current_permission_mode"]) {
                            self.state.mode = mode;
                        }
                        if self.state.model.is_none() {
                            self.state.model = catalog.default_model;
                        }
                        // Claude loads --resume before accepting initialize. A missing
                        // target exits with an error instead of acknowledging the host.
                        if let Some(id) = &self.resume {
                            self.state.provider_session_id = Some(id.clone());
                            self.state.native_confirmed = true;
                        }
                        self.state.synced = true;
                        self.phase = Phase::Ready;
                        self.context_due = true;
                    } else {
                        self.start_error = Some(
                            response["error"]
                                .as_str()
                                .unwrap_or("Claude Code 握手失败。")
                                .into(),
                        );
                        self.phase = Phase::Offline;
                    }
                } else if response["request_id"] == "context-usage" {
                    if success {
                        let data = &response["response"];
                        self.state.reported_auto_compaction = data["isAutoCompactEnabled"].as_bool()
                            .map(|on| (on, data["autoCompactThreshold"].as_u64()));
                        if !self.state.compacting && !self.state.context_after_compaction
                            && let Some(tokens) = data["totalTokens"].as_u64()
                        {
                            self.state.set_context_usage(Some(tokens), data["rawMaxTokens"].as_u64().or(data["maxTokens"].as_u64()));
                        }
                    }
                } else if response["request_id"].as_str()
                    == Some(&format!("setting-{}", self.setting_id))
                    && let Some(option) = self.setting.take()
                {
                    if success {
                        match option {
                            ChatOption::Mode(mode) => self.state.mode = mode,
                            ChatOption::Model(model) => {
                                self.state.model = Some(model);
                                self.signals.push(Signal::ModelConfirmed);
                            }
                            _ => {}
                        }
                    } else {
                        self.notice(
                            Level::Warning,
                            response["error"]
                                .as_str()
                                .unwrap_or("Claude Code 未接受此设置。"),
                        );
                    }
                }
            }
            Some("system") => match frame["subtype"].as_str() {
                Some("task_started" | "task_progress" | "task_updated" | "task_notification") => self.subagent_event(at, frame),
                Some("compact_boundary") => {
                    if let Some(hooks) = &mut self.runtime { hooks.last = None; }
                    let metadata = &frame["compact_metadata"];
                    if !self.compact_boundary_seen {
                        self.compact_boundary_seen = true;
                        let before = metadata["pre_tokens"].as_u64().or(self.state.context_tokens());
                        let after = metadata["post_tokens"].as_u64();
                        self.state.compacted(after);
                        self.state.compacting = false;
                        self.signals.push(Signal::Compacted { before, after, auto: metadata["trigger"] == "auto" });
                    }
                }
                Some("init" | "status") => {
                    if frame["subtype"] == "status" { self.compaction_status(frame); }
                    self.confirm_session(frame);
                    if self.state.native_confirmed
                        && let Some(mode) = mode_from_native(&frame["permissionMode"])
                    {
                        self.state.mode = mode;
                    }
                }
                Some("session_title_changed") => {
                    if let Some(title) = frame["title"].as_str() {
                        self.state.title = Some(title.into());
                    }
                }
                _ => {}
            },
            Some("sdk_status") => self.compaction_status(frame),
            Some("stream_event") if frame["parent_tool_use_id"].is_null() => {
                self.stream(at, &frame["event"])
            }
            Some("assistant") => {
                self.assistant(at, &frame["message"], frame["parent_tool_use_id"].as_str())
            }
            Some("user") => self.tool_results(at, &frame["message"]),
            Some("control_request") => self.request_approval(frame),
            Some("control_cancel_request") => {
                if let Some(id) = frame["request_id"].as_str() {
                    self.resolve(id, ApprovalOutcome::Cancelled);
                }
            }
            Some("result") => {
                if self.phase != Phase::Ready && frame["is_error"] == true {
                    self.start_error = Some(
                        frame["errors"]
                            .as_array()
                            .and_then(|errors| errors.first())
                            .and_then(Value::as_str)
                            .unwrap_or("Claude Code 无法启动原生会话。")
                            .into(),
                    );
                    self.phase = Phase::Offline;
                    return;
                }
                if frame["is_error"] != true {
                    self.confirm_session(frame);
                }
                if self.manual_compaction {
                    if !self.compact_boundary_seen {
                        self.fail_compaction(frame["result"].as_str().unwrap_or("Claude Code 未确认压缩完成"));
                    }
                    self.manual_compaction = false;
                    self.state.running = false;
                    self.state.compacting = false;
                    // A local slash reply is not a second assistant answer.
                    self.answered = true;
                } else {
                    self.state.context_after_compaction = false;
                    self.context_due = true;
                }
                self.finish(at, Some(frame));
            }
            _ => {}
        }
    }

    fn fail_compaction(&mut self, error: &str) {
        self.state.compacting = false;
        if !self.compact_boundary_seen {
            self.compact_boundary_seen = true;
            self.signals.push(Signal::CompactionFailed(error.into()));
        }
    }

    fn compaction_status(&mut self, frame: &Value) {
        if frame["status"] == "compacting" {
            self.state.compacting = true;
            self.compact_boundary_seen = false;
        } else if frame["metadata"]["compactResult"] == "failed" {
            self.fail_compaction(frame["metadata"]["compactError"].as_str().unwrap_or("Claude Code 压缩失败"));
        }
    }

    fn sent(&mut self, at: u64, frame: &Value) {
        match frame["type"].as_str() {
            Some("control_request") => match frame["request"]["subtype"].as_str() {
                Some("initialize") => self.phase = Phase::Initializing,
                Some("get_context_usage") => self.context_due = false,
                Some("interrupt") => self.interrupt_sent = true,
                Some("set_permission_mode") => {
                    self.setting = self.want_mode.take().map(ChatOption::Mode);
                    self.setting_id += 1;
                }
                Some("set_model") => {
                    self.setting = self.want_model.take().map(ChatOption::Model);
                    self.setting_id += 1;
                }
                _ => {}
            },
            Some("control_response") => {
                let response = &frame["response"];
                if let Some(id) = response["request_id"].as_str() {
                    self.owed
                        .retain(|frame| frame["response"]["request_id"] != id);
                    let decision = &response["response"];
                    let outcome = if self.stopping {
                        ApprovalOutcome::Cancelled
                    } else if decision["behavior"] == "allow" {
                        ApprovalOutcome::Allowed {
                            always: false,
                            edited: None,
                        }
                    } else {
                        ApprovalOutcome::Denied {
                            reason: decision["message"].as_str().unwrap_or_default().into(),
                        }
                    };
                    self.resolve(id, outcome);
                }
            }
            Some("user") => {
                self.finish_blocks();
                // A parent result ends the turn, not its background agents.
                let active = self.tools.iter().filter(|(_, item)| self.background_work(**item))
                    .map(|(id, item)| (id.clone(), *item)).collect::<BTreeMap<_, _>>();
                self.tools = active;
                self.task_calls.retain(|_, id| self.tools.contains_key(id));
                self.subagent_started.retain(|item, _| matches!(&self.items[*item].kind,
                    ItemKind::Tool(t) if self.tools.contains_key(&t.call_id)));
                self.answered = false;
                self.preferences = None;
                let text = content_text(&frame["message"]["content"]);
                if self
                    .queue
                    .front()
                    .is_some_and(|(_, message)| message.text == text)
                {
                    self.queue.pop_front();
                    self.state.queue.follow_up.remove(0);
                }
                if self.state.title.is_none() {
                    self.state.title = Some(
                        text.lines()
                            .next()
                            .unwrap_or_default()
                            .chars()
                            .take(100)
                            .collect(),
                    );
                }
                self.compact_boundary_seen = false;
                if text == "/compact" || text.starts_with("/compact ") {
                    self.manual_compaction = true;
                    self.state.compacting = true;
                    self.state.running = true;
                    return;
                }
                let row = self.add(ItemKind::User { text });
                self.items[row].sent_at = Some(at);
                self.state
                    .stats
                    .get_or_insert_with(Stats::default)
                    .user_messages += 1;
                self.state.running = true;
                self.state.live = Some(LiveTurn::new(at));
            }
            _ => {}
        }
    }

    fn prompt(&self, message: &UserMessage) -> Value {
        // File references already appear in the text. Preserve a leading slash
        // exactly: Claude processes the invocation before sending a model prompt.
        let mut content = json!(message.text);
        if !message.images.is_empty() {
            let mut blocks = Vec::new();
            if !message.text.is_empty() {
                blocks.push(json!({"type":"text","text":message.text}));
            }
            blocks.extend(message.images.iter().map(|image| {
                json!({"type":"image","source":{
                    "type":"base64","media_type":image.mime_type,"data":image.data
                }})
            }));
            content = json!(blocks);
        }
        json!({"type":"user","message":{"role":"user","content":content},"parent_tool_use_id":null,
            "session_id":self.state.provider_session_id.as_deref().unwrap_or_default()})
    }

    fn restore_drafts(&mut self) {
        if !self.queue.is_empty() {
            self.signals.push(Signal::RestoreDraft(
                self.queue
                    .drain(..)
                    .map(|(_, message)| message.text)
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            ));
            self.state.queue.follow_up.clear();
        }
    }
}

fn content_text(value: &Value) -> String {
    value.as_str().map(str::to_owned).unwrap_or_else(|| {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    })
}

#[derive(Default)]
struct FailureHints {
    seen: std::collections::HashSet<u64>,
    warned: bool,
}

impl FailureHints {
    fn repeated(&mut self, input: &Value) -> bool {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let Some(tool @ ("Read" | "Grep" | "Glob" | "Bash")) = input["tool_name"].as_str() else { return false; };
        let Some(error) = input["error"].as_str() else { return false; };
        if self.warned || error.is_empty() || error.len() > 8192 { return false; }
        let lower = error.to_ascii_lowercase();
        if ["cancel", "abort", "denied", "declined", "reject", "interrupt", "拒绝", "停止", "取消"]
            .iter().any(|s| lower.contains(s)) { return false; }
        let mut hash = DefaultHasher::new();
        (tool, error).hash(&mut hash);
        let key = hash.finish();
        if self.seen.contains(&key) {
            self.warned = true;
            return true;
        }
        if self.seen.len() < 12 { self.seen.insert(key); }
        false
    }
}

struct SearchHooks {
    failures: Option<FailureHints>,
    key: String,
    session: Option<String>,
    last: Option<agent_core::runtime::SearchSnapshot>,
}

const SEARCH_EVENTS: [&str; 3] = ["UserPromptSubmit", "PostToolUse", "PostToolUseFailure"];

impl ChatDriver for ClaudeDriver {
    fn configure_extensions(&mut self, extensions: &ExtensionSet) {
        self.preferences.clone_from(&extensions.user_preferences);
        self.runtime = extensions.runtime_search.then(|| SearchHooks {
            failures: extensions.approved_mcp.iter().any(|s| s == "dolina_work").then(FailureHints::default),
            key: ConversationId::new_v4().to_string(),
            session: self.resume.clone(),
            last: None,
        });
    }

    fn wire_frame(&self, frame: &Value) -> Option<Value> {
        if frame["type"] == "control_request" && frame["request"]["subtype"] == "initialize" {
            let hooks = self.runtime.as_ref()?;
            let mut wire = frame.clone();
            for event in SEARCH_EVENTS {
                wire["request"]["hooks"][event] = json!([{
                    "hookCallbackIds":[format!("{}-{event}", hooks.key)],"timeout":2
                }]);
            }
            return Some(wire);
        }
        let text = self.preferences.as_ref()?;
        if frame["type"] != "user" { return None; }
        let mut wire = frame.clone();
        let content = &mut wire["message"]["content"];
        if let Some(original) = content.as_str() {
            *content = json!([{"type":"text","text":original}]);
        }
        content.as_array_mut()?.push(json!({"type":"text","text":text}));
        Some(wire)
    }

    fn runtime_reply(&mut self, frame: &Value, probe: &mut agent_core::runtime::SearchProbe) -> Option<Value> {
        let req = &frame["request"];
        if frame["type"] != "control_request" || req["subtype"] != "hook_callback" { return None; }
        let id = frame["request_id"].as_str()?;
        let empty = || permission(id, json!({}));
        let Some(hooks) = &mut self.runtime else { return Some(empty()); };
        let input = &req["input"];
        let event = input["hook_event_name"].as_str().unwrap_or("");
        let session = input["session_id"].as_str().unwrap_or("");
        // The first submit callback can precede the system/init frame.
        if !SEARCH_EVENTS.contains(&event) || req["callback_id"] != format!("{}-{event}", hooks.key)
            || !self.state.running || self.stopping || self.state.compacting || !valid_session(session)
            || !input["agent_id"].is_null() || !input["agent_type"].is_null()
            || input["is_interrupt"] == true || !frame["parent_tool_use_id"].is_null()
            || hooks.session.as_deref().is_some_and(|s| s != session)
            || self.state.provider_session_id.as_deref().is_some_and(|s| s != session)
        {
            return Some(empty());
        }
        if event == "UserPromptSubmit" {
            hooks.session = Some(session.into());
            if let Some(failures) = &mut hooks.failures { *failures = FailureHints::default(); }
        } else if hooks.session.is_none() || !input["tool_use_id"].as_str().is_some_and(|id| self.tools.contains_key(id)) {
            return Some(empty());
        }
        // A string diagnostic can trigger a metadata recheck, never establish
        // tool availability or a lasting restriction on its own.
        if event == "PostToolUseFailure" && input["tool_name"] == "Bash"
            && input["error"].as_str().is_some_and(|s| s.starts_with("Exit code 127\n") || s.starts_with("Exit code 126\n"))
            && matches!(input["tool_input"]["command"].as_str().and_then(|s| s.split_whitespace().next()), Some("rg" | "grep" | "git"))
        {
            probe.invalidate();
        }
        let (snapshot, _) = probe.snapshot(self.state.mode);
        let mut context = Vec::new();
        if hooks.last != Some(snapshot) {
            hooks.last = Some(snapshot);
            context.push(snapshot.text());
        }
        if event == "PostToolUseFailure" && !matches!(self.state.mode, PermissionMode::ReadOnly | PermissionMode::Plan)
            && hooks.failures.as_mut().is_some_and(|h| h.repeated(input)) {
            context.push("Dolina · 同类失败已重复。核对条件和首个错误，按授权范围换方法验证，保留待办。".into());
        }
        if context.is_empty() { return Some(empty()); }
        Some(permission(id, json!({"hookSpecificOutput":{"hookEventName":event,"additionalContext":context.join("\n")}})))
    }

    fn apply(&mut self, record: &Record) {
        match record {
            Record::Launch { resume, subagent_display, .. } => {
                self.resume.clone_from(resume);
                self.subagents.clone_from(subagent_display);
            },
            Record::Start { .. } => {
                self.phase = Phase::Start;
                self.start_error = None;
                self.state.native_confirmed = false;
                self.state.synced = false;
                if self.want_model.is_none() && self.resume.is_some() {
                    self.want_model = self
                        .state
                        .model
                        .clone()
                        .filter(|model| model.id != "default");
                }
                self.setting = None;
                self.setting_id = 0;
                self.state.reported_auto_compaction = None;
                self.context_due = false;
            }
            Record::In { at, frame } => self.received(*at, frame),
            Record::Out { at, frame } => self.sent(*at, frame),
            Record::Note { level, text, .. } => self.notice(*level, text),
            Record::Setting {
                option: ChatOption::Mode(mode),
                ..
            } => {
                if self.phase == Phase::Offline && self.start_error.is_none() {
                    self.state.mode = *mode;
                } else {
                    self.want_mode = Some(*mode);
                }
            }
            Record::Setting {
                option: ChatOption::Model(model),
                ..
            } => {
                self.want_model = Some(model.clone());
                if self.phase != Phase::Ready {
                    self.state.model = Some(model.clone());
                }
            }
            Record::Queue {
                text,
                references,
                images,
                ..
            } => {
                self.queue.push_back((
                    self.next_queue,
                    UserMessage {
                        text: text.clone(),
                        references: references.clone(),
                        images: images.clone(),
                        follow_up: true,
                    },
                ));
                self.next_queue += 1;
                self.state.queue.follow_up.push(text.clone());
            }
            Record::CancelQueued { id, .. } => {
                if let Some(index) = self.queue.iter().position(|(saved, _)| saved == id) {
                    self.queue.remove(index);
                    self.state.queue.follow_up.remove(index);
                }
            }
            Record::Interrupt { .. } => {
                self.stopping = self.state.running;
                self.restore_drafts();
            }
            Record::Exit { at, code, stderr } => {
                let starting = matches!(self.phase, Phase::Start | Phase::Initializing);
                if starting && self.start_error.is_none() {
                    self.start_error = Some(if stderr.contains("No conversation found") {
                        "找不到 Claude Code 的原生会话。".into()
                    } else {
                        format!("Claude Code 在握手完成前退出（{code:?}）。")
                    });
                } else if self.state.running && !self.stopping {
                    self.notice(Level::Error, "Claude Code 在回复完成前退出。");
                }
                if self.state.compacting || self.manual_compaction {
                    self.fail_compaction("Claude Code 已退出");
                }
                self.manual_compaction = false;
                self.finish(*at, None);
                self.restore_drafts();
                self.state.native_confirmed = false;
                self.phase = Phase::Offline;
                self.setting = None;
                self.owed.clear();
            }
            _ => {}
        }
    }

    fn restore(&mut self, _native: Option<Value>, stages: &[Vec<Record>]) {
        for stage in stages {
            for record in stage {
                self.apply(record);
            }
            if let Some(last) = stage
                .last()
                .filter(|last| !matches!(last, Record::Exit { .. }))
            {
                self.apply(&Record::Exit {
                    at: last.at(),
                    code: None,
                    stderr: String::new(),
                });
            }
        }
        self.start_error = None;
        self.signals.clear();
    }

    fn due(&self) -> Vec<Value> {
        let mut frames = self.owed.clone();
        match self.phase {
            Phase::Start => frames.push(control("initialize", json!({"subtype":"initialize"}))),
            Phase::Ready if self.setting.is_none() => {
                let id = format!("setting-{}", self.setting_id + 1);
                if let Some(mode) = self.want_mode {
                    frames.push(control(
                        &id,
                        json!({"subtype":"set_permission_mode","mode":mode_name(mode)}),
                    ));
                } else if let Some(model) = &self.want_model {
                    frames.push(control(
                        &id,
                        json!({"subtype":"set_model","model":model.id}),
                    ));
                } else if !self.state.running && self.context_due {
                    frames.push(control("context-usage", json!({"subtype":"get_context_usage","detail":"summary"})));
                } else if !self.state.running
                    && let Some((_, message)) = self.queue.front()
                {
                    frames.push(self.prompt(message));
                }
            }
            _ => {}
        }
        frames
    }

    fn ready(&self) -> bool {
        self.phase == Phase::Ready
            && self.setting.is_none()
            && self.want_mode.is_none()
            && self.want_model.is_none()
    }
    fn needs_handshake(&self) -> bool {
        true
    }
    fn startup_error(&self) -> Option<&str> {
        self.start_error.as_deref()
    }
    fn items(&self) -> &[ChatItem] {
        &self.items
    }
    fn state(&self) -> &ChatState {
        &self.state
    }
    fn activity(&self) -> Activity {
        if !self.approvals.is_empty() {
            Activity::Waiting
        } else if self.state.running {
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
        if !self.ready() || self.state.running {
            return Err(Rejection("Claude Code 正在连接或回复，请稍候".into()));
        }
        Ok(vec![self.prompt(message)])
    }
    fn queues(&self, _: &UserMessage) -> bool {
        self.phase == Phase::Ready && (self.state.running || !self.queue.is_empty())
    }
    fn cancelable_follow_ups(&self) -> Vec<u64> {
        self.queue.iter().map(|(id, _)| *id).collect()
    }

    fn respond(&self, id: &str, answer: &Answer) -> Result<Vec<Value>, Rejection> {
        let approval = self
            .approvals
            .get(id)
            .filter(|_| !self.stopping)
            .ok_or_else(|| Rejection("审批已结束".into()))?;
        let frame = match answer {
            Answer::Approval {
                choice: ApprovalChoice::Allow,
                edited: None,
                ..
            } => {
                let mut decision = json!({"behavior":"allow","updatedInput":approval.input});
                if let Some(tool_id) = &approval.tool_id {
                    decision["toolUseID"] = json!(tool_id);
                }
                permission(id, decision)
            }
            Answer::Approval {
                choice: ApprovalChoice::Deny,
                reason,
                ..
            } => deny(
                id,
                if reason.trim().is_empty() {
                    "The user declined permission."
                } else {
                    reason
                },
            ),
            _ => {
                return Err(Rejection(
                    "Claude Code 只支持单次允许或拒绝，不能改写此操作".into(),
                ));
            }
        };
        Ok(vec![frame])
    }
    fn interrupt(&self) -> Vec<Value> {
        if self.interrupt_sent || !self.state.running {
            return vec![];
        }
        let mut frames = vec![control("interrupt", json!({"subtype":"interrupt"}))];
        frames.extend(
            self.approvals
                .keys()
                .map(|id| deny(id, "The user stopped the turn.")),
        );
        frames
    }
    fn set_option(&self, option: &ChatOption) -> Result<Vec<Value>, Rejection> {
        match option {
            ChatOption::Mode(mode) if mode_name(*mode).is_some() => {}
            ChatOption::Model(model)
                if (model.provider == "claude" || model.provider == "dolina")
                    && !model.id.is_empty() => {}
            _ => return Err(Rejection("Claude Code 不支持此选项".into())),
        }
        // Controls are sent from due() after the option is recorded.
        if self.phase == Phase::Ready && self.setting.is_none() {
            let id = format!("setting-{}", self.setting_id + 1);
            match option {
                ChatOption::Mode(mode) => {
                    return Ok(vec![control(
                        &id,
                        json!({"subtype":"set_permission_mode","mode":mode_name(*mode)}),
                    )]);
                }
                ChatOption::Model(model) => {
                    return Ok(vec![control(
                        &id,
                        json!({"subtype":"set_model","model":model.id}),
                    )]);
                }
                _ => {}
            }
        }
        Ok(vec![])
    }
    fn command(&self, command: &SessionCommand) -> Result<Vec<Value>, Rejection> {
        let SessionCommand::Compact { instructions } = command else {
            return Err(Rejection("Claude Code 未提供此会话操作".into()));
        };
        let text = instructions.as_ref().map_or_else(|| "/compact".into(), |note| format!("/compact {note}"));
        self.send(&UserMessage { text, references: vec![], images: vec![], follow_up: false })
    }
    fn logged(&self, frame: &Value) -> Option<Value> {
        if frame["type"] == "control_request" && frame["request"]["subtype"] == "hook_callback" { return None; }
        if frame["type"] == "user" && let Some(content) = frame["message"]["content"].as_array()
            && content.len() > 1 && content.last().and_then(|b| b["text"].as_str())
                .is_some_and(|s| s.starts_with(agent_core::PREFERENCE_HEADER))
        {
            let mut kept = frame.clone();
            kept["message"]["content"] = json!(&content[..content.len()-1]);
            return Some(kept);
        }
        if frame["type"] == "control_response"
            && frame["response"]["request_id"] == "initialize"
            && frame["response"]["subtype"] == "success"
        {
            // Account details and remote-control settings are not needed to replay.
            let mut frame = frame.clone();
            let data = &mut frame["response"]["response"];
            *data = json!({"models":data["models"],"commands":data["commands"],
                "current_permission_mode":data["current_permission_mode"]});
            Some(frame)
        } else {
            Some(frame.clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "15d1b5f6-9edb-47c3-a35d-10de2b0a66ac";

    #[test]
    fn user_preferences_are_a_wire_only_first_turn_block() {
        let mut d = driver(None);
        d.configure_extensions(&ExtensionSet { user_preferences: Some("PREF".into()), ..Default::default() });
        let frame = json!({"type":"user","message":{"role":"user","content":"hello"}});
        let wire = d.wire_frame(&frame).unwrap();
        assert_eq!(wire["message"]["content"][1]["text"], "PREF");
        send(&mut d, frame.clone());
        assert!(d.wire_frame(&frame).is_none());
        assert!(matches!(&d.items()[0].kind, ItemKind::User { text } if text == "hello"));
    }

    fn driver(resume: Option<&str>) -> ClaudeDriver {
        ClaudeDriver::new(DriverOptions {
            title: None,
            resume: resume.map(str::to_owned),
            mode: PermissionMode::Ask,
        })
    }

    fn receive(driver: &mut ClaudeDriver, frame: Value) {
        driver.apply(&Record::In { at: 7, frame });
    }

    fn send(driver: &mut ClaudeDriver, frame: Value) {
        driver.apply(&Record::Out { at: 6, frame });
    }

    fn handshake(driver: &mut ClaudeDriver) {
        driver.apply(&Record::Start { at: 5 });
        send(driver, driver.due().pop().unwrap());
        receive(
            driver,
            json!({"type":"control_response","response":{"subtype":"success","request_id":"initialize",
            "response":{"account":{"email":"private"},"models":[{"value":"default"}],"commands":[]}}}),
        );
    }

    #[test]
    fn repeated_failure_feedback_is_bounded_and_excludes_denials() {
        let mut hints = FailureHints::default();
        for error in ["user declined", "permission denied", "cancelled", "用户拒绝"] {
            let failure = json!({"tool_name":"Read","error":error});
            for _ in 0..3 { assert!(!hints.repeated(&failure)); }
        }
        let error = json!({"tool_name":"Read","error":"not found"});
        assert!(!hints.repeated(&error));
        assert!(hints.repeated(&error));
        assert!(!hints.repeated(&error));
    }

    #[test]
    fn search_hooks_are_private_scoped_and_separate_from_tool_approval() {
        let mut d = driver(None);
        let init = control("initialize", json!({"subtype":"initialize"}));
        assert!(d.wire_frame(&init).is_none());
        d.configure_extensions(&ExtensionSet { runtime_search: true, ..Default::default() });
        let wire = d.wire_frame(&init).unwrap();
        let hooks = &wire["request"]["hooks"];
        assert_eq!(hooks.as_object().unwrap().len(), 3);
        assert!(init["request"]["hooks"].is_null());
        handshake(&mut d);
        send(&mut d, json!({"type":"user","message":{"role":"user","content":"test"}}));
        let mut probe = agent_core::runtime::SearchProbe::new(&std::process::Command::new("unused"));
        let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while probe.snapshot(d.state.mode).1.is_zero() {
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let mut call = json!({"type":"control_request","request_id":"private",
            "request":{"subtype":"hook_callback","callback_id":hooks["UserPromptSubmit"][0]["hookCallbackIds"][0],
              "input":{"session_id":SESSION,"hook_event_name":"UserPromptSubmit","prompt":"SECRET"}}});
        assert!(d.logged(&call).is_none());
        let reply = d.runtime_reply(&call, &mut probe).unwrap();
        let result = &reply["response"]["response"];
        assert!(result["hookSpecificOutput"]["additionalContext"].is_string());
        assert!(result["behavior"].is_null() && !reply.to_string().contains("SECRET"));
        let empty = |d: &mut ClaudeDriver, call: &Value, probe: &mut agent_core::runtime::SearchProbe| {
            assert_eq!(d.runtime_reply(call, probe).unwrap()["response"]["response"], json!({}));
        };
        empty(&mut d, &call, &mut probe);
        let mut failure = call.clone();
        failure["request"]["callback_id"] = hooks["PostToolUseFailure"][0]["hookCallbackIds"][0].clone();
        failure["request"]["input"] = json!({"session_id":SESSION, "hook_event_name":"PostToolUseFailure",
            "tool_use_id":"tool-1", "tool_name":"Bash", "tool_input":{"command":"grep token file"},
            "error":"Exit code 1\nSECRET"});
        d.tools.insert("tool-1".into(), 1);
        empty(&mut d, &failure, &mut probe);
        failure["request"]["input"]["error"] = json!("Exit code 127\nSECRET");
        failure["request"]["input"]["is_interrupt"] = json!(true);
        empty(&mut d, &failure, &mut probe);
        failure["request"]["input"]["is_interrupt"] = json!(false);
        d.runtime.as_mut().unwrap().last = None;
        let refresh = d.runtime_reply(&failure, &mut probe).unwrap();
        assert!(!refresh.to_string().contains("SECRET"));
        assert_eq!(refresh["response"]["response"]["hookSpecificOutput"]["hookEventName"], "PostToolUseFailure");
        d.runtime.as_mut().unwrap().last = None;
        call["request"]["input"]["agent_id"] = json!("child");
        empty(&mut d, &call, &mut probe);
        call["request"]["input"]["agent_id"] = Value::Null;
        call["request"]["input"]["session_id"] = json!("21ccc336-7aee-4026-84ca-565365f70e74");
        empty(&mut d, &call, &mut probe);
        call["request"]["input"]["session_id"] = json!(SESSION);
        call["request"]["callback_id"] = json!("unregistered");
        empty(&mut d, &call, &mut probe);
        call["request"]["subtype"] = json!("can_use_tool");
        assert!(d.runtime_reply(&call, &mut probe).is_none());
    }

    #[test]
    fn plugin_subagent_notification_keeps_identity_and_summary_in_replay() {
        let mut driver = driver(None);
        driver.apply(&Record::Launch {
            at: 1, resume: None, cwd: "/workspace".into(), extra_dirs: vec![],
            subagent_display: BTreeMap::from([("team-review:check".into(), json!({
                "name":"check", "description":"Verify tests", "color":"cyan", "plugin":"Team Review",
            }))]),
        });
        driver.received(10, &json!({"type":"system","subtype":"task_started","tool_use_id":"test","subagent_type":"team-review:check","is_backgrounded":true,"prompt":"Look at tests."}));
        driver.received(11, &json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"test","content":"Background started"}]}}));
        let tool = |driver: &ClaudeDriver| {
            let ItemKind::Tool(tool) = &driver.items[driver.tools["test"]].kind else { panic!("expected Agent call"); };
            tool.clone()
        };
        assert_eq!(tool(&driver).status, ToolStatus::Running);
        driver.received(105, &json!({"type":"system","subtype":"task_notification","tool_use_id":"test","status":"completed","summary":"Tests passed","usage":{"duration_ms":95}}));
        driver.received(110, &json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"test","content":"Verbose hand-back"}]}}));
        let done = tool(&driver);
        assert_eq!(done.status, ToolStatus::Done);
        assert_eq!(done.duration_ms, Some(95));
        assert_eq!(done.input["dolina_subagent"]["color"], "cyan");
        assert_eq!(done.output, "Tests passed");
    }

    fn call<'a>(d: &'a ClaudeDriver, id: &str) -> &'a Tool {
        let ItemKind::Tool(t) = &d.items[d.tools[id]].kind else { panic!("expected tool"); };
        t
    }

    #[test]
    fn background_agent_and_child_tool_survive_parent_turn_until_notification() {
        let mut d = driver(None);
        d.received(10, &json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","id":"a","name":"Task","input":{"description":"review"}}]}}));
        d.received(11, &json!({"type":"system","subtype":"task_started","task_type":"local_agent",
            "task_id":"t","tool_use_id":"a","status":"running"}));
        d.received(12, &json!({"type":"system","subtype":"task_updated","task_id":"t",
            "patch":{"is_backgrounded":true,"agent_type":"Explore"}}));
        d.received(13, &json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"a","content":"Launched"}]}}));
        d.received(14, &json!({"type":"assistant","parent_tool_use_id":"a","message":{"content":[
            {"type":"tool_use","id":"read","name":"Read","input":{"file_path":"README"}}]}}));
        d.received(15, &json!({"type":"result","subtype":"success"}));
        d.sent(16, &json!({"type":"user","message":{"content":"Next"}}));
        assert_eq!(call(&d, "a").input["subagent_type"], "Explore");
        assert_eq!(call(&d, "read").input["parent_tool_use_id"], "a");
        assert_eq!(call(&d, "read").status, ToolStatus::Running);
        d.received(17, &json!({"type":"user","parent_tool_use_id":"a","message":{"content":[
            {"type":"tool_result","tool_use_id":"read","content":"Contents"}]}}));
        assert_eq!(call(&d, "read").status, ToolStatus::Done);
        d.received(18, &json!({"type":"system","subtype":"task_updated","task_id":"t",
            "patch":{"status":"completed"}}));
        assert_eq!(call(&d, "a").status, ToolStatus::Running);
        let end = json!({"type":"system","subtype":"task_notification","task_id":"t",
            "status":"failed","summary":"Check failed"});
        d.received(20, &end);
        let changes = d.changes.len();
        d.received(21, &end);
        d.received(22, &json!({"type":"system","subtype":"task_progress","task_id":"t"}));
        assert_eq!(changes, d.changes.len());
        assert_eq!(call(&d, "a").status, ToolStatus::Failed);
        assert_eq!(call(&d, "a").duration_ms, Some(10));
        assert_eq!(call(&d, "a").output, "Check failed");
    }

    #[test]
    fn task_announcements_merge_by_call_and_ignore_shells_and_ambient_jobs() {
        let mut d = driver(None);
        for (kind, ambient) in [("local_bash", false), ("local_agent", true), ("monitor", false)] {
            d.received(1, &json!({"type":"system","subtype":"task_started","task_type":kind,
                "ambient":ambient,"task_id":"ignore","tool_use_id":"ignored","subagent_type":"Other"}));
        }
        assert!(d.items.is_empty());
        d.received(2, &json!({"type":"system","subtype":"task_started","task_type":"local_agent",
            "task_id":"owner","tool_use_id":"a"}));
        assert_eq!(call(&d, "a").input["subagent_type"], "general-purpose");
        d.received(3, &json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","name":"Agent","id":"a","input":{"prompt":"Check","subagent_type":"reviewer"}}]}}));
        d.received(4, &json!({"type":"system","subtype":"task_started","task_type":"local_agent",
            "task_id":"child","parent_task_id":"owner","tool_use_id":"b"}));
        assert_eq!(d.items.len(), 2);
        assert_eq!(call(&d, "a").input["subagent_type"], "reviewer");
        assert_eq!(call(&d, "a").input["prompt"], "Check");
        assert_eq!(call(&d, "b").input["parent_tool_use_id"], "a");
        d.received(5, &json!({"type":"system","subtype":"task_updated","task_id":"child",
            "patch":{"status":"killed"}}));
        assert_eq!(call(&d, "b").status, ToolStatus::Stopped);
        assert_eq!(call(&d, "a").status, ToolStatus::Running);
        d.received(6, &json!({"type":"system","subtype":"task_updated","task_id":"owner",
            "patch":{"status":"completed"}}));
        d.received(7, &json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"a","content":"Review finished"}]}}));
        assert_eq!(call(&d, "a").output, "Review finished");
        assert_eq!(call(&d, "a").duration_ms, Some(4));
    }

    #[test]
    fn native_background_launch_is_only_a_receipt_and_exit_stops_it() {
        let mut d = driver(None);
        d.received(5, &json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","id":"a","name":"Agent","input":{"run_in_background":true}}]}}));
        d.received(6, &json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"a","content":"Launched"}]}}));
        assert_eq!(call(&d, "a").status, ToolStatus::Running);
        d.finish(7, None);
        assert_eq!(call(&d, "a").status, ToolStatus::Stopped);
    }

    #[test]
    fn usage_and_compaction_use_the_native_context_snapshot_and_boundary() {
        let mut driver = driver(None);
        handshake(&mut driver);
        let usage = driver.due().remove(0);
        assert_eq!(usage["request"]["subtype"], "get_context_usage");
        send(&mut driver, usage);
        receive(&mut driver, json!({"type":"control_response","response":{"subtype":"success","request_id":"context-usage",
            "response":{"totalTokens":23000,"rawMaxTokens":100000,"isAutoCompactEnabled":true,"autoCompactThreshold":67000}}}));
        assert_eq!(driver.state.reported_auto_compaction, Some((true, Some(67000))));
        let compact = driver.command(&SessionCommand::Compact { instructions: Some("keep PEAR".into()) }).unwrap().remove(0);
        assert_eq!(compact["message"]["content"], "/compact keep PEAR");
        send(&mut driver, compact);
        assert!(driver.state.compacting);
        assert!(driver.take_signals().is_empty());
        assert_eq!(driver.state.context_tokens(), Some(23000));
        receive(&mut driver, json!({"type":"system","subtype":"compact_boundary",
            "compact_metadata":{"trigger":"manual","pre_tokens":23000,"post_tokens":3200}}));
        assert_eq!(driver.take_signals(), [Signal::Compacted { before: Some(23000), after: Some(3200), auto: false }]);
        assert_eq!(driver.state.context_tokens(), Some(3200));
        receive(&mut driver, json!({"type":"result","subtype":"success","total_cost_usd":0.0}));
        assert_eq!(driver.state.stats.as_ref().unwrap().cost, Some(0.));
        assert!(driver.take_signals().is_empty());
    }

    #[test]
    fn wait_for_native_resume_and_reject_another_id() {
        let mut driver = driver(Some(SESSION));
        assert!(!driver.state().native_confirmed);
        handshake(&mut driver);
        assert!(driver.ready());
        assert!(driver.state().native_confirmed);
        assert_eq!(driver.state().provider_session_id.as_deref(), Some(SESSION));
        receive(
            &mut driver,
            json!({"type":"system","subtype":"init","session_id":"21ccc336-7aee-4026-84ca-565365f70e74"}),
        );
        assert!(!driver.state().native_confirmed);
        assert!(!driver.ready());
        assert!(driver.startup_error().is_some());
    }

    #[test]
    fn only_one_reply_for_stream_and_final_and_one_for_local_command() {
        let mut driver = driver(None);
        handshake(&mut driver);
        let frame = driver
            .send(&UserMessage {
                text: "/qa PEAR_17".into(),
                ..Default::default()
            })
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(frame["message"]["content"], "/qa PEAR_17");
        send(&mut driver, frame);
        receive(
            &mut driver,
            json!({"type":"stream_event","event":{"type":"message_start","message":{"id":"msg_1"}}}),
        );
        receive(
            &mut driver,
            json!({"type":"stream_event","event":{"type":"content_block_delta","index":0,
            "delta":{"type":"text_delta","text":"PEAR"}}}),
        );
        assert!(
            matches!(&driver.items()[1].kind, ItemKind::Assistant { text, streaming:true } if text == "PEAR")
        );
        receive(
            &mut driver,
            json!({"type":"assistant","message":{"id":"msg_1","content":[{"type":"text","text":"PEAR_17"}]}}),
        );
        receive(
            &mut driver,
            json!({"type":"result","subtype":"success","session_id":SESSION,"result":"PEAR_17"}),
        );
        assert_eq!(driver.items().len(), 2);
        assert!(
            matches!(&driver.items()[1].kind, ItemKind::Assistant { text, streaming:false } if text == "PEAR_17")
        );
        let frame = driver
            .send(&UserMessage {
                text: "/rename Orchard QA".into(),
                ..Default::default()
            })
            .unwrap()
            .pop()
            .unwrap();
        send(&mut driver, frame);
        receive(
            &mut driver,
            json!({"type":"result","subtype":"success","session_id":SESSION,"result":"Session renamed to: Orchard QA"}),
        );
        assert!(
            matches!(&driver.items()[3].kind, ItemKind::Assistant { text, streaming:false } if text.ends_with("Orchard QA"))
        );
    }

    #[test]
    fn an_approval_can_allow_only_the_original_input_once() {
        let mut driver = driver(None);
        handshake(&mut driver);
        let input = json!({"file_path":"test.txt","content":"fixture"});
        receive(
            &mut driver,
            json!({"type":"control_request","request_id":"ask-1","request":{
            "subtype":"can_use_tool","tool_name":"Write","input":input,"tool_use_id":"tool_1"}}),
        );
        assert_eq!(driver.activity(), Activity::Waiting);
        let answer = |choice, edited| Answer::Approval {
            choice,
            edited,
            reason: String::new(),
        };
        assert!(
            driver
                .respond("ask-1", &answer(ApprovalChoice::AllowForSession, None))
                .is_err()
        );
        assert!(
            driver
                .respond(
                    "ask-1",
                    &answer(ApprovalChoice::Allow, Some("other".into()))
                )
                .is_err()
        );
        let frame = driver
            .respond("ask-1", &answer(ApprovalChoice::Allow, None))
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(
            frame["response"]["response"],
            json!({"behavior":"allow","updatedInput":input,"toolUseID":"tool_1"})
        );
        send(&mut driver, frame);
        assert!(
            driver
                .respond("ask-1", &answer(ApprovalChoice::Allow, None))
                .is_err()
        );
    }
}
