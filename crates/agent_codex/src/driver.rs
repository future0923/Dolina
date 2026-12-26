use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use agent_core::{
    Activity, Answer, ApprovalChoice, ApprovalOutcome, ApprovalPrompt, ChatDriver, ChatItem,
    ChatOption, ChatState, CommandScope, ContextUsage, DriverOptions, Effort, ItemChange, ItemKind, Level,
    LiveTurn, PermissionMode, Record, Rejection, SessionCommand, Signal, Stats, TokenTotals, Tool,
    ToolStatus, UserMessage,
};
use serde_json::{Value, json};

use crate::adapter::CODEX;
use agent_core::AgentAdapter as _;

pub(crate) fn request(id: u64, method: &str, params: Value) -> Value {
    json!({"id":id, "method":method, "params":params})
}

pub(crate) fn initialize(id: u64) -> Value {
    request(
        id,
        "initialize",
        json!({
            "clientInfo":{"name":"dolina","title":"Dolina","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"experimentalApi":false}
        }),
    )
}

pub(crate) fn effort(value: &Value) -> Option<Effort> {
    match value.as_str()? {
        "none" | "off" => Some(Effort::Off),
        "ultra" => Some(Effort::Max),
        value => Effort::ALL
            .into_iter()
            .find(|level| level.as_str() == value && *level != Effort::Max),
    }
}

fn wire_effort(effort: Effort) -> &'static str {
    match effort {
        Effort::Off => "none",
        Effort::Max => "ultra",
        other => other.as_str(),
    }
}

pub(crate) fn apply_approval(params: &mut Value, mode: PermissionMode) {
    let policy = match mode {
        PermissionMode::Ask => "untrusted",
        PermissionMode::AcceptEdits | PermissionMode::Auto => "on-request",
        _ => "never",
    };
    params["approvalPolicy"] = json!(policy);
    if policy != "never" {
        params["approvalsReviewer"] = json!(if mode == PermissionMode::Auto { "auto_review" } else { "user" });
    }
}

pub(crate) fn sandbox_mode(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Bypass => "danger-full-access",
        PermissionMode::AcceptEdits | PermissionMode::Auto => "workspace-write",
        _ => "read-only",
    }
}

fn text_input(text: &str) -> Value {
    json!([{"type":"text","text":text,"text_elements":[]}])
}

fn strip_prompt_extras(items: &mut Vec<Value>) {
    // The wire order is user input (possibly with images), preferences, recap.
    // Only remove separate trailing app blocks. Never split the user's text.
    for header in [agent_core::REFERENCE_HEADER, agent_core::PREFERENCE_HEADER] {
        if items.len() > 1 && items.last().and_then(|item| item["text"].as_str())
            .is_some_and(|text| text.starts_with(header)) {
            items.pop();
        }
    }
}

fn configured_text(frame: &Value) -> Result<String, ()> {
    let config = &frame["result"]["config"];
    match config.get("developer_instructions") {
        Some(Value::String(text)) => Ok(text.clone()),
        None | Some(Value::Null) if config.is_object() => Ok(String::new()),
        _ => Err(()),
    }
}

fn input_text(input: &Value) -> String {
    input
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Bootstrap {
    Offline,
    Initialize,
    Notify,
    Open,
    Waiting,
    Skills,
    Ready,
    Failed,
}

#[derive(Clone)]
enum Approval {
    Decision {
        choices: Vec<ApprovalChoice>,
        cancel: &'static str,
    },
    Permissions {
        requested: Value,
    },
}

impl Approval {
    fn choices(&self) -> Vec<ApprovalChoice> {
        match self {
            Self::Decision { choices, .. } => choices.clone(),
            // Grant only for the current turn; session-wide permission grants aren't implied.
            Self::Permissions { .. } => vec![ApprovalChoice::Allow, ApprovalChoice::Deny],
        }
    }

    fn result(&self, choice: ApprovalChoice) -> Option<Value> {
        if !self.choices().contains(&choice) {
            return None;
        }
        Some(match self {
            Self::Decision { cancel, .. } => json!({"decision":match choice {
                ApprovalChoice::Allow => "accept",
                ApprovalChoice::AllowForSession => "acceptForSession",
                ApprovalChoice::Deny => cancel,
            }}),
            Self::Permissions { requested } => json!({
                "permissions":if choice == ApprovalChoice::Allow { requested.clone() } else { json!({}) },
                "scope":"turn"
            }),
        })
    }
}

#[derive(Clone)]
struct Pending {
    id: Value,
    row: usize,
    approval: Approval,
    command_scope: Option<CommandScope>,
}

// A local grant only answers "accept". Do not synthesize acceptForSession or
// persist an exec-policy amendment. Requests that add network access or other
// permissions never get a local scope, so a rule cannot widen them.
fn command_scope(method: &str, params: &Value, approval: &Approval) -> Option<CommandScope> {
    if method != "item/commandExecution/requestApproval"
        || !approval.choices().contains(&ApprovalChoice::Allow)
        || approval.choices().contains(&ApprovalChoice::AllowForSession)
        || !matches!(params["kind"].as_str(), None | Some("command" | "exec"))
        || !params["networkApprovalContext"].is_null()
        || !params["additionalPermissions"].is_null()
        || !params["permissions"].is_null()
        || !params["proposedNetworkPolicyAmendments"].is_null()
        || params["command"].as_str()?.trim().is_empty()
        || params["threadId"].as_str()?.is_empty()
        || !std::path::Path::new(params["cwd"].as_str()?).is_absolute()
    {
        return None;
    }
    // Only fields that describe where and how the command runs. Per-request
    // ids, timestamps, the reason and anything derived from the command stay out.
    let context = json!({
        "threadId": params["threadId"],
        "cwd": params["cwd"],
        "environmentId": params["environmentId"],
        "kind": params["kind"],
    });
    let argv = params["proposedExecpolicyAmendment"].as_array().and_then(|words| {
        words.iter().map(|word| word.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>()
    }).filter(|words| !words.is_empty());
    Some(CommandScope {
        context: context.to_string(),
        command: params["command"].as_str()?.to_owned(),
        argv,
    })
}

pub(crate) struct CodexDriver {
    state: ChatState,
    items: Vec<ChatItem>,
    changes: Vec<ItemChange>,
    signals: Vec<Signal>,
    /// Provider item IDs, not JSON-RPC request IDs.
    rows: BTreeMap<String, usize>,
    fork_boundaries: BTreeMap<String, u64>,
    pending: BTreeMap<String, Pending>,
    request_errors: BTreeMap<String, Value>,
    calls: BTreeMap<u64, String>,
    next: u64,
    bootstrap: Bootstrap,
    startup_error: Option<String>,
    cwd: PathBuf,
    extra_dirs: Vec<PathBuf>,
    extensions: agent_core::ExtensionSet,
    runtime_request: Option<(String, agent_core::runtime::SearchSnapshot)>,
    runtime_sent: Option<agent_core::runtime::SearchSnapshot>,
    runtime_unsupported: bool,
    configured_instructions: Option<Result<String, ()>>,
    resume: Option<String>,
    thread: Option<String>,
    turn: Option<String>,
    /// Local turns take precedence over snapshots of those same native turns.
    seen_turns: BTreeSet<String>,
    optimistic_user: Option<usize>,
    stop_requested: bool,
    stopping: bool,
    steer_requests: BTreeMap<u64, String>,
    starting_text: Option<String>,
    settings_revision: u64,
    started_settings_revision: u64,
    compaction: Option<Compaction>,
    children: BTreeMap<String, Child>,
}

struct Child {
    row: usize,
    approval_rows: Vec<usize>,
    started: u64,
    turn: Option<String>,
    read_role: bool,
}

struct Compaction {
    before: Option<u64>,
    manual: bool,
    completed: bool,
    post_tokens: Option<u64>,
}

impl CodexDriver {
    pub fn new(options: DriverOptions) -> Self {
        let mut state = ChatState::new(options.mode);
        state.title = options.title;
        state.auto_compaction = false;
        Self {
            state,
            items: vec![],
            changes: vec![],
            signals: vec![],
            rows: BTreeMap::new(),
            fork_boundaries: BTreeMap::new(),
            pending: BTreeMap::new(),
            request_errors: BTreeMap::new(),
            calls: BTreeMap::new(),
            next: 1,
            bootstrap: Bootstrap::Offline,
            startup_error: None,
            cwd: PathBuf::new(),
            extra_dirs: vec![],
            extensions: Default::default(),
            runtime_request: None,
            runtime_sent: None,
            runtime_unsupported: false,
            configured_instructions: None,
            resume: options.resume,
            thread: None,
            turn: None,
            seen_turns: BTreeSet::new(),
            optimistic_user: None,
            stop_requested: false,
            stopping: false,
            steer_requests: BTreeMap::new(),
            starting_text: None,
            settings_revision: 0,
            started_settings_revision: 0,
            compaction: None,
            children: BTreeMap::new(),
        }
    }

    fn push(&mut self, kind: ItemKind) -> usize {
        let index = self.items.len();
        let id = index as u64 + 1;
        self.items.push(ChatItem {
            id,
            revision: 0,
            sent_at: None,
            kind,
        });
        self.changes.push(ItemChange::Added(id));
        index
    }

    fn touch(&mut self, index: usize) {
        let item = &mut self.items[index];
        item.revision += 1;
        self.changes.push(ItemChange::Updated(item.id));
    }

    fn notice(&mut self, level: Level, text: impl Into<String>) {
        self.push(ItemKind::Notice {
            level,
            text: text.into(),
        });
    }

    fn upsert(&mut self, id: &str, kind: ItemKind) -> usize {
        if let Some(&row) = self.rows.get(id) {
            if self.items[row].kind != kind {
                self.items[row].kind = kind;
                self.touch(row);
            }
            row
        } else {
            let row = self.push(kind);
            self.rows.insert(id.to_owned(), row);
            row
        }
    }

    fn tool(&self, index: usize) -> Option<&Tool> {
        match &self.items.get(index)?.kind {
            ItemKind::Tool(tool) => Some(tool),
            _ => None,
        }
    }

    fn blank_tool(id: &str, name: &str) -> Tool {
        Tool {
            call_id: id.to_owned(),
            name: name.to_owned(),
            input: Value::Null,
            output: String::new(),
            status: ToolStatus::Running,
            duration_ms: None,
            kind: None,
            locations: vec![],
            diffs: vec![],
            approval_request: None,
            approval_prompt: None,
            approval: None,
        }
    }

    fn child_started(&mut self, id: &str, path: &Value, at: u64) {
        if id.trim().is_empty() || self.thread.as_deref() == Some(id) { return; }
        if let Some(child) = self.children.get(id) {
            let row = child.row;
            if let Some(path) = path.as_str().filter(|s| !s.is_empty())
                && let ItemKind::Tool(tool) = &mut self.items[row].kind
                && tool.input["subagent_type"] == "Codex"
            {
                tool.input["subagent_type"] = json!(path);
                self.touch(row);
            }
            return;
        }
        let key = format!("child:{id}");
        let mut tool = Self::blank_tool(&key, "Agent");
        tool.input = json!({"subagent_type":path.as_str().unwrap_or("Codex")});
        let row = self.upsert(&key, ItemKind::Tool(tool));
        self.children.insert(id.into(), Child { row, approval_rows: Vec::new(), started: at, turn: None, read_role: true });
    }

    fn child_update(&mut self, id: &str, status: Option<ToolStatus>, result: Option<&str>, at: u64) {
        let Some(child) = self.children.get(id) else { return };
        let row = child.row;
        if let ItemKind::Tool(tool) = &mut self.items[row].kind {
            if let Some(status) = status {
                if tool.status == ToolStatus::Running || status != ToolStatus::Done {
                    tool.status = status;
                    tool.duration_ms = Some(at.saturating_sub(child.started));
                }
            }
            if let Some(text) = result.filter(|s| !s.is_empty()) {
                tool.output = agent_core::text::tail(text.into());
            }
            self.touch(row);
        }
    }

    fn child_frame(&mut self, id: &str, method: &str, frame: &Value, at: u64) {
        let p = &frame["params"];
        if let Some(req) = frame.get("id") {
            let mut p = p.clone();
            if let Some(item) = p["itemId"].as_str() {
                p["itemId"] = json!(format!("child:{id}:{item}"));
            }
            self.server_request(method, req, &p);
            if let Some(pending) = self.pending.get(&req.to_string()) {
                let row = pending.row;
                self.children.get_mut(id).unwrap().approval_rows.push(row);
                let role = self.tool(self.children[id].row).and_then(|tool| tool.input["subagent_type"].as_str()).unwrap_or(id).to_owned();
                if let ItemKind::Tool(tool) = &mut self.items[row].kind
                    && let Some(prompt) = &mut tool.approval_prompt
                {
                    prompt.title = format!("{role} · {}", prompt.title);
                    self.touch(row);
                }
            }
            return;
        }
        match method {
            "turn/started" => {
                let child = self.children.get_mut(id).unwrap();
                child.turn = p["turn"]["id"].as_str().map(String::from);
                let row = child.row;
                if let ItemKind::Tool(tool) = &mut self.items[row].kind
                    && tool.status != ToolStatus::Running
                {
                    child.started = at;
                    tool.status = ToolStatus::Running;
                    tool.duration_ms = None;
                    self.touch(row);
                }
            }
            "item/completed" if p["item"]["type"] == "agentMessage" => {
                self.child_update(id, None, p["item"]["text"].as_str(), at);
            }
            "item/completed" if let Some(native) = p["item"]["id"].as_str() => {
                let key = format!("child:{id}:{native}");
                if self.rows.contains_key(&key) {
                    let mut item = p["item"].clone();
                    item["id"] = json!(key);
                    self.item(&item, true, at);
                }
            }
            "turn/completed" => {
                if let Some(active) = &self.children[id].turn
                    && p["turn"]["id"].as_str().is_some_and(|finished| finished != active)
                {
                    return;
                }
                self.children.get_mut(id).unwrap().turn = None;
                let status = match p["turn"]["status"].as_str() {
                    Some("completed") => ToolStatus::Done,
                    Some("interrupted") => ToolStatus::Stopped,
                    _ => ToolStatus::Failed,
                };
                self.child_update(id, Some(status), p["turn"]["error"]["message"].as_str(), at);
                let rows = std::mem::take(&mut self.children.get_mut(id).unwrap().approval_rows);
                for row in rows {
                    if let Some(request) = self.tool(row).and_then(|tool| tool.approval_request.clone()) {
                        self.resolve(&request, ApprovalOutcome::Cancelled);
                    } else if let ItemKind::Tool(tool) = &mut self.items[row].kind
                        && tool.status == ToolStatus::Running
                    {
                        tool.status = status;
                        self.touch(row);
                    }
                }
            }
            "serverRequest/resolved" => self.resolve(&p["requestId"].to_string(), ApprovalOutcome::Cancelled),
            _ => {}
        }
    }

    fn repeated_tool_timeout(&self, current: &Tool) -> bool {
        let timed_out = |tool: &Tool| {
            if tool.status != ToolStatus::Failed { return false; }
            let error = tool.output.to_ascii_lowercase();
            ["timed out", "timeout", "did not complete within", "超时"].iter().any(|p| error.contains(p))
        };
        if !timed_out(current) || !current.input["server"].is_string() || !current.input["tool"].is_string() {
            return false;
        }
        let mut calls = self.items.iter().rev()
            .take_while(|row| !matches!(row.kind, ItemKind::User { .. }))
            .filter_map(|row| match &row.kind {
                ItemKind::Tool(t) if t.name == current.name && t.input["server"] == current.input["server"]
                    && t.input["tool"] == current.input["tool"] => Some(t),
                _ => None,
            });
        if let Some(existing) = self.rows.get(&current.call_id).and_then(|i| self.tool(*i))
            && existing.status == ToolStatus::Failed { return false; }
        calls.by_ref().filter(|t| t.call_id != current.call_id).take(2).take_while(|t| timed_out(t)).count() == 1
    }

    fn item(&mut self, item: &Value, done: bool, at: u64) {
        let Some(id) = item["id"].as_str() else {
            return;
        };
        let item_type = item["type"].as_str().unwrap_or("");
        match item_type {
            "subAgentActivity" => {
                let Some(child) = item["agentThreadId"].as_str() else { return };
                if matches!(item["kind"].as_str(), Some("started" | "completed" | "interrupted")) {
                    self.child_started(child, &item["agentPath"], at);
                }
                match item["kind"].as_str() {
                    Some("completed") => self.child_update(child, Some(ToolStatus::Done), None, at),
                    Some("interrupted") => self.child_update(child, Some(ToolStatus::Stopped), None, at),
                    _ => {}
                }
            }
            "collabAgentToolCall" => {
                // Some app-server versions report only the completed spawn,
                // without subAgentActivity. A successful call starts the child,
                // it does not mean that the child's task has finished.
                if matches!(item["tool"].as_str(), Some("spawnAgent" | "spawn_agent" | "wait" | "wait_agent"))
                    && let Some(receivers) = item["receiverThreadIds"].as_array()
                {
                    let spawned = matches!(item["tool"].as_str(), Some("spawnAgent" | "spawn_agent"))
                        && item["status"] == "completed";
                    for child in receivers.iter().filter_map(Value::as_str) {
                        let status = item["agentsStates"][child]["status"].as_str();
                        if status != Some("notFound") && (spawned || matches!(status,
                            Some("running" | "completed" | "errored" | "pendingInit")))
                        {
                            self.child_started(child, &Value::Null, at);
                        }
                    }
                }
                if let Some(states) = item["agentsStates"].as_object() {
                    for (child, state) in states {
                        // A later close/notFound cannot undo a completed result.
                        let running = self.children.get(child).and_then(|c| self.tool(c.row))
                            .is_some_and(|tool| tool.status == ToolStatus::Running);
                        let status = match state["status"].as_str() {
                            Some("completed") => Some(ToolStatus::Done),
                            Some("errored") => Some(ToolStatus::Failed),
                            Some("interrupted" | "shutdown") if running => Some(ToolStatus::Stopped),
                            Some("notFound") if running => Some(ToolStatus::Failed),
                            Some("interrupted" | "shutdown" | "notFound") => continue,
                            _ => None,
                        };
                        self.child_update(child, status, state["message"].as_str(), at);
                    }
                }
            }
            "contextCompaction" if self.state.running => {
                if self.compaction.is_none() {
                    self.begin_compaction(false);
                }
                if done && let Some(compaction) = &mut self.compaction
                    && !compaction.completed
                {
                    compaction.completed = true;
                    self.runtime_sent = None;
                    self.state.compacting = compaction.manual;
                    self.state.compacted(compaction.post_tokens);
                    self.report_auto_compaction();
                }
            }
            "userMessage" => {
                let mut content = item["content"].clone();
                if let Some(items) = content.as_array_mut() { strip_prompt_extras(items); }
                let text = input_text(&content);
                if text.is_empty() {
                    return;
                }
                if !self.rows.contains_key(id)
                    && self.optimistic_user.is_some_and(|row| {
                        matches!(&self.items[row].kind,
                        ItemKind::User { text: old } if old == &text)
                    })
                {
                    self.rows
                        .insert(id.to_owned(), self.optimistic_user.take().unwrap());
                } else {
                    self.upsert(id, ItemKind::User { text });
                }
                if at > 0 && let Some(&row) = self.rows.get(id) {
                    self.items[row].sent_at.get_or_insert(at);
                }
            }
            "agentMessage" | "plan" | "reasoning" => {
                let text = if item_type == "reasoning" {
                    [&item["summary"], &item["content"]]
                        .into_iter()
                        .flat_map(|a| a.as_array().into_iter().flatten())
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n")
                } else {
                    item["text"].as_str().unwrap_or("").to_owned()
                };
                let existing = self.rows.get(id).map(|row| &self.items[*row].kind);
                let text = if text.is_empty() {
                    match existing {
                        Some(
                            ItemKind::Assistant { text, .. } | ItemKind::Reasoning { text, .. },
                        ) => text.clone(),
                        _ => text,
                    }
                } else {
                    text
                };
                if text.is_empty() {
                    return;
                }
                if done
                    && item_type == "agentMessage"
                    && !matches!(
                        existing,
                        Some(ItemKind::Assistant {
                            streaming: false,
                            ..
                        })
                    )
                    && let Some(live) = &mut self.state.live
                {
                    live.message_finished(at, None);
                }
                self.upsert(
                    id,
                    if item_type == "agentMessage" {
                        ItemKind::Assistant {
                            text,
                            streaming: !done,
                        }
                    } else {
                        ItemKind::Reasoning {
                            text,
                            streaming: !done,
                        }
                    },
                );
            }
            "commandExecution" | "fileChange" | "mcpToolCall" | "dynamicToolCall" | "webSearch" => {
                let name = match item_type {
                    "commandExecution" => "bash",
                    "fileChange" => "fileChange",
                    other => other,
                };
                let mut tool = self
                    .rows
                    .get(id)
                    .and_then(|row| self.tool(*row))
                    .cloned()
                    .unwrap_or_else(|| Self::blank_tool(id, name));
                match item_type {
                    "commandExecution" => {
                        if let Some(command) = item["command"].as_str() {
                            tool.input = json!({"command":command});
                        }
                        if let Some(output) = item["aggregatedOutput"].as_str() {
                            tool.output = output.to_owned();
                        }
                    }
                    "fileChange" => {
                        if let Some(changes) = item["changes"].as_array() {
                            tool.input = json!({"paths":changes.iter().filter_map(|change| change["path"].as_str()).collect::<Vec<_>>()});
                            let diffs = changes
                                .iter()
                                .filter_map(|change| change["diff"].as_str())
                                .collect::<Vec<_>>()
                                .join("\n");
                            if !diffs.is_empty() {
                                tool.output = diffs;
                            }
                        }
                    }
                    "webSearch" => tool.input = json!({"query":item["query"]}),
                    _ => {
                        tool.input = json!({"server":item["server"],"tool":item["tool"],"arguments":item["arguments"]});
                        if let Some(output) = item.get("result").filter(|v| !v.is_null()) {
                            let texts = output["content"].as_array().map(|parts| parts.iter()
                                .filter_map(|part| part["text"].as_str()).collect::<Vec<_>>().join("\n"))
                                .filter(|text| !text.is_empty());
                            tool.output = texts.unwrap_or_else(|| output.to_string());
                        }
                        if let Some(error) = item["error"]["message"].as_str() {
                            tool.output = error.to_owned();
                        }
                    }
                }
                tool.duration_ms = item["durationMs"].as_u64();
                tool.status = if tool.approval_request.is_some() {
                    ToolStatus::AwaitingApproval
                } else {
                    match item["status"].as_str() {
                        Some("failed") => ToolStatus::Failed,
                        Some("declined") => ToolStatus::Denied,
                        Some("interrupted") => ToolStatus::Stopped,
                        Some("completed") => ToolStatus::Done,
                        _ if done => ToolStatus::Done,
                        _ => ToolStatus::Running,
                    }
                };
                if done && item_type == "mcpToolCall" && self.repeated_tool_timeout(&tool) {
                    self.signals.push(Signal::Notify(format!("{} 已连续两次超时。请先检查操作是否已生效，避免重复执行。", tool.input["tool"].as_str().unwrap_or("外部工具"))));
                }
                self.upsert(id, ItemKind::Tool(tool));
                if done && matches!(item_type, "fileChange" | "commandExecution") {
                    self.signals.push(Signal::FilesChanged);
                }
            }
            // Codex's built-in view_image. Consecutive views fold into one
            // "已查看 N 张图像" row, like the Codex app.
            "imageView" => {
                let Some(path) = item["path"].as_str() else { return };
                if let Some(&row) = self.rows.get(id) {
                    if done && let Some(ItemKind::Tool(tool)) = self.items.get(row).map(|item| item.kind.clone()) {
                        let mut tool = tool;
                        tool.status = ToolStatus::Done;
                        self.items[row].kind = ItemKind::Tool(tool);
                        self.touch(row);
                    }
                    return;
                }
                let last = self.items.len().checked_sub(1);
                let folded = last.filter(|&row| self.tool(row).is_some_and(|tool| tool.name == "view_image" && tool.input["paths"].is_array()));
                if let Some(row) = folded {
                    let ItemKind::Tool(mut tool) = self.items[row].kind.clone() else { return };
                    if let Some(paths) = tool.input["paths"].as_array_mut() && paths.len() < 12 {
                        paths.push(json!(path));
                    }
                    if !done { tool.status = ToolStatus::Running; }
                    self.items[row].kind = ItemKind::Tool(tool);
                    self.touch(row);
                    self.rows.insert(id.to_owned(), row);
                } else {
                    let mut tool = Self::blank_tool(id, "view_image");
                    tool.input = json!({"paths":[path]});
                    if done { tool.status = ToolStatus::Done; }
                    self.upsert(id, ItemKind::Tool(tool));
                }
            }
            _ => {}
        }
    }

    fn mark_fork_boundary(&mut self, turn: &Value, item: &Value) {
        let (Some(turn), Some(native)) = (turn.as_str(), item["id"].as_str()) else { return; };
        if item["type"] == "userMessage" && let Some(row) = self.rows.get(native) {
            self.fork_boundaries.entry(turn.to_owned()).or_insert(self.items[*row].id);
        }
    }

    fn delta(&mut self, method: &str, params: &Value, at: u64) {
        let (Some(id), Some(delta)) = (params["itemId"].as_str(), params["delta"].as_str()) else {
            return;
        };
        if delta.is_empty() {
            return;
        }
        let kind = self.rows.get(id).map(|row| self.items[*row].kind.clone());
        if method == "item/commandExecution/outputDelta" || method == "item/fileChange/outputDelta"
        {
            let mut tool = match kind {
                Some(ItemKind::Tool(tool)) => tool,
                _ => Self::blank_tool(
                    id,
                    if method.contains("commandExecution") {
                        "bash"
                    } else {
                        "fileChange"
                    },
                ),
            };
            tool.output.push_str(delta);
            self.upsert(id, ItemKind::Tool(tool));
            return;
        }
        let mut text = match kind {
            Some(ItemKind::Assistant { text, .. } | ItemKind::Reasoning { text, .. }) => text,
            _ => String::new(),
        };
        text.push_str(delta);
        if method == "item/agentMessage/delta" {
            if let Some(live) = &mut self.state.live {
                live.token_arrived(at);
                live.add_chars(delta.chars().count());
            }
            self.upsert(
                id,
                ItemKind::Assistant {
                    text,
                    streaming: true,
                },
            );
        } else {
            self.upsert(
                id,
                ItemKind::Reasoning {
                    text,
                    streaming: true,
                },
            );
        }
    }

    fn server_request(&mut self, method: &str, id: &Value, params: &Value) {
        let key = id.to_string();
        if self.pending.contains_key(&key) {
            return;
        }
        let native_id = params["itemId"].as_str();
        let (name, title, detail, approval) = match method {
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                let file = method.contains("fileChange");
                let choices = params["availableDecisions"].as_array();
                let allowed =
                    |decision| choices.is_none_or(|choices| choices.iter().any(|v| v == decision));
                let mut supported = Vec::new();
                if allowed("accept") {
                    supported.push(ApprovalChoice::Allow);
                }
                if allowed("acceptForSession") {
                    supported.push(ApprovalChoice::AllowForSession);
                }
                let cancel = if allowed("decline") {
                    "decline"
                } else {
                    "cancel"
                };
                if allowed(cancel) {
                    supported.push(ApprovalChoice::Deny);
                }
                let title = if file {
                    "允许修改文件？"
                } else if params["kind"] == "stdin" {
                    "允许向运行中的命令发送输入？"
                } else if !params["networkApprovalContext"].is_null() {
                    "允许此命令访问网络？"
                } else {
                    "运行这条命令？"
                };
                let detail = params["reason"].as_str().unwrap_or_default().to_owned();
                (
                    if file { "fileChange" } else { "bash" },
                    title,
                    detail,
                    Approval::Decision {
                        choices: supported,
                        cancel,
                    },
                )
            }
            "item/permissions/requestApproval" if params["permissions"].is_object() => (
                "permissions",
                "允许额外权限？",
                params["reason"].as_str().unwrap_or_default().to_owned(),
                Approval::Permissions {
                    requested: params["permissions"].clone(),
                },
            ),
            // The app did not host these tools nor delegate auth. Never reply
            // as if the user had granted them.
            _ => {
                self.request_errors.insert(key, json!({"id":id,"error":{"code":-32601,"message":"This request is not supported by Dolina"}}));
                self.notice(Level::Warning, format!("Codex 请求暂不支持：{method}"));
                return;
            }
        };
        if approval.choices().is_empty() {
            self.request_errors.insert(
                key,
                json!({"id":id,"error":{"code":-32602,"message":"No supported approval decision"}}),
            );
            self.notice(Level::Warning, "Codex 没有提供 Dolina 支持的审批决定。");
            return;
        }
        let row_key = native_id
            .filter(|id| {
                self.rows
                    .get(*id)
                    .and_then(|row| self.tool(*row))
                    .is_none_or(|tool| tool.approval_prompt.is_none())
            })
            .map(str::to_owned)
            .unwrap_or_else(|| format!("approval:{key}"));
        let mut tool = self
            .rows
            .get(&row_key)
            .and_then(|index| self.tool(*index))
            .cloned()
            .unwrap_or_else(|| Self::blank_tool(&row_key, name));
        if let Some(command) = params["command"].as_str() {
            tool.input = json!({"command":command});
        }
        tool.status = ToolStatus::AwaitingApproval;
        tool.approval_request = Some(key.clone());
        let target = match name {
            "bash" => tool.input["command"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            "fileChange" => params["grantRoot"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    tool.input["paths"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(
                            "
",
                        )
                }),
            _ if params["permissions"]["network"]["enabled"] == true
                && params["permissions"]["fileSystem"].is_null() =>
            {
                "本轮网络访问".into()
            }
            _ => serde_json::to_string_pretty(&params["permissions"]).unwrap_or_default(),
        };
        tool.approval_prompt = Some(ApprovalPrompt {
            title: title.into(),
            target,
            detail,
            choices: approval.choices(),
            denial_stops_turn: matches!(
                approval,
                Approval::Decision {
                    cancel: "cancel",
                    ..
                }
            ),
            allow_for_turn: matches!(approval, Approval::Permissions { .. }),
        });
        let row = self.upsert(&row_key, ItemKind::Tool(tool));
        self.pending.insert(
            key,
            Pending {
                id: id.clone(),
                row,
                command_scope: command_scope(method, params, &approval),
                approval,
            },
        );
    }

    fn resolve(&mut self, key: &str, outcome: ApprovalOutcome) {
        if let Some(pending) = self.pending.remove(key)
            && let ItemKind::Tool(tool) = &mut self.items[pending.row].kind
        {
            tool.approval_request = None;
            tool.status = match outcome {
                ApprovalOutcome::Allowed { .. } => ToolStatus::Running,
                ApprovalOutcome::Denied { .. } => ToolStatus::Denied,
                ApprovalOutcome::Cancelled => ToolStatus::Stopped,
            };
            tool.approval = Some(outcome);
            self.touch(pending.row);
        }
    }

    fn clear_pending(&mut self) {
        for key in self.pending.keys().cloned().collect::<Vec<_>>() {
            self.resolve(&key, ApprovalOutcome::Cancelled);
        }
    }

    fn finish_turn(&mut self, at: u64, status: &str) {
        if status == "completed" {
            let keys: Vec<_> = self.pending.iter().filter(|(_, pending)| {
                !self.children.values().any(|child| child.approval_rows.contains(&pending.row))
            }).map(|(key, _)| key.clone()).collect();
            for key in keys { self.resolve(&key, ApprovalOutcome::Cancelled); }
        } else {
            self.clear_pending();
        }
        for index in 0..self.items.len() {
            match &mut self.items[index].kind {
                ItemKind::Assistant { streaming, .. } | ItemKind::Reasoning { streaming, .. }
                    if *streaming =>
                {
                    *streaming = false;
                    self.touch(index);
                }
                ItemKind::Tool(tool) if tool.status == ToolStatus::Running && !(status == "completed"
                    && self.children.values().any(|child| child.row == index || child.approval_rows.contains(&index))) => {
                    tool.status = match status {
                        "completed" => ToolStatus::Done,
                        "failed" => ToolStatus::Failed,
                        _ => ToolStatus::Stopped,
                    };
                    self.touch(index);
                }
                _ => {}
            }
        }
        if let Some(live) = self.state.live.take() {
            self.state.finish_turn(&self.items, live.summary(at));
        }
        self.turn = None;
        self.starting_text = None;
        self.optimistic_user = None;
        self.state.running = false;
        self.state.compacting = false;
        if let Some(compaction) = self.compaction.take() {
            if compaction.completed {
                let after = compaction.post_tokens;
                if compaction.manual || self.state.context_tokens().is_none() {
                    self.state.compacted(after);
                }
                self.signals.push(Signal::Compacted { before: compaction.before, after, auto: !compaction.manual });
            } else if compaction.manual {
                self.signals.push(Signal::CompactionFailed("Codex 未确认压缩完成".into()));
            }
        }
        self.signals.push(Signal::FilesChanged);
        if status == "completed" && !self.stop_requested {
            self.signals.push(Signal::Finished);
        }
        self.stop_requested = false;
        self.stopping = false;
    }

    fn fail_start(&mut self, error: String) {
        self.bootstrap = Bootstrap::Failed;
        self.state.synced = true;
        self.state.native_confirmed = false;
        self.startup_error = Some(error.clone());
        self.notice(Level::Error, error);
    }

    fn thread_ready(&mut self, result: &Value) {
        let thread = &result["thread"];
        let Some(id) = thread["id"]
            .as_str()
            .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        else {
            self.fail_start("Codex 没有返回有效的 thread ID".into());
            return;
        };
        if self
            .resume
            .as_deref()
            .is_some_and(|expected| expected != id)
        {
            self.fail_start("Codex 没有恢复索引所指的原会话".into());
            return;
        }
        self.bootstrap = Bootstrap::Ready;
        self.thread = Some(id.to_owned());
        self.state.provider_session_id = self.thread.clone();
        self.state.session_ref = thread["path"].as_str().map(str::to_owned);
        self.state.native_confirmed = true;
        self.state.synced = true;
        if let Some(model) = result["model"].as_str()
            && self
                .state
                .model
                .as_ref()
                .is_none_or(|selected| selected.id == model)
        {
            self.state.model.get_or_insert_with(|| runtime_model(model));
        }
        if self.state.effort.is_none() {
            self.state.effort = effort(&result["reasoningEffort"]);
        }
    }

    fn response(&mut self, at: u64, id: u64, frame: &Value) {
        let Some(method) = self.calls.remove(&id) else {
            return;
        };
        if method == "config/read" {
            self.configured_instructions = Some(configured_text(frame));
            if !self.instructions_available() {
                self.notice(Level::Warning, "未能读取 Codex 原有指令，已跳过追加系统指令");
            }
            self.bootstrap = Bootstrap::Open;
            return;
        }
        if method == "thread/read" {
            let thread = &frame["result"]["thread"];
            if let Some(child) = thread["id"].as_str().and_then(|id| self.children.get(id)) {
                let row = child.row;
                if let Some(role) = thread["agentRole"].as_str()
                    && let ItemKind::Tool(tool) = &mut self.items[row].kind
                {
                    tool.input["subagent_type"] = json!(role);
                    if let Some(display) = self.extensions.subagent_display.get(role) {
                        tool.input["dolina_subagent"] = display.clone();
                    }
                    self.touch(row);
                }
            }
            return;
        }
        if let Some(error) = frame.get("error") {
            let message = error["message"].as_str().unwrap_or("未知错误");
            if matches!(
                method.as_str(),
                "initialize" | "thread/start" | "thread/resume"
            ) {
                self.fail_start(format!("Codex {method} 失败：{message}"));
                return;
            }
            self.notice(Level::Error, format!("Codex {method} 失败：{message}"));
            match method.as_str() {
                "turn/start" => {
                    if let Some(text) = self.starting_text.take() {
                        self.signals.push(Signal::RestoreDraft(text));
                    }
                    self.finish_turn(at, "failed");
                }
                "skills/extraRoots/set" => self.bootstrap = Bootstrap::Open,
                "thread/compact/start" => self.finish_turn(at, "failed"),
                "turn/steer" => {
                    if let Some(text) = self.steer_requests.remove(&id) {
                        self.signals.push(Signal::RestoreDraft(text));
                    }
                }
                "turn/interrupt" => {
                    self.stopping = false;
                    self.stop_requested = false;
                }
                _ => {}
            }
            return;
        }
        let result = &frame["result"];
        match method.as_str() {
            "initialize" => self.bootstrap = Bootstrap::Notify,
            "skills/extraRoots/set" => self.bootstrap = Bootstrap::Open,
            "thread/start" | "thread/resume" => self.thread_ready(result),
            "turn/start" => {
                if self.state.running
                    && let Some(turn) = result["turn"]["id"].as_str()
                {
                    self.turn = Some(turn.to_owned());
                    self.seen_turns.insert(turn.to_owned());
                }
                // The server accepted the message; the native user item follows.
                self.starting_text = None;
                if self.started_settings_revision == self.settings_revision {
                    self.signals.push(Signal::ModelConfirmed);
                }
            }
            "turn/steer" => {
                self.steer_requests.remove(&id);
            }
            _ => {}
        }
    }

    fn received(&mut self, at: u64, frame: &Value) {
        let Some(method) = frame["method"].as_str() else {
            if let Some(id) = frame["id"].as_u64() {
                self.response(at, id, frame);
            }
            return;
        };
        let params = &frame["params"];
        if let Some(thread) = params["threadId"].as_str()
            && self
                .thread
                .as_deref()
                .is_some_and(|current| current != thread)
        {
            if self.children.contains_key(thread) { self.child_frame(thread, method, frame, at); }
            return;
        }
        if let Some(id) = frame.get("id") {
            self.server_request(method, id, params);
            return;
        }
        match method {
            "turn/started" => {
                let Some(turn) = params["turn"]["id"].as_str() else {
                    return;
                };
                if !self.state.running {
                    return;
                }
                self.turn = Some(turn.into());
                self.seen_turns.insert(turn.into());
            }
            "turn/completed" if self.state.running => {
                if self
                    .turn
                    .as_deref()
                    .is_some_and(|id| params["turn"]["id"] != id)
                {
                    return;
                }
                if let Some(items) = params["turn"]["items"].as_array() {
                    for item in items {
                        self.item(item, true, at);
                    }
                    if let Some(first) = items.iter().find(|item| item["type"] == "userMessage") {
                        self.mark_fork_boundary(&params["turn"]["id"], first);
                    }
                }
                let status = params["turn"]["status"].as_str().unwrap_or("failed");
                if let Some(error) = params["turn"]["error"]["message"].as_str() {
                    self.notice(Level::Error, error);
                }
                self.finish_turn(at, status);
            }
            "item/started" | "item/completed" => {
                let first = self.optimistic_user;
                self.item(&params["item"], method == "item/completed", at);
                if first.is_some() && self.optimistic_user.is_none() {
                    self.mark_fork_boundary(&params["turnId"], &params["item"]);
                }
            }
            "item/agentMessage/delta"
            | "item/reasoning/summaryTextDelta"
            | "item/reasoning/textDelta"
            | "item/plan/delta"
            | "item/commandExecution/outputDelta"
            | "item/fileChange/outputDelta" => self.delta(method, params, at),
            "serverRequest/resolved" => {
                self.resolve(&params["requestId"].to_string(), ApprovalOutcome::Cancelled)
            }
            "thread/tokenUsage/updated" => self.usage(params),
            "thread/name/updated" => {
                if let Some(name) = params["threadName"].as_str().filter(|s| !s.is_empty()) {
                    self.state.title = Some(name.into());
                }
            }
            "thread/started"
                if self.state.native_confirmed
                    && params["thread"]["id"] == self.thread.as_deref().unwrap_or_default() =>
            {
                if let Some(path) = params["thread"]["path"].as_str() {
                    self.state.session_ref = Some(path.to_owned());
                }
            }
            "error" if params["willRetry"] == true => {
                if let Some(message) = params["error"]["message"].as_str() {
                    self.notice(Level::Warning, message);
                }
            }
            _ => {}
        }
    }

    fn usage(&mut self, params: &Value) {
        let usage = &params["tokenUsage"];
        let tokens = |kind| usage["total"][kind].as_u64();
        let last = usage["last"]["totalTokens"].as_u64();
        if let Some(compaction) = &mut self.compaction {
            let same_turn = self.turn.as_deref().is_some_and(|turn| params["turnId"] == turn);
            // Codex can publish its context estimate before item/completed.
            // In that snapshot last.totalTokens is the remaining context,
            // not a request's input/output usage; its breakdown is zero.
            let context_only = ["inputTokens", "outputTokens", "cachedInputTokens", "reasoningOutputTokens"]
                .into_iter().all(|key| usage["last"][key].as_u64() == Some(0));
            if (same_turn && context_only) || (compaction.completed && compaction.manual
                && (same_turn || params["turnId"].is_null()))
            {
                compaction.post_tokens = last.or(compaction.post_tokens);
            }
        }
        self.report_auto_compaction();
        let window = usage["modelContextWindow"].as_u64().filter(|n| *n > 0)
            .or_else(|| self.state.stats.as_ref()?.context_usage.as_ref().map(|usage| usage.context_window))
            .unwrap_or_default();
        self.state.context_after_compaction = last.is_none() && self.state.context_after_compaction;
        self.state.stats = Some(Stats {
            tokens: TokenTotals {
                input: tokens("inputTokens").zip(tokens("cachedInputTokens")).map(|(input, read)|
                    input.saturating_sub(read).saturating_sub(tokens("cacheWriteInputTokens").unwrap_or_default())),
                output: tokens("outputTokens"),
                cache_read: tokens("cachedInputTokens"),
                cache_write: tokens("cacheWriteInputTokens"),
                total: tokens("totalTokens"),
            },
            context_usage: Some(ContextUsage {
                tokens: last,
                context_window: window,
                percent: last
                    .filter(|_| window > 0)
                    .map(|n| 100. * n as f64 / window as f64),
            }),
            ..Default::default()
        });
    }

    fn context_tokens(&self) -> Option<u64> {
        self.state.stats.as_ref()?.context_usage.as_ref()?.tokens
    }

    // An automatic compaction happens inside a running turn. Report it where
    // it finished, as soon as its post-compaction size is known, instead of
    // after the turn ends. A manual compaction is its own turn and is still
    // reported when that turn completes.
    fn report_auto_compaction(&mut self) {
        if self.compaction.as_ref().is_some_and(|c| c.completed && !c.manual && c.post_tokens.is_some()) {
            let compaction = self.compaction.take().unwrap();
            self.signals.push(Signal::Compacted { before: compaction.before, after: compaction.post_tokens, auto: true });
        }
    }

    fn begin_compaction(&mut self, manual: bool) {
        self.compaction = Some(Compaction { before: self.context_tokens(), manual, completed: false, post_tokens: None });
        self.state.compacting = true;

    }

    fn sent(&mut self, at: u64, frame: &Value) {
        let Some(method) = frame["method"].as_str() else {
            let key = frame["id"].to_string();
            self.request_errors.remove(&key);
            // Resolve only from the successfully written wire decision, not
            // the earlier UI Answer record (which may precede a broken pipe).
            if let Some(pending) = self.pending.get(&key) {
                let result = &frame["result"];
                let outcome = if result["decision"] == "acceptForSession" {
                    ApprovalOutcome::Allowed {
                        always: true,
                        edited: None,
                    }
                } else if result["decision"] == "accept"
                    || matches!(&pending.approval,
                    Approval::Permissions { requested } if result["permissions"] == *requested
                        && requested.as_object().is_some_and(|permissions| !permissions.is_empty()))
                {
                    ApprovalOutcome::Allowed {
                        always: false,
                        edited: None,
                    }
                } else {
                    ApprovalOutcome::Denied {
                        reason: String::new(),
                    }
                };
                self.resolve(&key, outcome);
            }
            return;
        };
        if let Some(id) = frame["id"].as_u64() {
            self.next = self.next.max(id.saturating_add(1));
            self.calls.insert(id, method.to_owned());
        }
        let params = &frame["params"];
        match method {
            "thread/read" => {
                if let Some(child) = params["threadId"].as_str().and_then(|id| self.children.get_mut(id)) { child.read_role = false; }
            }
            "initialize" | "skills/extraRoots/set" | "config/read" | "thread/start" | "thread/resume" => self.bootstrap = Bootstrap::Waiting,
            "initialized" => self.bootstrap = if self.extensions.skill_root.is_some() { Bootstrap::Skills } else { Bootstrap::Open },
            "turn/start" => {
                self.extensions.user_preferences = None;
                self.started_settings_revision = self.settings_revision;
                self.thread = params["threadId"].as_str().map(str::to_owned);
                let text = input_text(&params["input"]);
                if self.state.title.is_none() {
                    self.state.title = Some(agent_core::text::first_line(&text));
                }
                let row = self.push(ItemKind::User { text: text.clone() });
                self.items[row].sent_at = Some(at);
                self.optimistic_user = Some(row);
                self.starting_text = Some(text);
                self.state.running = true;
                self.state.live = Some(LiveTurn::new(at));
                self.turn = None;
                if let Some(model) = params["model"].as_str()
                    && self.state.model.as_ref().is_none_or(|m| m.id != model)
                {
                    self.state.model = Some(runtime_model(model));
                }
                if let Some(effort) = effort(&params["effort"]) {
                    self.state.effort = Some(effort);
                }
                self.state.mode = match params["sandboxPolicy"]["type"].as_str() {
                    Some("workspaceWrite") if params["approvalsReviewer"] == "auto_review" => PermissionMode::Auto,
                    Some("workspaceWrite") => PermissionMode::AcceptEdits,
                    Some("dangerFullAccess") => PermissionMode::Bypass,
                    Some("readOnly") if params["approvalPolicy"] == "untrusted" => PermissionMode::Ask,
                    Some("readOnly") => PermissionMode::ReadOnly,
                    _ => self.state.mode,
                };
            }
            "turn/steer" => {
                if let Some(id) = frame["id"].as_u64() {
                    self.steer_requests.insert(id, input_text(&params["input"]));
                }
            }
            "thread/compact/start" => {
                self.begin_compaction(true);
                self.state.running = true;
            }
            "turn/interrupt" => {
                self.stop_requested = true;
                self.stopping = true;
            }
            _ => {}
        }
    }

    fn prepare_thread(&self) -> Value {
        if self.configured_instructions.is_none()
            && (self.extensions.instructions.is_some() || self.extensions.skill_instructions.is_some())
        {
            return request(self.next, "config/read", json!({"cwd":self.cwd,"includeLayers":false}));
        }
        self.open_thread()
    }

    fn open_thread(&self) -> Value {
        let mut params = json!({
            "cwd":self.cwd, "sandbox":sandbox_mode(self.state.mode),
        });
        apply_approval(&mut params, self.state.mode);
        if matches!(self.state.mode, PermissionMode::AcceptEdits | PermissionMode::Auto) && !self.extra_dirs.is_empty() {
            params["config"] =
                json!({"sandbox_workspace_write":{"writable_roots":self.extra_dirs}});
        }
        if !self.extensions.mcp.is_empty() || !self.extensions.disabled_mcp.is_empty() {
            if params["config"].is_null() { params["config"] = json!({}); }
            let mut servers = agent_core::McpLaunch::as_map_with_timeout(&self.extensions.mcp, "tool_timeout_sec");
            for name in &self.extensions.disabled_mcp {
                servers[name.as_str()] = json!({"command":"/usr/bin/true","enabled":false});
            }
            // Dolina enforces these servers' permissions itself, so Codex need not ask
            // a second time. Codex sends that question as an MCP elicitation Dolina
            // cannot answer, which would reject every write call.
            for name in &self.extensions.approved_mcp {
                if let Some(server) = servers.get_mut(name.as_str()) {
                    server["default_tools_approval_mode"] = json!("approve");
                }
            }
            params["config"]["mcp_servers"] = servers;
        }
        if !self.extensions.codex_agents.is_empty() {
            params["config"]["agents"] = json!(self.extensions.codex_agents);
        }
        if let Some(injection) = &self.extensions.model_injection
            && let Some(provider) = injection.active_provider()
        {
            if params["config"].is_null() {
                params["config"] = json!({});
            }
            params["config"]["model_provider"] = json!("dolina");
            params["config"]["model_providers"] = json!({
                "dolina": {
                    "name": provider.name,
                    "base_url": provider.v1_url,
                    "wire_api": "responses",
                    "env_key": "DOLINA_CODEX_API_KEY",
                }
            });
            params["modelProvider"] = json!("dolina");
            let model_id = self
                .state
                .model
                .as_ref()
                .map(|model| model.id.as_str())
                .filter(|id| !id.is_empty())
                .unwrap_or(injection.model_id.as_str());
            if !model_id.is_empty() {
                params["model"] = json!(model_id);
            }
        }
        if let Some(resume) = &self.resume {
            params["threadId"] = json!(resume);
            params["excludeTurns"] = json!(true);
            request(self.next, "thread/resume", params)
        } else {
            match self.extensions.persistence {
                agent_core::SessionPersistence::Ephemeral => params["ephemeral"] = json!(true),
                // Paginated forks reference the private parent's file and
                // cannot stand alone when explicitly exported to Codex.
                agent_core::SessionPersistence::Managed(_) => params["historyMode"] = json!("legacy"),
                agent_core::SessionPersistence::Native => {}
            }
            request(self.next, "thread/start", params)
        }
    }

    fn turn_start(&self, thread: &str, input: Value) -> Value {
        let sandbox = match self.state.mode {
            PermissionMode::Bypass => json!({"type":"dangerFullAccess"}),
            PermissionMode::AcceptEdits | PermissionMode::Auto => {
                json!({"type":"workspaceWrite","writableRoots":self.extra_dirs})
            }
            _ => json!({"type":"readOnly"}),
        };
        let mut params = json!({
            "threadId":thread, "input":input, "sandboxPolicy":sandbox,
        });
        apply_approval(&mut params, self.state.mode);
        if let Some(model) = &self.state.model {
            params["model"] = json!(model.id);
        }
        if let Some(effort) = self.state.effort {
            params["effort"] = json!(wire_effort(effort));
        }
        request(self.next, "turn/start", params)
    }

    fn apply_setting(&mut self, option: &ChatOption) {
        match option {
            ChatOption::Mode(mode) => self.state.mode = *mode,
            ChatOption::Model(model) => {
                self.settings_revision += 1;
                // Effort belongs to the new model, not the model we just left.
                self.state.effort = model.default_effort;
                self.state.model = Some(model.clone());
            }
            ChatOption::Effort(effort) => {
                self.settings_revision += 1;
                self.state.effort = Some(*effort);
            }
            ChatOption::AutoCompaction(_) => {}
        }
    }
}

fn runtime_model(model: &str) -> agent_core::ModelInfo {
    agent_core::ModelInfo {
        id: model.into(),
        name: model.into(),
        provider: "codex".into(),
        ..Default::default()
    }
}

impl ChatDriver for CodexDriver {
    fn runtime_reply(&mut self, frame: &Value, probe: &mut agent_core::runtime::SearchProbe) -> Option<Value> {
        let p = &frame["params"];
        if self.extensions.runtime_search && frame["method"] == "item/completed"
            && self.thread.as_ref().is_some_and(|id| p["threadId"] == *id)
            && self.turn.as_ref().is_some_and(|id| p["turnId"] == *id)
            && p["item"]["type"] == "commandExecution"
            && matches!(p["item"]["exitCode"].as_i64(), Some(126 | 127))
        {
            // Only request a fresh lookup. A shell exit code alone cannot tell
            // us which executable failed. Never inject during a running turn.
            probe.invalidate();
        }
        None
    }

    fn prepare_runtime(&mut self, probe: &agent_core::runtime::SearchProbe) -> Option<Value> {
        if !self.extensions.runtime_search || self.runtime_unsupported || !self.instructions_available()
            || !self.ready() || self.state.running || self.stopping || self.stop_requested
            || self.turn.is_some() || self.compaction.is_some() || self.runtime_pending()
        {
            return None;
        }
        let thread = self.thread.as_ref()?;
        let (snapshot, _) = probe.snapshot(self.state.mode);
        if self.runtime_sent == Some(snapshot) { return None; }
        // Separate string IDs cannot collide with normal, replayable numeric calls.
        let id = format!("pg-search-{}", uuid::Uuid::new_v4());
        self.runtime_request = Some((id.clone(), snapshot));
        Some(json!({"id":id,"method":"thread/inject_items","params":{
            "threadId":thread,"items":[{"type":"message","role":"developer",
                "content":[{"type":"input_text","text":snapshot.text()}]}]
        }}))
    }

    fn runtime_pending(&self) -> bool { self.runtime_request.is_some() }

    fn runtime_ack(&mut self, frame: &Value) -> bool {
        let Some((id, snapshot)) = &self.runtime_request else { return false; };
        if frame["id"] != *id || frame.get("method").is_some() { return false; }
        if frame["result"].is_object() && frame.get("error").is_none() {
            self.runtime_sent = Some(*snapshot);
        } else if frame["error"].is_object() {
            // Older servers continue with static instructions for this process.
            self.runtime_unsupported = true;
        } else {
            return false;
        }
        self.runtime_request = None;
        true
    }

    fn instructions_available(&self) -> bool {
        !matches!(self.configured_instructions, Some(Err(())))
    }

    fn wire_frame(&self, frame: &Value) -> Option<Value> {
        match frame["method"].as_str()? {
            "thread/start" | "thread/resume" => {
                let original = self.configured_instructions.as_ref()?.as_ref().ok()?;
                let parts = [Some(original.as_str()), self.extensions.instructions.as_deref(), self.extensions.skill_instructions.as_deref()];
                let mut wire = frame.clone();
                wire["params"]["developerInstructions"] = json!(parts.into_iter().flatten()
                    .filter(|text| !text.trim().is_empty()).collect::<Vec<_>>().join("\n\n"));
                Some(wire)
            }
            "turn/start" => {
                let text = self.extensions.user_preferences.as_ref()?;
                let mut wire = frame.clone();
                wire["params"]["input"].as_array_mut()?.push(json!({"type":"text","text":text,"text_elements":[]}));
                Some(wire)
            }
            _ => None,
        }
    }

    fn configure_extensions(&mut self, extensions: &agent_core::ExtensionSet) {
        self.extensions.clone_from(extensions);
    }

    fn apply(&mut self, record: &Record) {
        match record {
            Record::Launch {
                resume,
                cwd,
                extra_dirs, subagent_display,
                ..
            } => {
                self.extensions.subagent_display.clone_from(subagent_display);
                self.resume.clone_from(resume);
                self.cwd.clone_from(cwd);
                self.extra_dirs.clone_from(extra_dirs);
            }
            Record::Start { .. } => {
                self.bootstrap = Bootstrap::Initialize;
                self.runtime_request = None;
                self.runtime_sent = None;
                self.runtime_unsupported = false;
                self.configured_instructions = None;
                self.calls.clear();
                self.request_errors.clear();
                self.children.clear();
                self.thread = None;
                self.startup_error = None;
                self.state.native_confirmed = false;
                self.state.synced = false;
            }
            Record::In { at, frame } => self.received(*at, frame),
            Record::Out { at, frame } => self.sent(*at, frame),
            Record::Import { at, frame } => {
                if self.state.model.is_none()
                    && let Some(model) = frame["model"].as_str()
                {
                    self.state.model = Some(runtime_model(model));
                }
                if self.state.effort.is_none() {
                    self.state.effort = effort(&frame["reasoningEffort"]);
                }
                if let Some(turns) = frame["turns"].as_array() {
                    for turn in turns {
                        if turn["id"]
                            .as_str()
                            .is_some_and(|id| self.seen_turns.contains(id))
                        {
                            continue;
                        }
                        if let Some(items) = turn["items"].as_array() {
                            for item in items {
                                let at = turn["startedAt"].as_u64().filter(|at| *at > 0)
                                    .map_or(*at, |at| if at < 100_000_000_000 { at * 1000 } else { at });
                                self.item(item, true, at);
                            }
                            if let Some(first) = items.iter().find(|item| item["type"] == "userMessage") {
                                self.mark_fork_boundary(&turn["id"], first);
                            }
                        }
                    }
                }
            }
            Record::Note { level, text, .. } => self.notice(*level, text),
            Record::Setting { option, .. } => self.apply_setting(option),
            Record::Answer { .. } => {}
            Record::Queue { .. } | Record::CancelQueued { .. } => {}
            Record::Interrupt { .. } => {
                if self.state.running {
                    self.stop_requested = true;
                }
            }
            Record::Exit { at, code, .. } => {
                self.runtime_request = None;
                if self.state.running {
                    if let Some(text) = self.starting_text.take() {
                        self.signals.push(Signal::RestoreDraft(text));
                    }
                    self.finish_turn(*at, "interrupted");
                    self.notice(Level::Warning, "Codex 在回复完成前退出。");
                }
                if code.is_some()
                    && matches!(
                        self.bootstrap,
                        Bootstrap::Initialize
                            | Bootstrap::Notify
                            | Bootstrap::Open
                            | Bootstrap::Skills
                            | Bootstrap::Waiting
                    )
                {
                    self.fail_start(format!("Codex 在会话握手完成前退出（{code:?}）"));
                } else {
                    self.bootstrap = Bootstrap::Offline;
                }
                self.state.native_confirmed = false;
                self.state.synced = true;
                self.request_errors.clear();
                self.calls.clear();
                self.steer_requests.clear();
            }
        }
    }

    fn restore(&mut self, native: Option<Value>, stages: &[Vec<Record>]) {
        // A Codex conversation is created here, so all normal native turns are
        // also recorded locally. Native snapshots fill any unlogged turns;
        // never replay both representations of a locally recorded turn.
        for stage in stages {
            for record in stage {
                self.apply(record);
            }
            if let Some(last) = stage.last()
                && !matches!(last, Record::Exit { .. })
            {
                self.apply(&Record::Exit {
                    at: last.at(),
                    code: None,
                    stderr: String::new(),
                });
            }
        }
        if let Some(frame) = native {
            self.apply(&Record::Import { at: 0, frame });
        }
        self.bootstrap = Bootstrap::Offline;
        self.startup_error = None;
        self.state.native_confirmed = false;
        self.state.synced = true;
        self.signals.clear();
    }

    fn due(&self) -> Vec<Value> {
        let control = match self.bootstrap {
            Bootstrap::Initialize => {
                let mut hello = initialize(self.next);
                if matches!(self.extensions.persistence, agent_core::SessionPersistence::Managed(_)) {
                    hello["params"]["capabilities"]["experimentalApi"] = json!(true);
                }
                vec![hello]
            }
            Bootstrap::Notify => {
                let notice = json!({"method":"initialized"});
                if self.extensions.skill_root.is_some() { vec![notice] } else { vec![notice, self.prepare_thread()] }
            }
            Bootstrap::Skills => vec![request(self.next, "skills/extraRoots/set", json!({"extraRoots":[self.extensions.skill_root]}))],
            Bootstrap::Open => vec![self.prepare_thread()],
            Bootstrap::Ready if !self.stop_requested => self.children.iter().filter(|(_, child)| child.read_role)
                .enumerate().map(|(i, (id, _))| request(self.next + i as u64, "thread/read", json!({"threadId":id}))).collect(),
            _ => self.interrupt(),
        };
        control
            .into_iter()
            .chain(self.request_errors.values().cloned())
            .collect()
    }

    fn ready(&self) -> bool {
        self.bootstrap == Bootstrap::Ready
    }
    fn needs_handshake(&self) -> bool {
        true
    }
    fn startup_error(&self) -> Option<&str> {
        self.startup_error.as_deref()
    }
    fn items(&self) -> &[ChatItem] {
        &self.items
    }

    fn native_fork_boundary(&self, id: u64) -> Option<&str> {
        self.fork_boundaries.iter().find_map(|(turn, row)| (*row == id).then_some(turn.as_str()))
    }
    fn state(&self) -> &ChatState {
        &self.state
    }
    fn activity(&self) -> Activity {
        if !self.pending.is_empty() {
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
        if self.runtime_pending() { return Err(Rejection("Codex 正在准备本轮上下文".into())); }
        let thread = self
            .thread
            .as_deref()
            .filter(|_| self.ready())
            .ok_or_else(|| {
                Rejection(
                    self.startup_error
                        .clone()
                        .unwrap_or_else(|| "Codex 正在连接，请稍候".into()),
                )
            })?;
        let mut input = text_input(&message.text);
        if let Some(items) = input.as_array_mut() {
            items.extend(message.images.iter().map(|image|
                json!({"type":"image","url":format!("data:{};base64,{}", image.mime_type, image.data)})));
        }
        if self.state.running {
            if self.stop_requested || message.follow_up {
                return Err(Rejection("当前 Codex 回合无法接收排队消息".into()));
            }
            if !self.pending.is_empty() {
                return Err(Rejection("请先处理 Codex 的审批请求".into()));
            }
            let turn = self
                .turn
                .as_deref()
                .ok_or_else(|| Rejection("Codex 正在启动回合，请稍候".into()))?;
            Ok(vec![request(
                self.next,
                "turn/steer",
                json!({"threadId":thread, "expectedTurnId":turn,"input":input}),
            )])
        } else {
            Ok(vec![self.turn_start(thread, input)])
        }
    }

    fn command_approval_scope(&self, request_id: &str) -> Option<&CommandScope> {
        self.pending.get(request_id)?.command_scope.as_ref()
    }

    fn respond(&self, request_id: &str, answer: &Answer) -> Result<Vec<Value>, Rejection> {
        let pending = self
            .pending
            .get(request_id)
            .filter(|_| !self.stop_requested)
            .ok_or_else(|| Rejection("审批已结束".into()))?;
        let Answer::Approval {
            choice,
            edited,
            reason,
        } = answer
        else {
            return Err(Rejection("需要审批决定".into()));
        };
        if edited.is_some() || !reason.trim().is_empty() {
            return Err(Rejection(
                "Codex 原生审批不支持改写操作或附加拒绝说明".into(),
            ));
        }
        let result = pending
            .approval
            .result(*choice)
            .ok_or_else(|| Rejection("Codex 未提供这一审批决定".into()))?;
        Ok(vec![json!({"id":pending.id,"result":result})])
    }

    fn interrupt(&self) -> Vec<Value> {
        if !self.stop_requested || self.stopping {
            return vec![];
        }
        match (&self.thread, &self.turn) {
            (Some(thread), Some(turn)) => std::iter::once((thread, turn))
                .chain(self.children.iter().filter_map(|(id, child)| Some((id, child.turn.as_ref()?))))
                .enumerate().map(|(i,(id,turn))| request(self.next + i as u64, "turn/interrupt", json!({"threadId":id,"turnId":turn}))).collect(),
            _ => vec![],
        }
    }

    fn set_option(&self, option: &ChatOption) -> Result<Vec<Value>, Rejection> {
        match option {
            ChatOption::Mode(mode) if CODEX.descriptor().mode(*mode).is_some() => Ok(vec![]),
            ChatOption::Model(model)
                if (model.provider == "codex" || model.provider == "dolina")
                    && !model.id.is_empty() =>
            {
                Ok(vec![])
            }
            ChatOption::Effort(level)
                if self.state.model.as_ref().is_none_or(|model| {
                    model.supported_efforts.is_empty() || model.supported_efforts.contains(level)
                }) =>
            {
                Ok(vec![])
            }
            _ => Err(Rejection("Codex 不支持这个选项".into())),
        }
    }

    fn command(&self, action: &SessionCommand) -> Result<Vec<Value>, Rejection> {
        match action {
            SessionCommand::Compact { instructions: None } => {
                if self.state.running { return Err(Rejection("当前对话仍在运行，结束这轮后再压缩".into())); }
                let thread = self.thread.as_deref().filter(|_| self.ready())
                    .ok_or_else(|| Rejection("Codex 正在连接，请稍候".into()))?;
                Ok(vec![request(self.next, "thread/compact/start", json!({"threadId": thread}))])
            }
            SessionCommand::Compact { .. } => Err(Rejection("Codex 不支持为压缩添加说明".into())),
            _ => Err(Rejection("此操作尚未接入 Codex".into())),
        }
    }

    fn logged(&self, frame: &Value) -> Option<Value> {
        if frame["id"].as_u64().and_then(|id| self.calls.get(&id)).is_some_and(|method| method == "config/read") {
            // Replay must reproduce the warning on failure, without persisting any config or errors.
            let config = configured_text(frame).ok().map(|_| json!({}));
            return Some(json!({"id":frame["id"],"result":{"config":config}}));
        }
        if matches!(frame["method"].as_str(), Some("turn/started" | "turn/completed"))
            && frame["params"]["turn"]["items"].is_array()
        {
            let mut kept = frame.clone();
            if let Some(items) = kept["params"]["turn"]["items"].as_array_mut() {
                for item in items.iter_mut().filter(|item| item["type"] == "userMessage") {
                    if let Some(content) = item["content"].as_array_mut() { strip_prompt_extras(content); }
                }
            }
            return Some(kept);
        }
        if frame["params"]["item"]["type"] == "userMessage" {
            let mut kept = frame.clone();
            if let Some(items) = kept["params"]["item"]["content"].as_array_mut() {
                strip_prompt_extras(items);
            }
            return Some(kept);
        }
        // Only persist frames the driver uses. In particular, do not copy
        // unrelated account/credential, MCP, or raw model transport payloads.
        if let Some(method) = frame["method"].as_str() {
            let keep = matches!(
                method,
                "turn/started"
                    | "turn/completed"
                    | "item/started"
                    | "item/completed"
                    | "item/agentMessage/delta"
                    | "item/reasoning/summaryTextDelta"
                    | "item/reasoning/textDelta"
                    | "item/plan/delta"
                    | "item/commandExecution/outputDelta"
                    | "item/fileChange/outputDelta"
                    | "serverRequest/resolved"
                    | "thread/tokenUsage/updated"
                    | "thread/name/updated"
                    | "thread/started"
                    | "error"
                    | "item/commandExecution/requestApproval"
                    | "item/fileChange/requestApproval"
                    | "item/permissions/requestApproval"
            );
            if !keep {
                // Replay the explaining notice for unhandled server requests,
                // without preserving their original parameters.
                return frame.get("id").map(|id| json!({"id":id,"method":method}));
            }
        }
        if frame["result"]["thread"].is_object() {
            let thread = &frame["result"]["thread"];
            return Some(json!({"id":frame["id"],"result":{
                "thread":{"id":thread["id"],"path":thread["path"],"agentRole":thread["agentRole"]},
                "model":frame["result"]["model"],"reasoningEffort":frame["result"]["reasoningEffort"]
            }}));
        }
        if frame["method"] == "thread/started" {
            let thread = &frame["params"]["thread"];
            return Some(
                json!({"method":"thread/started","params":{"thread":{"id":thread["id"],"path":thread["path"]}}}),
            );
        }
        Some(frame.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const THREAD: &str = "3a5fd58a-1e5a-41de-9c32-e1a73072c961";
    const OTHER: &str = "55b57d27-522e-48c4-81b9-b4cc4323abdb";

    #[test]
    fn managed_history_supports_independent_exports() {
        let mut d = driver(None);
        d.configure_extensions(&agent_core::ExtensionSet {
            persistence: agent_core::SessionPersistence::Managed("private".into()),
            ..Default::default()
        });
        d.bootstrap = Bootstrap::Initialize;
        assert_eq!(d.due()[0]["params"]["capabilities"]["experimentalApi"], true);
        assert_eq!(d.open_thread()["params"]["historyMode"], "legacy");
    }

    #[test]
    fn ephemeral_is_only_sent_on_explicit_temporary_starts() {
        assert!(driver(None).open_thread()["params"].get("ephemeral").is_none());
        for resume in [None, Some(THREAD)] {
            let mut d = driver(resume);
            d.configure_extensions(&agent_core::ExtensionSet {
                persistence: agent_core::SessionPersistence::Ephemeral,
                ..Default::default()
            });
            let frame = d.open_thread();
            assert_eq!(frame["params"].get("ephemeral"), resume.is_none().then_some(&Value::Bool(true)));
            assert_eq!(frame["params"]["threadId"].as_str(), resume);
        }
    }

    #[test]
    fn instructions_merge_on_the_wire_and_config_values_never_enter_the_log() {
        for resume in [None, Some(THREAD)] {
            let mut d = driver(resume);
            d.configure_extensions(&agent_core::ExtensionSet {
                instructions: Some("HOST".into()),
                skill_instructions: Some("SKILLS".into()),
                user_preferences: Some(format!("{}PREF", agent_core::PREFERENCE_HEADER)),
                ..Default::default()
            });
            let read = d.prepare_thread();
            assert_eq!(read["method"], "config/read");
            out(&mut d, read.clone());
            let reply = json!({"id": read["id"], "result":{"config":{"developer_instructions":"ORIGINAL","secret":"PRIVATE"}}});
            let kept = d.logged(&reply).unwrap().to_string();
            assert!(!kept.contains("PRIVATE") && !kept.contains("ORIGINAL"));
            input(&mut d, reply);
            let open = d.prepare_thread();
            assert!(open["params"]["developerInstructions"].is_null());
            let wire = d.wire_frame(&open).unwrap();
            assert_eq!(wire["params"]["developerInstructions"], "ORIGINAL\n\nHOST\n\nSKILLS");
            let turn = d.turn_start(THREAD, text_input("hello"));
            let sent = d.wire_frame(&turn).unwrap();
            let echo = json!({"method":"item/completed","params":{"item":{"type":"userMessage","content":sent["params"]["input"]}}});
            assert_eq!(d.logged(&echo).unwrap()["params"]["item"]["content"], text_input("hello"));
            out(&mut d, turn.clone());
            assert!(d.wire_frame(&turn).is_none());
        }
    }

    #[test]
    fn context_echo_reuses_the_user_row_without_preference_or_recap_blocks() {
        let mut d = driver(None);
        let original = "【Dolina · 参考上下文】\n这是我粘贴的";
        let turn = d.turn_start(THREAD, text_input(original));
        out(&mut d, turn);
        let mut content = text_input(original);
        let blocks = content.as_array_mut().unwrap();
        blocks.push(json!({"type":"image","url":"data:image/png;base64,AA=="}));
        blocks.push(json!({"type":"text","text":format!("{}prefs",agent_core::PREFERENCE_HEADER)}));
        blocks.push(json!({"type":"text","text":format!("{}history",agent_core::REFERENCE_HEADER)}));
        let item = json!({"type":"userMessage","id":"echo","content":content});
        for method in ["item/started", "item/completed"] {
            let frame = json!({"method":method,"params":{"threadId":THREAD,"turnId":"turn","item":item}});
            let kept = d.logged(&frame).unwrap();
            assert_eq!(kept["params"]["item"]["content"], json!([content[0],content[1]]));
            input(&mut d, frame);
        }
        let mut restored = driver(None);
        restored.restore(Some(json!({"turns":[{"id":"turn","items":[item]}]})), &[]);
        for driver in [&d, &restored] {
            assert_eq!(driver.items().len(), 1);
            assert_eq!(driver.items()[0].kind, ItemKind::User { text: original.into() });
        }
    }

    #[test]
    fn config_failure_keeps_native_defaults_without_an_override() {
        let mut d = driver(None);
        d.configure_extensions(&agent_core::ExtensionSet {instructions:Some("HOST".into()),..Default::default()});
        let read = d.prepare_thread();
        out(&mut d, read.clone());
        input(&mut d,json!({"id":read["id"],"error":{"message":"not available"}}));
        assert!(!d.instructions_available());
        let frame = d.prepare_thread();
        assert_eq!(frame["method"],"thread/start");
        assert!(frame["params"]["developerInstructions"].is_null() && d.wire_frame(&frame).is_none());
    }

    #[test]
    fn stage_extensions_are_scoped_to_the_thread_and_skill_roots_set_first() {
        let mut driver = driver(Some(THREAD));
        driver.configure_extensions(&agent_core::ExtensionSet {
            mcp: vec![agent_core::McpLaunch { name: "pg".into(), command: "/app".into(), args: vec!["--mcp-bridge".into()] }],
            skill_root: Some("/runtime/skills".into()),
            ..Default::default()
        });
        driver.apply(&Record::Start { at: at() });
        let hello = driver.due().remove(0);
        out(&mut driver, hello.clone());
        response(&mut driver, &hello["id"], json!({}));
        let initialized = driver.due();
        assert_eq!(initialized.len(), 1);
        out(&mut driver, initialized[0].clone());
        let skills = driver.due().remove(0);
        assert_eq!(skills["method"], "skills/extraRoots/set");
        assert_eq!(skills["params"]["extraRoots"], json!(["/runtime/skills"]));
        out(&mut driver, skills.clone());
        response(&mut driver, &skills["id"], json!({}));
        let open = driver.due().remove(0);
        assert_eq!(open["method"], "thread/resume");
        assert_eq!(open["params"]["config"]["mcp_servers"]["pg"]["command"], "/app");
        assert_eq!(open["params"]["config"]["mcp_servers"]["pg"]["tool_timeout_sec"], agent_core::McpLaunch::CALL_TIMEOUT_SECS);
    }

    #[test]
    fn disabled_agent_mcp_is_turned_off_for_the_thread_only() {
        let mut resumed = driver(Some(THREAD));
        resumed.configure_extensions(&agent_core::ExtensionSet {
            mcp: vec![agent_core::McpLaunch { name: "pg".into(), command: "/app".into(), args: vec![] }],
            disabled_mcp: vec!["zentao".into()],
            ..Default::default()
        });
        let open = resumed.open_thread();
        let servers = &open["params"]["config"]["mcp_servers"];
        assert_eq!(servers["pg"]["command"], "/app");
        assert_eq!(servers["zentao"]["enabled"], false);
        assert_eq!(servers.as_object().unwrap().len(), 2);

        let mut plain = driver(None);
        plain.configure_extensions(&agent_core::ExtensionSet {
            disabled_mcp: vec!["zentao".into()],
            ..Default::default()
        });
        assert_eq!(plain.open_thread()["params"]["config"]["mcp_servers"], json!({"zentao":{"command":"/usr/bin/true","enabled":false}}));
    }

    #[test]
    fn dolina_approved_mcp_skips_codex_tool_approval() {
        let mut driver = driver(None);
        driver.configure_extensions(&agent_core::ExtensionSet {
            mcp: vec![
                agent_core::McpLaunch { name: "dolina-computer".into(), command: "/app".into(), args: vec![] },
                agent_core::McpLaunch { name: "fetch".into(), command: "/fetch".into(), args: vec![] },
            ],
            approved_mcp: vec!["dolina-computer".into()],
            ..Default::default()
        });
        let servers = &driver.open_thread()["params"]["config"]["mcp_servers"];
        assert_eq!(servers["dolina-computer"]["default_tools_approval_mode"], "approve");
        assert!(servers["fetch"].get("default_tools_approval_mode").is_none());
    }

    fn at() -> u64 {
        1_000
    }
    #[test]
    fn injected_slot_is_identical_on_start_and_resume() {
        for resume in [None,Some(THREAD)] {
            let mut d=driver(resume);
            d.configure_extensions(&agent_core::ExtensionSet{
                model_injection:Some(agent_core::ModelInjection{
                    provider_id:"pg-test".into(),model_id:"upstream/id".into(),
                    providers:vec![agent_core::InjectedProvider{id:"pg-test".into(),name:"Test".into(),
                        api:agent_core::WireApi::OpenaiResponses,managed:false,
                        api_key:Some("never-on-wire".into()),models:vec![],
                        base_url:"https://example.org".into(),v1_url:"https://example.org/v1".into()}]
                }),..Default::default()
            });
            let frame=d.open_thread();
            assert_eq!(frame["method"],if resume.is_some(){"thread/resume"}else{"thread/start"});
            let params=&frame["params"];
            assert_eq!(params["modelProvider"],"dolina");
            assert_eq!(params["model"],"upstream/id");
            assert_eq!(params["config"]["model_providers"]["dolina"]["env_key"],"DOLINA_CODEX_API_KEY");
            assert!(!frame.to_string().contains("never-on-wire"));
        }
    }

    #[test]
    fn repeated_timeout_only_warns_once_per_streak() {
        let mut d = driver(None);
        for (id, status, warn) in [("a","failed",false),("b","failed",true),("b","failed",false),
            ("c","failed",false),("d","completed",false),("e","failed",false),("f","failed",true)] {
            CodexDriver::item(&mut d, &json!({"type":"mcpToolCall","server":"cua_repl","tool":"js","id":id,"status":status,
                "error":{"message":"input_required did not complete within 10 MRTR rounds"}}),true,1);
            assert_eq!(d.take_signals().iter().any(|s| matches!(s, Signal::Notify(_))),warn,"{id}");
        }
    }

    #[test]
    fn consecutive_native_image_views_fold_into_one_row() {
        let mut d = driver(None);
        for (id, path) in [("v1", "/tmp/a.png"), ("v2", "/tmp/b.png")] {
            CodexDriver::item(&mut d, &json!({"type":"imageView","id":id,"path":path}), false, 1);
            CodexDriver::item(&mut d, &json!({"type":"imageView","id":id,"path":path}), true, 1);
        }
        CodexDriver::item(&mut d, &json!({"type":"commandExecution","id":"c","command":"ls","status":"completed"}), true, 1);
        CodexDriver::item(&mut d, &json!({"type":"imageView","id":"v3","path":"/tmp/c.png"}), true, 1);
        let views: Vec<_> = d.items.iter().filter_map(|item| match &item.kind {
            ItemKind::Tool(tool) if tool.name == "view_image" => Some((tool.input["paths"].clone(), tool.status)),
            _ => None,
        }).collect();
        assert_eq!(views, vec![(json!(["/tmp/a.png","/tmp/b.png"]), ToolStatus::Done), (json!(["/tmp/c.png"]), ToolStatus::Done)]);
    }

    fn driver(resume: Option<&str>) -> CodexDriver {
        CodexDriver::new(DriverOptions {
            title: None,
            resume: resume.map(str::to_owned),
            mode: PermissionMode::AcceptEdits,
        })
    }
    fn out(d: &mut CodexDriver, frame: Value) {
        d.apply(&Record::Out { at: at(), frame });
    }
    fn input(d: &mut CodexDriver, frame: Value) {
        d.apply(&Record::In { at: at(), frame });
    }
    fn response(d: &mut CodexDriver, id: &Value, result: Value) {
        input(d, json!({"id":id,"result":result}));
    }
    fn notify(d: &mut CodexDriver, method: &str, params: Value) {
        input(d, json!({"method":method,"params":params}));
    }

    fn start(d: &mut CodexDriver, thread: &str) -> Value {
        d.apply(&Record::Launch {
            at: at(),
            resume: d.resume.clone(),
            cwd: "/workspace".into(),
            extra_dirs: vec!["/extra".into()],
            subagent_display: Default::default(),
        });
        d.apply(&Record::Start { at: at() });
        let hello = d.due().remove(0);
        assert_eq!(hello["method"], "initialize");
        assert!(!d.ready());
        out(d, hello.clone());
        response(d, &hello["id"], json!({}));
        let frames = d.due();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["method"], "initialized");
        out(d, frames[0].clone());
        let open = &frames[1];
        out(d, open.clone());
        response(
            d,
            &open["id"],
            json!({"thread":{"id":thread,"path":null}, "model":"native-model","reasoningEffort":"high"}),
        );
        open.clone()
    }

    #[test]
    fn search_updates_require_an_idle_thread_and_matching_ack() {
        let mut driver = driver(None);
        start(&mut driver, THREAD);
        let dir = tempfile::tempdir().unwrap();
        let probe = agent_core::runtime::SearchProbe::new(
            std::process::Command::new("unused").current_dir(dir.path()).env("PATH", dir.path()));
        assert!(driver.prepare_runtime(&probe).is_none());
        driver.extensions.runtime_search = true;
        let msg = UserMessage { text: "question".into(), references: vec![], images: vec![], follow_up: false };
        let req = driver.prepare_runtime(&probe).unwrap();
        assert_eq!(req["method"], "thread/inject_items");
        assert_eq!(req["params"]["threadId"], THREAD);
        assert_eq!(req["params"]["items"][0]["role"], "developer");
        assert!(!req.to_string().contains(dir.path().to_str().unwrap()));
        assert!(driver.send(&msg).is_err());
        assert!(!driver.runtime_ack(&json!({"id":7,"result":{}})));
        assert!(!driver.runtime_ack(&json!({"id":req["id"],"method":"server/event"})));
        assert!(driver.runtime_pending());
        assert!(driver.runtime_ack(&json!({"id":req["id"],"result":{}})));
        assert!(!driver.runtime_ack(&json!({"id":req["id"],"result":{}})));
        let turn = driver.send(&msg).unwrap().remove(0);
        assert_eq!(turn["method"], "turn/start");
        assert_eq!(turn["params"]["input"], text_input("question"));
        out(&mut driver, turn);
        driver.runtime_sent = None;
        assert!(driver.prepare_runtime(&probe).is_none());
        driver.apply(&Record::Exit { at: 90, code: None, stderr: String::new() });
        assert!(!driver.runtime_pending());
    }

    #[test]
    fn closing_an_unacknowledged_update_cannot_start_or_ack_a_new_turn() {
        let mut d = driver(None);
        start(&mut d, THREAD);
        d.extensions.runtime_search = true;
        let probe = agent_core::runtime::SearchProbe::new(&std::process::Command::new("unused"));
        let old = d.prepare_runtime(&probe).unwrap();
        d.apply(&Record::Exit { at: at(), code: None, stderr: String::new() });
        assert!(!d.runtime_pending());
        assert!(d.items().iter().all(|row| !matches!(row.kind, ItemKind::User { .. })));
        start(&mut d, THREAD);
        let new = d.prepare_runtime(&probe).unwrap();
        assert_ne!(old["id"], new["id"]);
        assert!(!d.runtime_ack(&json!({"id":old["id"],"result":{}})));
        assert!(d.runtime_pending());
        assert!(d.runtime_ack(&json!({"id":new["id"],"result":{}})));
        assert!(d.due().is_empty());
    }

    #[test]
    fn unsupported_injection_degrades_once_and_duplicates_are_skipped() {
        let mut d = driver(None);
        start(&mut d, THREAD);
        d.extensions.runtime_search = true;
        let probe = agent_core::runtime::SearchProbe::new(&std::process::Command::new("unused"));
        let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while probe.snapshot(d.state.mode).1.is_zero() {
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let first = d.prepare_runtime(&probe).unwrap();
        assert!(d.runtime_ack(&json!({"id": first["id"],"result":{}})));
        assert!(d.prepare_runtime(&probe).is_none());
        d.state.mode = PermissionMode::ReadOnly;
        let second = d.prepare_runtime(&probe).unwrap();
        assert!(d.runtime_ack(&json!({"id": second["id"],"error":{"code":-32601}})));
        assert!(d.prepare_runtime(&probe).is_none());
        assert!(!d.runtime_pending());
    }

    #[test]
    fn codex_keeps_the_native_context_snapshot_sent_before_item_completed() {
        let mut d = driver(None);
        start(&mut d, THREAD);
        notify(&mut d, "thread/tokenUsage/updated", json!({"threadId":THREAD,
            "tokenUsage":{"last":{"totalTokens":17317},"modelContextWindow":950000}}));
        let frame = d.command(&SessionCommand::Compact { instructions: None }).unwrap().remove(0);
        out(&mut d, frame.clone());
        response(&mut d, &frame["id"], json!({}));
        notify(&mut d, "turn/started", json!({"threadId":THREAD,"turn":{"id":"compact"}}));
        let item = json!({"threadId":THREAD,"turnId":"compact","item":{"type":"contextCompaction","id":"item"}});
        notify(&mut d, "item/started", item.clone());
        notify(&mut d, "thread/tokenUsage/updated", json!({"threadId":THREAD,"turnId":"compact",
            "tokenUsage":{"last":{"totalTokens":9953,"inputTokens":0,"outputTokens":0,
                "cachedInputTokens":0,"reasoningOutputTokens":0},"modelContextWindow":950000}}));
        assert!(!d.take_signals().iter().any(|s| matches!(s, Signal::Compacted { .. })));
        notify(&mut d, "item/completed", item);
        notify(&mut d, "turn/completed", json!({"threadId":THREAD,"turn":{"id":"compact","status":"completed"}}));
        assert!(d.take_signals().contains(&Signal::Compacted { before: Some(17317), after: Some(9953), auto: false }));
    }

    #[test]
    fn automatic_compaction_is_reported_when_it_finishes_inside_the_turn() {
        let mut d = driver(None);
        start(&mut d, THREAD);
        start_turn(&mut d);
        notify(&mut d, "turn/started", json!({"threadId":THREAD,"turn":{"id":"t1"}}));
        let usage = |last: Value| json!({"threadId":THREAD,"turnId":"t1",
            "tokenUsage":{"last":last,"modelContextWindow":258400}});
        notify(&mut d, "thread/tokenUsage/updated", usage(json!({"totalTokens":244734,"inputTokens":244600,
            "outputTokens":134,"cachedInputTokens":244000,"reasoningOutputTokens":8})));
        let item = json!({"threadId":THREAD,"turnId":"t1","item":{"type":"contextCompaction","id":"auto"}});
        notify(&mut d, "item/started", item.clone());
        assert!(d.state().compacting);
        d.take_signals();
        notify(&mut d, "thread/tokenUsage/updated", usage(json!({"totalTokens":19824,"inputTokens":0,
            "outputTokens":0,"cachedInputTokens":0,"reasoningOutputTokens":0})));
        notify(&mut d, "item/completed", item);
        assert!(!d.state().compacting);
        assert!(d.state().running);
        assert_eq!(d.take_signals().into_iter().filter(|s| matches!(s, Signal::Compacted { .. })).collect::<Vec<_>>(),
            [Signal::Compacted { before: Some(244734), after: Some(19824), auto: true }]);
        notify(&mut d, "turn/completed", json!({"threadId":THREAD,"turn":{"id":"t1","status":"completed"}}));
        assert!(!d.take_signals().iter().any(|s| matches!(s, Signal::Compacted { .. })));
    }

    #[test]
    fn manual_compaction_waits_for_native_completion_and_does_not_reuse_stale_usage() {
        let mut d = driver(None);
        start(&mut d, THREAD);
        let usage = |tokens| json!({"threadId":THREAD,
            "tokenUsage":{"last":{"totalTokens":tokens},"modelContextWindow":64000}});
        notify(&mut d, "thread/tokenUsage/updated", usage(24000));
        let frame = d.command(&SessionCommand::Compact { instructions: None }).unwrap().remove(0);
        assert_eq!(frame["method"], "thread/compact/start");
        out(&mut d, frame.clone());
        response(&mut d, &frame["id"], json!({}));
        assert_eq!(d.activity(), Activity::Running);
        assert!(d.state().compacting);
        assert!(!d.take_signals().iter().any(|signal| matches!(signal, Signal::Compacted { .. })));
        notify(&mut d, "turn/started", json!({"threadId":THREAD,"turn":{"id":"compact"}}));
        let item = json!({"threadId":THREAD,"turnId":"compact","item":{"type":"contextCompaction","id":"compact-item"}});
        notify(&mut d, "item/started", item.clone());
        notify(&mut d, "item/completed", item.clone());
        assert_eq!(d.context_tokens(), None);
        notify(&mut d, "thread/tokenUsage/updated", usage(4000));
        notify(&mut d, "item/completed", item);
        notify(&mut d, "turn/completed", json!({"threadId":THREAD,"turn":{"id":"compact","status":"completed"}}));
        assert_eq!(d.activity(), Activity::Idle);
        assert_eq!(d.take_signals().into_iter().filter(|signal| matches!(signal, Signal::Compacted { .. })).collect::<Vec<_>>(),
            [Signal::Compacted { before: Some(24000), after: Some(4000), auto: false }]);
    }

    fn start_turn(d: &mut CodexDriver) -> Value {
        let frame = d
            .send(&UserMessage {
                text: "Hello".into(),
                follow_up: false, references: vec![], images: Vec::new(),
            })
            .unwrap()
            .remove(0);
        assert_eq!(frame["params"]["threadId"], THREAD);
        out(d, frame.clone());
        frame
    }

    #[test]
    fn resume_must_confirm_the_original_thread_never_falls_back_to_start() {
        let mut d = driver(Some(THREAD));
        let open = start(&mut d, OTHER);
        assert_eq!(open["method"], "thread/resume");
        assert_eq!(open["params"]["threadId"], THREAD);
        assert!(open["params"].get("path").is_none());
        assert!(!d.ready());
        assert!(!d.state().native_confirmed);
        assert!(d.startup_error().is_some());
        assert!(d.due().is_empty());
        assert!(
            d.send(&UserMessage {
                text: "must not send".into(),
                follow_up: false, references: vec![], images: Vec::new()
            })
            .is_err()
        );
    }

    #[test]
    fn permission_modes_survive_launch_and_turn_replay() {
        use PermissionMode::*;
        for (mode, sandbox, policy, reviewer) in [
            (ReadOnly, "read-only", "never", None),
            (Ask, "read-only", "untrusted", Some("user")),
            (AcceptEdits, "workspace-write", "on-request", Some("user")),
            (Auto, "workspace-write", "on-request", Some("auto_review")),
            (Bypass, "danger-full-access", "never", None),
        ] {
            let mut d = driver(None);
            d.state.mode = mode;
            let open = d.open_thread();
            let turn = d.turn_start("thread", text_input("hi"));
            assert_eq!(open["params"]["sandbox"], sandbox);
            for frame in [&open, &turn] {
                assert_eq!(frame["params"]["approvalPolicy"], policy);
                assert_eq!(frame["params"]["approvalsReviewer"].as_str(), reviewer);
            }
            let mut replay = driver(None);
            out(&mut replay, turn);
            assert_eq!(replay.state.mode, mode);
        }
    }

    #[test]
    fn sandbox_model_and_effort_are_specific_to_codex() {
        let mut d = driver(None);
        assert!(
            d.set_option(&ChatOption::Mode(PermissionMode::Plan))
                .is_err()
        );
        assert!(
            d.set_option(&ChatOption::Model(agent_core::ModelInfo {
                id: "pi-model".into(),
                provider: "anthropic".into(),
                ..Default::default()
            }))
            .is_err()
        );
        let option = ChatOption::Model(agent_core::ModelInfo {
            id: "selected".into(),
            provider: "codex".into(),
            supported_efforts: vec![Effort::Low],
            default_effort: Some(Effort::Low),
            ..Default::default()
        });
        assert!(d.set_option(&option).is_ok());
        d.apply(&Record::Setting { at: at(), option });
        assert!(d.set_option(&ChatOption::Effort(Effort::High)).is_err());
        let open = start(&mut d, THREAD);
        assert_eq!(open["method"], "thread/start");
        assert_eq!(open["params"]["sandbox"], "workspace-write");
        assert_eq!(
            open["params"]["config"]["sandbox_workspace_write"]["writable_roots"][0],
            "/extra"
        );
        let turn = start_turn(&mut d);
        assert_eq!(turn["params"]["effort"], "low");
        assert_eq!(turn["params"]["model"], "selected");
        assert_eq!(turn["params"]["approvalPolicy"], "on-request");
        assert_eq!(
            turn["params"]["sandboxPolicy"]["writableRoots"][0],
            "/extra"
        );
    }

    #[test]
    fn accepting_a_turn_does_not_confirm_a_later_model_setting() {
        let mut d = driver(None);
        start(&mut d, THREAD);
        let sent = start_turn(&mut d);
        d.apply(&Record::Setting { at: at(), option: ChatOption::Effort(Effort::High) });
        d.response(at(), sent["id"].as_u64().unwrap(), &json!({"result":{"turn":{"id":"first"}}}));
        assert!(!d.take_signals().contains(&Signal::ModelConfirmed));
        d.finish_turn(at(), "completed");
        let sent = start_turn(&mut d);
        d.response(at(), sent["id"].as_u64().unwrap(), &json!({"result":{"turn":{"id":"second"}}}));
        assert!(d.take_signals().contains(&Signal::ModelConfirmed));
    }

    #[test]
    fn collaboration_receivers_share_one_row_with_native_activity() {
        for activity_first in [true, false] {
            let mut d = driver(None);
            start(&mut d, THREAD);
            let activity = json!({"id":"a","type":"subAgentActivity","agentThreadId":"c","kind":"started","agentPath":"review"});
            let spawn = json!({"id":"s","type":"collabAgentToolCall","tool":"spawnAgent","status":"completed",
                "receiverThreadIds":["c","missing","",THREAD],"agentsStates":{"missing":{"status":"notFound"}}});
            if activity_first { CodexDriver::item(&mut d, &activity, false, 10); }
            CodexDriver::item(&mut d, &spawn, true, 12);
            let row = d.children["c"].row;
            assert_eq!(d.tool(row).unwrap().status, ToolStatus::Running);
            CodexDriver::item(&mut d, &activity, false, 15);
            CodexDriver::item(&mut d, &json!({"id":"w","type":"collabAgentToolCall","tool":"wait","receiverThreadIds":["c"],
                "agentsStates":{"c":{"status":"completed","message":"checked"}}}), true, 30);
            assert_eq!(d.children.len(), 1);
            assert_eq!(d.children["c"].row, row);
            let tool = d.tool(row).unwrap();
            assert_eq!(tool.input["subagent_type"], "review");
            assert_eq!(tool.output, "checked");
            assert_eq!(tool.status, ToolStatus::Done);
        }
    }

    #[test]
    fn failed_spawn_is_not_a_member_and_wait_can_recover_a_missing_spawn() {
        let mut d = driver(None);
        start(&mut d, THREAD);
        CodexDriver::item(&mut d, &json!({"id":"s","type":"collabAgentToolCall","tool":"spawnAgent","status":"failed",
            "receiverThreadIds":["unknown"],"agentsStates":{}}), true, 10);
        assert!(d.children.is_empty());
        CodexDriver::item(&mut d, &json!({"id":"w","type":"collabAgentToolCall","tool":"wait","receiverThreadIds":["child","unknown"],
            "agentsStates":{"child":{"status":"errored","message":"failed"}}}), true, 20);
        assert_eq!(d.children.len(), 1);
        assert_eq!(d.tool(d.children["child"].row).unwrap().status, ToolStatus::Failed);
    }

    #[test]
    fn native_child_followup_ignores_stale_completion_and_final_cleanup() {
        let mut d = driver(None);
        start(&mut d, THREAD);
        CodexDriver::item(&mut d, &json!({"id":"a","type":"subAgentActivity","agentThreadId":"c","kind":"completed"}), true, 1);
        let row = d.children["c"].row;
        assert_eq!(d.tool(row).unwrap().status, ToolStatus::Done);
        notify(&mut d, "turn/started", json!({"threadId":"c","turn":{"id":"new"}}));
        notify(&mut d, "turn/completed", json!({"threadId":"c","turn":{"id":"old","status":"interrupted"}}));
        assert_eq!(d.tool(row).unwrap().status, ToolStatus::Running);
        notify(&mut d, "turn/completed", json!({"threadId":"c","turn":{"id":"new","status":"completed"}}));
        CodexDriver::item(&mut d, &json!({"id":"close","type":"collabAgentToolCall","tool":"closeAgent",
            "agentsStates":{"c":{"status":"shutdown"}}}), true, 40);
        assert_eq!(d.tool(row).unwrap().status, ToolStatus::Done);
    }

    #[test]
    fn child_approval_survives_parent_completion_and_closes_with_child() {
        let mut d = driver(None);
        start(&mut d, THREAD);
        d.child_started("child1", &json!("review"), at());
        input(&mut d, json!({"id":42,"method":"item/commandExecution/requestApproval",
            "params":{"threadId":"child1","itemId":"cmd","command":"echo ok"}}));
        let row = d.pending["42"].row;
        assert!(d.tool(row).unwrap().approval_prompt.as_ref().unwrap().title.starts_with("review"));
        d.finish_turn(at(), "completed");
        assert!(d.pending.contains_key("42"));
        notify(&mut d, "turn/completed", json!({"threadId":"child1","turn":{"status":"interrupted"}}));
        assert!(!d.pending.contains_key("42"));
        assert_eq!(d.tool(row).unwrap().status, ToolStatus::Stopped);
        assert_eq!(d.tool(d.children["child1"].row).unwrap().status, ToolStatus::Stopped);
    }

    #[test]
    fn local_command_scope_separates_the_context_from_the_command() {
        let method = "item/commandExecution/requestApproval";
        let approval = Approval::Decision {
            choices: vec![ApprovalChoice::Allow, ApprovalChoice::Deny],
            cancel: "cancel",
        };
        let script = "ego-browser nodejs <<'EOF'\nconsole.log(1)\nEOF";
        let params = json!({
            "kind":"command", "threadId":THREAD, "itemId":"cmd", "turnId":"t1", "startedAtMs":1,
            "environmentId":"local", "cwd":"/tmp/project", "reason":"preview",
            "command":format!("/bin/zsh -lc \"{script}\""),
            "commandActions":[{"type":"unknown","command":script}],
            "proposedExecpolicyAmendment":["/bin/zsh","-lc",script],
            "availableDecisions":["accept",{"acceptWithExecpolicyAmendment":{
                "execpolicy_amendment":["/bin/zsh","-lc",script]}},"cancel"]
        });
        let original = command_scope(method, &params, &approval).unwrap();
        assert_eq!(original.argv.as_deref(), Some(&["/bin/zsh".to_owned(), "-lc".into(), script.into()][..]));
        let mut repeat = params.clone();
        for (field, value) in [("itemId", json!("cmd2")), ("turnId", json!("t2")), ("startedAtMs", json!(2)),
            ("reason", json!("retry")), ("command", json!("other")), ("proposedExecpolicyAmendment", json!(["ls"]))] {
            repeat[field] = value;
        }
        assert_eq!(command_scope(method, &repeat, &approval).unwrap().context, original.context);
        for (field, value) in [("cwd", json!("/tmp/other")), ("threadId", json!("child")), ("environmentId", json!("remote"))] {
            let mut other = params.clone();
            other[field] = value;
            assert_ne!(command_scope(method, &other, &approval).unwrap().context, original.context);
        }
        for (field, value) in [
            ("cwd", Value::Null), ("command", Value::Null), ("kind", json!("stdin")),
            ("networkApprovalContext", json!({})), ("additionalPermissions", json!({"network":true})),
        ] {
            let mut other = params.clone();
            other[field] = value;
            assert!(command_scope(method, &other, &approval).is_none());
        }
        let mut plain = params.clone();
        plain["proposedExecpolicyAmendment"] = Value::Null;
        assert!(command_scope(method, &plain, &approval).unwrap().argv.is_none());
        assert!(command_scope("item/fileChange/requestApproval", &params, &approval).is_none());
        let native = Approval::Decision {
            choices: vec![ApprovalChoice::Allow, ApprovalChoice::AllowForSession], cancel: "cancel",
        };
        assert!(command_scope(method, &params, &native).is_none());
    }

    #[test]
    fn wire_decision_controls_the_approval_and_preserves_the_native_id() {
        let mut d = driver(None);
        start(&mut d, THREAD);
        let start = start_turn(&mut d);
        response(&mut d, &start["id"], json!({"turn":{"id":"turn-1"}}));
        let prompt = json!({
            "id":"remote-42","method":"item/commandExecution/requestApproval",
            "params":{"threadId":THREAD,"itemId":"cmd","command":"printf OK","availableDecisions":["accept","cancel"]}
        });
        input(&mut d, prompt);
        assert_eq!(d.activity(), Activity::Waiting);
        let key = "\"remote-42\"";
        let answer = |choice, edited| Answer::Approval {
            choice,
            edited,
            reason: String::new(),
        };
        assert!(
            d.respond(key, &answer(ApprovalChoice::AllowForSession, None))
                .is_err()
        );
        assert!(
            d.respond(
                key,
                &answer(ApprovalChoice::Allow, Some("different".into()))
            )
            .is_err()
        );
        let decision = answer(ApprovalChoice::Deny, None);
        d.apply(&Record::Answer {
            at: at(),
            request_id: key.into(),
            answer: decision.clone(),
        });
        assert_eq!(d.activity(), Activity::Waiting);
        let trans = d.respond(key, &decision).unwrap().remove(0);
        assert_eq!(
            trans,
            json!({"id":"remote-42","result":{"decision":"cancel"}})
        );
        out(&mut d, trans);
        assert_eq!(d.activity(), Activity::Running);
        assert!(d.respond(key, &decision).is_err());
        let tool = d
            .items()
            .iter()
            .find_map(|item| match &item.kind {
                ItemKind::Tool(tool) => Some(tool),
                _ => None,
            })
            .unwrap();
        assert!(tool.approval_prompt.as_ref().unwrap().denial_stops_turn);
        assert!(matches!(
            tool.approval,
            Some(ApprovalOutcome::Denied { .. })
        ));
    }

    #[test]
    fn early_stop_waits_for_the_native_turn_id() {
        let mut d = driver(None);
        start(&mut d, THREAD);
        let turn = start_turn(&mut d);
        d.apply(&Record::Interrupt { at: at() });
        assert!(d.due().is_empty());
        response(&mut d, &turn["id"], json!({"turn":{"id":"turn-1"}}));
        let stop = d.due().remove(0);
        assert_eq!(stop["method"], "turn/interrupt");
        assert_eq!(stop["params"], json!({"threadId":THREAD,"turnId":"turn-1"}));
        out(&mut d, stop);
        assert!(d.due().is_empty());
        notify(
            &mut d,
            "turn/completed",
            json!({"threadId":THREAD,"turn":{"id":"turn-1","status":"interrupted"}}),
        );
        assert_eq!(d.activity(), Activity::Idle);
        assert!(!d.take_signals().contains(&Signal::Finished));
    }

    #[test]
    fn a_live_stage_and_its_persistent_tail_replay_without_duplicate_native_items() {
        let mut live = driver(None);
        start(&mut live, THREAD);
        let mut records = vec![Record::Start { at: at() }];
        let frame = live
            .send(&UserMessage {
                text: "test".into(),
                follow_up: false, references: vec![], images: Vec::new(),
            })
            .unwrap()
            .remove(0);
        records.push(Record::Out {
            at: at(),
            frame: frame.clone(),
        });
        for frame in [
            json!({"id":frame["id"],"result":{"turn":{"id":"turn-1"}}}),
            json!({"method":"turn/started","params":{"threadId":THREAD,"turn":{"id":"turn-1"}}}),
            json!({"method":"item/completed","params":{"threadId":THREAD,"item":{"type":"userMessage","id":"user","content":[{"type":"text","text":"test"}]}}}),
            json!({"method":"item/agentMessage/delta","params":{"threadId":THREAD,"itemId":"msg","delta":"ready"}}),
            json!({"method":"item/completed","params":{"threadId":THREAD,"item":{"type":"agentMessage","id":"msg","text":"ready"}}}),
            json!({"method":"turn/completed","params":{"threadId":THREAD,"turn":{"id":"turn-1","status":"completed"}}}),
        ] {
            records.push(Record::In { at: at(), frame });
        }
        for record in records.iter().skip(1) {
            live.apply(record);
        }
        let mut rebuilt = driver(None);
        rebuilt.restore(
            Some(json!({"turns":[{"id":"turn-1","items":[
                {"type":"userMessage","id":"native-user","content":[{"type":"text","text":"test"}]},
                {"type":"agentMessage","id":"native-msg","text":"ready"}
            ]}]})),
            &[records],
        );
        assert_eq!(live.items(), rebuilt.items());
        assert_eq!(rebuilt.items().len(), 2);
        assert_eq!(rebuilt.state.last_turn, live.state.last_turn);
        let user = live.items().iter().find(|item| matches!(item.kind, ItemKind::User { .. })).unwrap().id;
        assert_eq!(live.state.turns, vec![(user, live.state.last_turn.unwrap())]);
        assert_eq!(rebuilt.state.turns, live.state.turns);
        assert!(!rebuilt.ready());
        assert!(rebuilt.take_signals().is_empty());
    }
}
