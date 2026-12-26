use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Result, err, mcp_rules::Rule};
use crate::crew::development::scratch::MemberTest;

pub(super) mod questions;
pub(crate) use questions::Dialog;

const IO_TIMEOUT: Duration = Duration::from_secs(2);
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_MESSAGE: u64 = 1024 * 1024;
const MAX_REPLY: u64 = 4 * 1024 * 1024 + 1024;
static NEXT_PROMPT: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Prompt {
    pub id: u64,
    pub server: String,
    pub tool: String,
    pub preview: String,
    /// Only the local isolated runner can supply these, never an MCP caller.
    pub member_tests: Option<Vec<MemberTest>>,
    pub category: Option<super::mcp_rules::Category>,
    pub project_rule: Option<String>,
    /// Set when the agent wants to operate an app on this Mac; the answer
    /// covers the whole app, not this one call.
    pub app: Option<super::computer::App>,
    /// Name of the plugin that owns the service, for declared tools.
    pub source: Option<String>,
    /// Approval title the plugin declared.
    pub title: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Client {
    address: SocketAddr,
    ticket: String,
    #[serde(default)]
    pooled: bool,
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    ticket: String,
    action: Action,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Action {
    Epoch,
    AskUser { epoch: u64, args: Value },
    Checkpoint { epoch: u64, args: Value },
    Check {
        epoch: u64,
    },
    Tools {
        server: String,
    },
    Delivered {
        server: String,
        count: Option<usize>,
    },
    Call {
        epoch: u64,
        server: String,
        tool: String,
        args: Value,
        #[serde(default)]
        wait_mode: WaitMode,
    },
    Approve {
        epoch: u64,
        server: String,
        tool: String,
        args: Value,
    },
    App {
        epoch: u64,
        tool: String,
        app: super::computer::App,
        remembered: bool,
        /// The window the agent is about to read or act in, for the
        /// 「正在控制」 badge Dolina draws over it.
        #[serde(default)]
        window: Option<u64>,
    },
}

// Private bridge protocol. Legacy clients only receive the final frame.
#[derive(Default, Serialize, Deserialize)]
pub(super) enum WaitMode {
    #[default]
    Sync,
    Defer,
    AtCapacity,
}

#[derive(Serialize, Deserialize)]
struct Reply {
    epoch: Option<u64>,
    allowed: bool,
    result: Option<Result<Value>>,
    #[serde(default)]
    waiting: bool,
}

pub(super) enum ToolCall {
    Ready(Value),
    Waiting(BufReader<TcpStream>),
}

impl ToolCall {
    pub(super) fn finish(self) -> Result<Value> {
        match self {
            Self::Ready(value) => Ok(value),
            Self::Waiting(mut stream) => {
                let reply: Reply = parse_reader(&mut stream, MAX_REPLY)?;
                reply.result.ok_or("MCP 运行时未返回调用结果")?
            }
        }
    }
}

struct Request {
    prompt: Prompt,
    decided: Option<Decision>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Decision { Deny, Once, Session, Project }

/// How a write call to an MCP server got through, for the line in the transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome { Once, Session, Project, Auto, Denied }

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Event {
    pub source: Option<String>,
    pub server: String,
    pub tool: String,
    /// The project path a project approval covers.
    pub project: Option<String>,
    /// The app an app approval covers.
    pub app: Option<String>,
    pub outcome: Outcome,
}

#[derive(Default)]
struct Runtime {
    receipts: super::turn_receipt::Tracker,
    progress: super::work::Progress,
    work_enabled: bool,
    delegation_advice: bool,
    // Owned by this process's gate, never shared with another chat or saved.
    delivery: BTreeMap<String, Delivery>,
    closed: bool,
    sequence: u64,
    epoch: Option<u64>,
    allow_writes: bool,
    project_rules: bool,
    full_access: bool,
    source_conversation: Option<agent_core::ConversationId>,
    source_turn: Option<uuid::Uuid>,
    questions_enabled: bool,
    handled: BTreeMap<(String, String), BTreeSet<String>>,
    dialog: Option<Dialog>,
    pending: BTreeMap<u64, Request>,
    events: Vec<Event>,
    /// Apps the user allowed 「仅本次」 in this conversation.
    apps: BTreeSet<String>,
    session_rules: Vec<Rule>,
    /// The app the agent is operating in this turn.
    operating: Option<String>,
    /// The window of that app the agent last read or acted in.
    operating_window: Option<u64>,
    /// The user stopped computer control; no app is reached until the next turn.
    computer_stopped: bool,
}

pub(super) struct Shared {
    state: Mutex<Runtime>,
    wake: Condvar,
    clients: AtomicUsize,
}

pub(crate) struct Gate {
    shared: Arc<Shared>,
    client: Client,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Delivery {
    Listed(usize),
    Called,
    Failed,
}

pub(super) fn token() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(err)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn mask(value: &mut Value) {
    match value {
        Value::Object(items) => {
            for (key, value) in items {
                let key = key.to_ascii_lowercase();
                if [
                    "token",
                    "secret",
                    "password",
                    "passwd",
                    "api_key",
                    "apikey",
                    "authorization",
                    "cookie",
                    "credential",
                ]
                .iter()
                .any(|word| key.contains(word))
                {
                    *value = Value::String("•••".into());
                } else {
                    mask(value);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(mask),
        _ => {}
    }
}

/// Title and argument summary a plugin declared for one of its tools.
/// See docs/PLUGIN_HOST_INTERFACES.md §3.2.
fn declared_text(server: &str, tool: &str, args: &Value, category: &super::mcp_rules::Category) -> (Option<String>, Option<String>, Option<String>) {
    use crate::plugins::declarative::ApprovalTitle;
    let Ok(library) = super::Library::load(&super::root()) else { return (None, None, None) };
    let Some(plugin) = library.plugins.iter().find(|p| p.id == category.plugin) else { return (None, None, None) };
    let approval = plugin.declarations.tool(server, tool).and_then(|spec| spec.approval).unwrap_or_default();
    let destructive = category.kind == "destructive";
    let action = match approval.title {
        Some(ApprovalTitle::Plain(title)) => title,
        Some(ApprovalTitle::ByEffect { default, destructive: title }) => if destructive { title } else { default },
        None if category.kind == "external" => format!("访问 {}", category.environment.as_deref().unwrap_or("外部环境")),
        None => format!("执行 {tool}"),
    };
    let preview = approval.preview.and_then(|preview| render_preview(&preview, args, category.destination.as_deref()));
    (Some(plugin.name.clone()), Some(format!("允许 {} {action}？", plugin.name)), preview)
}

/// Renders each part whose placeholders all have values. Any argument the
/// template does not cover makes the host show the full masked arguments.
fn render_preview(preview: &crate::plugins::declarative::Preview, args: &Value, target: Option<&str>) -> Option<String> {
    let fields = args.as_object()?;
    let placeholders = |part: &str| -> Vec<String> {
        part.split('{').skip(1).filter_map(|rest| rest.split_once('}')).map(|(name, _)| name.to_owned()).collect()
    };
    let referenced: Vec<String> = preview.parts.iter().flat_map(|part| placeholders(part))
        .map(|name| name.split_once('=').map_or(name.clone(), |(path, _)| path.to_owned())).collect();
    for (key, value) in fields {
        if !preview.allow.contains(key) { return None; }
        if let Value::Object(inner) = value
            && !inner.keys().all(|field| referenced.contains(&format!("{key}.{field}")))
        {
            return None;
        }
    }
    let lookup = |path: &str| -> std::result::Result<Option<String>, ()> {
        let mut value = args;
        for key in path.split('.') {
            match value.get(key) { Some(next) => value = next, None => return Ok(None) }
        }
        let shown = |text: &str| preview.values.get(path).and_then(|map| map.get(text)).cloned().unwrap_or_else(|| text.to_owned());
        match value {
            Value::String(text) => Ok(Some(shown(text))),
            Value::Number(number) => Ok(Some(number.to_string())),
            Value::Array(items) => items.iter().map(|item| item.as_str().map(shown)).collect::<Option<Vec<_>>>()
                .map(|list| Some(list.join("、"))).ok_or(()),
            Value::Null => Ok(None),
            _ => Err(()),
        }
    };
    let mut rendered = Vec::new();
    'parts: for part in &preview.parts {
        // Parse only the template. Argument text can itself contain braces.
        let mut text = String::new();
        let mut rest = part.as_str();
        while let Some((prefix, tail)) = rest.split_once('{') {
            let (name, suffix) = tail.split_once('}')?;
            rest = suffix;
            text.push_str(prefix);
            let value = if name == "@target" {
                target.map(|base| base.trim_end_matches('/').to_owned())
            } else {
                let (path, default) = name.split_once('=').map_or((name, None), |(path, default)| (path, Some(default)));
                lookup(path).ok()?.or_else(|| default.map(str::to_owned))
            };
            let Some(value) = value else {
                // Do not silently drop a supplied revision, path, etc. when
                // a different field in this same part was omitted.
                if placeholders(part).iter().any(|name| {
                    let field = name.split(['.', '=']).next().unwrap_or_default();
                    fields.contains_key(field)
                }) {
                    return None;
                }
                continue 'parts;
            };
            text.push_str(&value);
        }
        text.push_str(rest);
        // A path after the reviewed address must stay on that host.
        if let Some((_, path)) = target.zip(part.split_once("{@target}")).and_then(|(base, _)| text.split_once(base.trim_end_matches('/')))
            && !path.is_empty() && (!path.starts_with('/') || path.starts_with("//"))
        {
            return None;
        }
        rendered.push(text);
    }
    (!rendered.is_empty()).then(|| rendered.join(" · "))
}

fn parse<T: serde::de::DeserializeOwned>(stream: &TcpStream, limit: u64) -> Result<T> {
    parse_reader(&mut BufReader::new(stream), limit)
}

fn parse_reader<T: serde::de::DeserializeOwned>(reader: &mut impl BufRead, limit: u64) -> Result<T> {
    let mut line = String::new();
    reader
        .take(limit + 1)
        .read_line(&mut line)
        .map_err(err)?;
    if line.is_empty() {
        return Err("审批通道在收到消息前关闭".into());
    }
    if line.len() as u64 > limit {
        return Err("审批消息太大".into());
    }
    serde_json::from_str(&line).map_err(err)
}

fn send(mut stream: &TcpStream, message: &impl Serialize) -> Result<()> {
    let mut frame = serde_json::to_vec(message).map_err(err)?;
    if frame.len() as u64 >= MAX_REPLY {
        return Err("MCP 运行时消息超过大小限制".into());
    }
    frame.push(b'\n');
    stream.write_all(&frame).map_err(err)
}

impl Gate {
    pub(crate) fn delivery(&self, server: &str) -> Option<Delivery> {
        self.shared.state.lock().ok()?.delivery.get(server).copied()
    }

    #[cfg(test)]
    pub(crate) fn listen() -> Result<Self> {
        Self::with_broker(None)
    }

    pub(super) fn with_broker(broker: Option<super::bridge::Broker>) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(err)?;
        listener.set_nonblocking(true).map_err(err)?;
        let client = Client {
            address: listener.local_addr().map_err(err)?,
            ticket: token()?,
            pooled: broker.is_some(),
        };
        let shared = Arc::new(Shared {
            state: Mutex::new(Runtime::default()),
            wake: Condvar::new(),
            clients: AtomicUsize::new(0),
        });
        let runtime = shared.clone();
        let ticket = client.ticket.clone();
        let broker = broker.map(Arc::new);
        std::thread::Builder::new()
            .name("dolina-mcp-approvals".into())
            .spawn(move || {
                while runtime.state.lock().is_ok_and(|state| !state.closed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if runtime.clients.fetch_add(1, Ordering::AcqRel) >= 16 {
                                runtime.clients.fetch_sub(1, Ordering::AcqRel);
                                continue;
                            }
                            let shared = runtime.clone();
                            let ticket = ticket.clone();
                            let broker = broker.clone();
                            let _ = std::thread::spawn(move || {
                                if handle(stream, &shared, &ticket, broker.as_deref()).is_err() {
                                    log::debug!("MCP approval channel rejected a request");
                                }
                                shared.clients.fetch_sub(1, Ordering::AcqRel);
                            });
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(20))
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(err)?;
        Ok(Self { shared, client })
    }

    #[cfg(test)]
    pub(super) fn reported(&self) -> bool {
        self.shared.state.lock().unwrap().progress.reported
    }

    pub(super) fn client(&self) -> Client {
        self.client.clone()
    }

    #[cfg(test)]
    pub(crate) fn begin(&self, allow_writes: bool) {
        self.begin_with_project_rules(allow_writes, false);
    }

    pub(crate) fn begin_with_project_rules(&self, allow_writes: bool, project_rules: bool) {
        self.begin_turn(allow_writes, project_rules, None, false);
    }

    pub(crate) fn begin_turn(
        &self,
        allow_writes: bool,
        project_rules: bool,
        source: Option<agent_core::ConversationId>,
        full_access: bool,
    ) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.sequence += 1;
            state.epoch = Some(state.sequence);
            state.progress = Default::default();
            if state.delegation_advice && allow_writes && source.is_some() {
                state.progress.advice = super::work::Advice::Ready;
            }
            state.source_conversation = source;
            state.source_turn = source.map(|_| uuid::Uuid::new_v4());
            state.receipts = Default::default();
            state.allow_writes = allow_writes;
            state.project_rules = allow_writes && project_rules;
            state.work_enabled = state.project_rules;
            // Full access follows the conversation mode. Saved project rules
            // stay limited to ordinary chats, but handoffs keep full access.
            state.full_access = allow_writes && source.is_some() && full_access;
            state.questions_enabled = false;
            state.handled.clear();
            state.dialog = None;
            state.pending.clear();
            state.events.clear();
            state.operating = None;
            state.operating_window = None;
            state.computer_stopped = false;
            self.shared.wake.notify_all();
        }
    }

    // Only activated after exposing the delegation tools on this launch.
    pub(super) fn enable_delegation_advice(&self) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.delegation_advice = true;
        }
    }

    pub(crate) fn member_started(&self) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.progress.advice = super::work::Advice::Off;
        }
    }

    // A handoff can use its own checkpoint without inheriting
    // the previous agent's project approvals or bypass mode.
    pub(crate) fn enable_work(&self) {
        if let Ok(mut state)=self.shared.state.lock() {
            state.work_enabled = state.epoch.is_some() && state.allow_writes && state.source_conversation.is_some();
        }
    }

    pub(crate) fn track_work(&self, dir: std::path::PathBuf, profile: &super::work_plan::Profile, restore: bool) -> Option<String> {
        let mut state = self.shared.state.lock().ok()?;
        if !state.work_enabled || state.epoch.is_none() { return None; }
        let session = state.source_conversation?.to_string();
        let plan = super::work_plan::Plan::load(&dir);
        let hint = plan.as_ref().map(|p| p.note(restore));
        state.progress.journal = Some(super::work_plan::Journal {
            dir, plan, profile:profile.clone(), session,
        });
        hint
    }

    // Mode changes apply to subsequent calls. Never answer an outstanding prompt.
    pub(crate) fn set_full_access(&self, enabled: bool) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.full_access = enabled && state.allow_writes
                && state.epoch.is_some() && state.source_conversation.is_some();
        }
    }

    // Only an explicit stop pauses the task. A normal turn end or an engine
    // handoff closes the gate without rewriting the journal.
    pub(crate) fn pause_work(&self) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.questions_enabled = false;
            state.work_enabled = false;
            state.dialog = None;
            self.shared.wake.notify_all();
            if let Some(journal) = &mut state.progress.journal
                && journal.pause().is_err() {
                log::warn!("could not persist task pause");
            }
        }
    }

    pub(crate) fn stop(&self) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.epoch = None;
            state.source_turn = None;
            state.receipts = Default::default();
            state.progress = Default::default();
            state.questions_enabled = false;
            state.handled.clear();
            state.dialog = None;
            state.pending.clear();
            state.operating = None;
            state.operating_window = None;
            self.shared.wake.notify_all();
        }
    }

    pub(crate) fn set_review_route(&self, route: Option<String>) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.receipts.route = route;
        }
    }
    pub(crate) fn check_review_route(&self, route: Option<String>) {
        if let Ok(mut state) = self.shared.state.lock()
            && state.receipts.route != route
        {
            state.receipts.route = None;
        }
    }

    pub(crate) fn note_input(&self) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.receipts.intervened = true;
        }
    }

    pub(crate) fn take_receipts(&self) -> Option<super::turn_receipt::Tracker> {
        let mut state = self.shared.state.lock().ok()?;
        if state.receipts.is_empty() { return None; }
        Some(std::mem::take(&mut state.receipts))
    }

    /// The app the agent is operating right now, if any.
    pub(crate) fn operating(&self) -> Option<String> {
        self.shared.state.lock().ok()?.operating.clone()
    }

    /// The window of the operated app the agent last read or acted in.
    pub(crate) fn operating_window(&self) -> Option<u64> {
        let state = self.shared.state.lock().ok()?;
        state.operating.as_ref().and(state.operating_window)
    }

    /// Cuts the agent off every app at once: pending app questions are
    /// refused, 「仅本次」 answers are forgotten, and further calls fail
    /// until the next message.
    pub(crate) fn stop_computer(&self) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.computer_stopped = true;
            state.operating = None;
            state.operating_window = None;
            state.apps.clear();
            state.pending.retain(|_, item| item.prompt.app.is_none());
            self.shared.wake.notify_all();
        }
    }

    pub(crate) fn pending(&self) -> Option<Prompt> {
        self.shared
            .state
            .lock()
            .ok()?
            .pending
            .values()
            .find(|item| item.decided.is_none())
            .map(|item| item.prompt.clone())
    }

    #[cfg(test)]
    pub(super) fn clients_for_test(&self) -> usize {
        self.shared.clients.load(Ordering::Acquire)
    }

    /// Decisions made since the last call, oldest first.
    pub(crate) fn take_events(&self) -> Vec<Event> {
        self.shared.state.lock().map(|mut state| std::mem::take(&mut state.events)).unwrap_or_default()
    }

    /// Captures this turn only. Stopping the parent invalidates the request.
    pub(crate) fn member_permission(&self) -> Option<crate::crew::development::scratch::Permit> {
        let shared = self.shared.clone();
        let epoch = shared.state.lock().ok()?.epoch?;
        Some(Box::new(move |commands| {
            if commands.is_empty() { return false; }
            matches!(shared.ask_about(epoch, crate::crew::call::SERVER.into(), "子智能体独立测试".into(),
                Value::Null, None, None, None, Some(commands), None), Ok(Decision::Once))
        }))
    }

    /// Ask the way a bridge call would, from another thread; the handle yields the answer.
    #[cfg(test)]
    pub(crate) fn ask_for_test(&self, server: &str, tool: &str, project: Option<String>) -> std::thread::JoinHandle<Outcome> {
        let shared = self.shared.clone();
        let epoch = shared.state.lock().ok().and_then(|state| state.epoch).expect("begin the gate first");
        let (server, tool) = (server.to_owned(), tool.to_owned());
        std::thread::spawn(move || match shared.ask_about(epoch, server, tool, serde_json::json!({"text":"本次验收记录"}), project, None, None, None, None) {
            Ok(Decision::Once) => Outcome::Once,
            Ok(Decision::Project) => Outcome::Project,
            _ => Outcome::Denied,
        })
    }

    /// Ask about an app the way the computer bridge would.
    #[cfg(test)]
    pub(crate) fn ask_app_for_test(&self, app: super::computer::App, remembered: bool) -> std::thread::JoinHandle<Result<bool>> {
        let shared = self.shared.clone();
        let epoch = shared.state.lock().ok().and_then(|state| state.epoch).expect("begin the gate first");
        std::thread::spawn(move || shared.allow_app(epoch, "click".into(), app, remembered, None))
    }

    /// Record a project approval letting a call through, the way the bridge does.
    #[cfg(test)]
    pub(crate) fn note_auto_for_test(&self, server: &str, tool: &str, project: &str) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.events.push(Event { source: None, server: server.into(), tool: tool.into(), project: Some(project.into()), app: None, outcome: Outcome::Auto });
        }
    }

    pub(crate) fn decide(&self, id: u64, allow: bool) -> bool {
        self.set_decision(id, if allow { Decision::Once } else { Decision::Deny })
    }

    pub(crate) fn remember_session(&self,id:u64)->bool{self.set_decision(id,Decision::Session)}

    pub(crate) fn remember(&self, id: u64) -> bool {
        self.set_decision(id, Decision::Project)
    }

    fn set_decision(&self, id: u64, decision: Decision) -> bool {
        let Ok(mut state) = self.shared.state.lock() else {
            return false;
        };
        let Some(item) = state
            .pending
            .get_mut(&id)
            .filter(|item| item.decided.is_none())
        else {
            return false;
        };
        if decision == Decision::Project && item.prompt.project_rule.is_none() && item.prompt.app.is_none() {
            return false;
        }
        if decision==Decision::Session && (item.prompt.project_rule.is_none() || item.prompt.category.is_none()) {return false;}
        item.decided = Some(decision);
        self.shared.wake.notify_all();
        true
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        self.stop();
        if let Ok(mut state) = self.shared.state.lock() {
            state.closed = true;
        }
        self.shared.wake.notify_all();
    }
}

fn handle(
    stream: TcpStream,
    shared: &Shared,
    ticket: &str,
    broker: Option<&super::bridge::Broker>,
) -> Result<()> {
    stream.set_nonblocking(false).map_err(err)?;
    stream.set_read_timeout(Some(IO_TIMEOUT)).map_err(err)?;
    stream.set_write_timeout(Some(IO_TIMEOUT)).map_err(err)?;
    let envelope: Envelope = parse(&stream, MAX_MESSAGE)?;
    if envelope.ticket != ticket {
        return Err("审批票据无效".into());
    }
    let epoch = shared.state.lock().map_err(err)?.epoch;
    let mut result = None;
    let allowed = match envelope.action {
        Action::Epoch => epoch.is_some(),
        Action::AskUser { epoch, args } => {
            result = Some(shared.ask_user(epoch, &stream, args));
            true
        }
        Action::Checkpoint { epoch: expected, args } => {
            let mut state = shared.state.lock().map_err(err)?;
            result = Some(if state.epoch == Some(expected) && state.work_enabled && state.source_conversation.is_some() {
                let can_continue = state.dialog.is_none() && state.pending.is_empty();
                let assessed = state.progress.assess(args, can_continue);
                // Project fingerprinting and memory locking must not stall the
                // approval channel. Revalidate the turn inside the memory transaction.
                drop(state);
                assessed.map(|(mut reply, save)| {
                    if let Some(save) = save {
                        let status = save.remember(|| shared.state.lock().is_ok_and(|s|
                            s.epoch == Some(expected) && s.work_enabled
                        )).unwrap_or("未保存，请核查权限及脱敏要求");
                        reply["lesson"] = serde_json::json!(status);
                    }
                    reply
                })
            } else {
                Err("本轮无法使用任务检查".into())
            });
            true
        }
        Action::Check { epoch: expected } => epoch == Some(expected),
        Action::Approve {
            epoch: expected,
            server,
            tool,
            args,
        } => shared.ask(expected, server, tool, args, None, None, &stream)? == Decision::Once,
        Action::App {
            epoch: expected,
            tool,
            app,
            remembered,
            window,
        } => {
            let answer = shared.allow_app(expected, tool, app, remembered, window);
            let allowed = answer.is_ok();
            result = Some(answer.map(Value::Bool));
            allowed
        }
        Action::Delivered { server, count } => {
            let mut state = shared.state.lock().map_err(err)?;
            state.delivery.insert(server, count.map_or(Delivery::Failed, Delivery::Listed));
            true
        }
        Action::Tools { server } => {
            result = Some(
                broker
                    .ok_or("没有 MCP 运行时")?
                    .tools(&server)
                    .map(Value::Array),
            );
            true
        }
        Action::Call {
            epoch,
            server,
            tool,
            args,
            wait_mode,
        } => {
            result = Some(
                broker
                    .ok_or("没有 MCP 运行时")?
                    .call(shared, epoch, &server, &tool, &args, &stream, &|| match wait_mode {
                        WaitMode::Sync => Ok(()),
                        WaitMode::AtCapacity => Err("同时等待的任务过多，请先接收已有结果".into()),
                        WaitMode::Defer => send(&stream, &Reply {
                            epoch: Some(epoch), allowed: true, result: None, waiting: true,
                        }),
                    }),
            );
            if let Some(Ok(value)) = &mut result
                && let Ok(mut state) = shared.state.lock()
                && state.epoch == Some(epoch) && state.work_enabled && state.source_conversation.is_some()
            {
                state.progress.observe(&server, &tool, &args, value);
            }
            // A merged MCP exposes search, not the individual server's list.
            // Only a successful invocation confirms use of that service.
            if matches!(&result, Some(Ok(value)) if value["isError"] != true)
                && let Ok(mut state) = shared.state.lock()
            {
                state.delivery.insert(server, Delivery::Called);
            }
            true
        }
    };
    send(
        &stream,
        &Reply {
            epoch,
            allowed,
            result,
            waiting: false,
        },
    )
}

impl Shared {
    pub(super) fn delegation_advice(&self, epoch: u64, signal: &str) -> Option<&'static str> {
        let mut state = self.state.lock().ok()?;
        if state.epoch != Some(epoch) || !state.work_enabled || state.source_conversation.is_none()
            || state.dialog.is_some() || !state.pending.is_empty()
        {
            return None;
        }
        state.progress.advice.take(signal)
    }

    pub(super) fn track_receipt(&self, epoch: u64, plugin: &str, reads: bool, request: Value) {
        if let Ok(mut state) = self.state.lock()
            && state.epoch == Some(epoch)
            && let Some((owner, turn)) = state.source_conversation.zip(state.source_turn)
        {
            state.receipts.observe(plugin, owner, turn, reads, request);
        }
    }

    pub(super) fn source_turn(&self, epoch: u64) -> Option<(agent_core::ConversationId, uuid::Uuid)> {
        let state = self.state.lock().ok()?;
        state.source_conversation.zip(state.source_turn).filter(|_| state.epoch == Some(epoch))
    }

    pub(super) fn check(&self, epoch: u64) -> Result<()> {
        if self.state.lock().map_err(err)?.epoch != Some(epoch) {
            return Err("本轮已停止".into());
        }
        Ok(())
    }

    /// Whether the agent may operate `app` now; `Ok(true)` means the user
    /// just chose 「始终允许」 and the caller should remember it.
    pub(super) fn allow_app(&self, expected: u64, tool: String, app: super::computer::App, remembered: bool,
        window: Option<u64>) -> Result<bool> {
        {
            let mut state = self.state.lock().map_err(err)?;
            if state.epoch != Some(expected) {
                return Err("本轮已停止".into());
            }
            if state.computer_stopped {
                return Err("用户已停止电脑控制。不要继续操作应用，也不要换别的方式绕过；等用户下一条消息。".into());
            }
            if remembered || state.apps.contains(&app.bundle_id) {
                if state.operating.as_deref() != Some(app.name.as_str()) || window.is_some() {
                    state.operating_window = window;
                }
                state.operating = Some(app.name.clone());
                return Ok(false);
            }
        }
        let name = app.name.clone();
        let bundle = app.bundle_id.clone();
        let decision = self.ask_about(expected, super::computer::SERVER.into(), tool, Value::Null, None, Some(app), None, None, None)?;
        let mut state = self.state.lock().map_err(err)?;
        match decision {
            _ if state.computer_stopped || state.epoch != Some(expected) => Err("用户已停止电脑控制".into()),
            Decision::Session | Decision::Deny => Err(format!("用户没有允许操作「{name}」。不要再尝试操作它，也不要换别的方式绕过。")),
            Decision::Once => {
                state.apps.insert(bundle);
                state.operating = Some(name);
                state.operating_window = window;
                Ok(false)
            }
            Decision::Project => {
                state.operating = Some(name);
                state.operating_window = window;
                Ok(true)
            }
        }
    }

    pub(super) fn full_access(&self, epoch: u64) -> bool {
        self.state.lock().is_ok_and(|s| s.epoch == Some(epoch) && s.full_access)
    }

    pub(super) fn allows_project_rules(&self, epoch: u64) -> bool {
        self.state.lock().is_ok_and(|state| state.epoch == Some(epoch) && state.allow_writes && state.project_rules)
    }

    /// A project approval let a write call through without asking.
    pub(super) fn note_auto(&self, epoch: u64, rule: &Rule,tool:&str) {
        if let Ok(mut state) = self.state.lock()
            && state.epoch == Some(epoch)
            && state.events.len() < 64
        {
            state.events.push(Event {
                source: None,
                server: rule.server.clone(),
                tool: tool.into(),
                project: Some(rule.project.to_string_lossy().into_owned()),
                app: None,
                outcome: Outcome::Auto,
            });
        }
    }

    pub(super) fn session_rule(&self,epoch:u64,rule:&Rule)->bool{self.state.lock().is_ok_and(|s|s.epoch==Some(epoch)&&s.allow_writes&&s.project_rules&&s.session_rules.contains(rule))}
    pub(super) fn retain_rule(&self,epoch:u64,rule:&Rule)->Result<()>{let mut s=self.state.lock().map_err(err)?;if s.epoch!=Some(epoch)||!s.project_rules||rule.category.is_none(){return Err("会话已变化".into());}if !s.session_rules.contains(rule){if s.session_rules.len()>=128{return Err("会话授权过多".into());}s.session_rules.push(rule.clone());}Ok(())}
    pub(super) fn ask(
        &self,
        expected: u64,
        server: String,
        tool: String,
        args: Value,
        candidate: Option<&Rule>,
        category:Option<super::mcp_rules::Category>,
        caller: &TcpStream,
    ) -> Result<Decision> {
        caller.set_read_timeout(Some(Duration::from_millis(5))).map_err(err)?;
        self.ask_about(expected, server, tool, args, candidate.map(|candidate| candidate.project.to_string_lossy().into_owned()), None, category, None, Some(caller))
    }

    fn ask_about(
        &self,
        expected: u64,
        server: String,
        tool: String,
        mut args: Value,
        project: Option<String>,
        app: Option<super::computer::App>,
        category:Option<super::mcp_rules::Category>,
        member_tests: Option<Vec<MemberTest>>,
        caller: Option<&TcpStream>,
    ) -> Result<Decision> {
        let mut state = self.state.lock().map_err(err)?;
        if state.epoch != Some(expected) || !state.allow_writes || state.pending.len() >= 8 {
            return Ok(Decision::Deny);
        }
        let project_rule = project.filter(|_| state.project_rules);
        mask(&mut args);
        let (source, title, summary) = category.as_ref().map(|c| declared_text(&server, &tool, &args, c)).unwrap_or_default();
        let detail = if let Some(summary) = summary {
            summary
        } else if args.is_null() { String::new() } else { serde_json::to_string_pretty(&args).map_err(err)? };
        let (title, preview) = if let Some(tests) = &member_tests {
            let lines = tests.iter().map(|test| format!("成员 {} · {}", test.member, test.label)).collect::<Vec<_>>();
            (Some("允许子智能体在隔离目录里运行测试？".into()), lines.join("\n"))
        } else {
            (title, detail.chars().take(3500).collect())
        };
        let id = NEXT_PROMPT.fetch_add(1, Ordering::Relaxed);
        state.receipts.intervened = true;
        state.pending.insert(
            id,
            Request {
                prompt: Prompt {
                    id,
                    server,
                    tool,
                    preview,
                    member_tests,
                    project_rule,
                    category,
                    app,
                    source,
                    title,
                },
                decided: None,
            },
        );
        let until = Instant::now() + APPROVAL_TIMEOUT;
        // An MCP request owns one connection. A caller can exit while its
        // turn stays alive, so epoch checks alone cannot retire its prompt.
        // Recheck after a decision too, before recording or using any grant.
        let connected = loop {
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining.is_zero() || state.epoch != Some(expected) || !state.pending.contains_key(&id) {
                break false;
            }
            let decided = state.pending[&id].decided.is_some();
            let interval = if let Some(stream) = caller {
                drop(state);
                let alive = matches!(stream.peek(&mut [0]), Err(e) if matches!(
                    e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ));
                state = self.state.lock().map_err(err)?;
                if !alive { break false; }
                remaining.min(Duration::from_millis(250))
            } else {
                remaining
            };
            if decided { break true; }
            // A decision may have arrived while the lock was released.
            state = self.wake.wait_timeout_while(state, interval, |state| {
                state.epoch == Some(expected) && state.pending.get(&id).is_some_and(|r| r.decided.is_none())
            }).map_err(err)?.0;
        };
        let request = state.pending.remove(&id);
        let decision = request.as_ref().and_then(|item| item.decided);
        let current = connected && state.epoch == Some(expected) && Instant::now() < until;
        if let (true, Some(decision), Some(request)) = (current, decision, request)
            && request.prompt.member_tests.is_none()
            && state.events.len() < 64
        {
            state.events.push(Event {
                source: request.prompt.source,
                server: request.prompt.server,
                tool: request.prompt.tool,
                project: request.prompt.project_rule,
                app: request.prompt.app.map(|app| app.name),
                outcome: match decision {
                    Decision::Deny => Outcome::Denied,
                    Decision::Once => Outcome::Once,
                    Decision::Project => Outcome::Project,
                    Decision::Session => Outcome::Session,
                },
            });
        }
        Ok(if current { decision.unwrap_or(Decision::Deny) } else { Decision::Deny })
    }
}

impl Client {
    fn request(&self, action: Action, timeout: Duration) -> Result<Reply> {
        parse(&self.open_request(action, timeout)?, MAX_REPLY)
    }

    fn open_request(&self, action: Action, timeout: Duration) -> Result<TcpStream> {
        if !self.address.ip().is_loopback() {
            return Err("审批监听地址必须位于本机".into());
        }
        let stream = TcpStream::connect_timeout(&self.address, IO_TIMEOUT).map_err(err)?;
        stream.set_write_timeout(Some(IO_TIMEOUT)).map_err(err)?;
        stream.set_read_timeout(Some(timeout)).map_err(err)?;
        send(
            &stream,
            &Envelope {
                ticket: self.ticket.clone(),
                action,
            },
        )?;
        Ok(stream)
    }

    pub(super) fn pooled(&self) -> bool {
        self.pooled
    }

    pub(super) fn delivered(&self, server: &str, count: Option<usize>) {
        let _ = self.request(Action::Delivered { server:server.into(), count }, IO_TIMEOUT);
    }

    pub(super) fn tools(&self, server: &str) -> Result<Vec<Value>> {
        let reply = self.request(
            Action::Tools {
                server: server.into(),
            },
            Duration::from_secs(110),
        )?;
        match reply.result.ok_or("MCP 运行时未返回工具列表")?? {
            Value::Array(tools) => Ok(tools),
            _ => Err("MCP 运行时返回的工具列表无效".into()),
        }
    }

    pub(super) fn call(&self, server: &str, tool: &str, args: &Value) -> Result<Value> {
        self.start_call(server, tool, args, WaitMode::Sync)?.finish()
    }

    pub(super) fn start_call(
        &self, server: &str, tool: &str, args: &Value, wait_mode: WaitMode,
    ) -> Result<ToolCall> {
        let stream = self.open_request(
            Action::Call {
                epoch: self.epoch()?,
                server: server.into(),
                tool: tool.into(),
                args: args.clone(),
                wait_mode,
            },
            APPROVAL_TIMEOUT + Duration::from_secs(240),
        )?;
        // Preserve buffered bytes if the acknowledgement and final result arrive together.
        let mut reader = BufReader::new(stream);
        let reply: Reply = parse_reader(&mut reader, MAX_REPLY)?;
        if reply.waiting {
            return Ok(ToolCall::Waiting(reader));
        }
        reply.result.ok_or("MCP 运行时未返回调用结果")?.map(ToolCall::Ready)
    }

    pub(super) fn checkpoint(&self, args: &Value) -> Result<Value> {
        self.request(Action::Checkpoint {
            epoch: self.epoch()?,
            args: args.clone(),
        }, IO_TIMEOUT)?.result.ok_or("未返回任务检查结果")?
    }

    pub(super) fn epoch(&self) -> Result<u64> {
        self.request(Action::Epoch, IO_TIMEOUT)?
            .epoch
            .ok_or_else(|| "本轮尚未开始或已停止".into())
    }

    pub(super) fn check(&self, epoch: u64) -> Result<()> {
        if !self.request(Action::Check { epoch }, IO_TIMEOUT)?.allowed {
            return Err("本轮已停止".into());
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn pending_call_for_test(&self, server: &str, tool: &str, args: Value) -> Result<TcpStream> {
        self.open_request(Action::Call {
            epoch: self.epoch()?,
            server: server.into(),
            tool: tool.into(),
            args,
            wait_mode: WaitMode::Sync,
        }, IO_TIMEOUT)
    }

    #[cfg(test)]
    pub(super) fn approve(&self, epoch: u64, server: &str, tool: &str, args: &Value) -> Result<()> {
        let action = Action::Approve {
            epoch,
            server: server.into(),
            tool: tool.into(),
            args: args.clone(),
        };
        if !self.request(action, APPROVAL_TIMEOUT + IO_TIMEOUT)?.allowed {
            return Err("写操作没有获得批准，或本轮已停止".into());
        }
        Ok(())
    }

    /// Asks Dolina whether the agent may operate `app`; `Ok(true)` means
    /// the user chose 「始终允许」 just now.
    pub(super) fn allow_app(&self, epoch: u64, tool: &str, app: &super::computer::App, remembered: bool,
        window: Option<u64>) -> Result<bool> {
        let action = Action::App { epoch, tool: tool.into(), app: app.clone(), remembered, window };
        match self.request(action, APPROVAL_TIMEOUT + IO_TIMEOUT)?.result {
            Some(Ok(Value::Bool(always))) => Ok(always),
            Some(Err(message)) => Err(message),
            _ => Err("电脑控制没有获得允许".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn source_turn_is_bound_to_the_active_epoch() {
        let gate = Gate::listen().unwrap();
        let client = gate.client();
        let source = agent_core::ConversationId::new_v4();
        gate.begin_turn(false, false, Some(source), false);
        let first = client.epoch().unwrap();
        let (conversation, turn) = gate.shared.source_turn(first).unwrap();
        assert_eq!(conversation, source);
        assert_eq!(turn.get_version_num(), 4);
        assert_eq!(gate.shared.source_turn(first), Some((source, turn)));
        assert!(!gate.shared.full_access(first));

        gate.begin_turn(true, true, Some(source), true);
        let second = client.epoch().unwrap();
        assert_eq!(gate.shared.source_turn(first), None);
        let (conversation, next) = gate.shared.source_turn(second).unwrap();
        assert_eq!(conversation, source);
        assert_ne!(turn, next);
        gate.stop();
        assert_eq!(gate.shared.source_turn(second), None);
        gate.begin(true);
        assert_eq!(gate.shared.source_turn(client.epoch().unwrap()), None);
    }

    #[test]
    fn delivery_is_scoped_to_one_agent_process_and_tracks_reloads() {
        let first = Gate::listen().unwrap();
        let other = Gate::listen().unwrap();
        let client = first.client();
        assert!(client.tools("db").is_err());
        assert_eq!(first.delivery("db"), None);
        client.delivered("db", Some(3));
        assert_eq!(first.delivery("db"), Some(Delivery::Listed(3)));
        assert_eq!(other.delivery("db"), None);
        assert_eq!(first.delivery("docs"), None);
        first.begin(false);
        first.stop();
        assert_eq!(first.delivery("db"), Some(Delivery::Listed(3)));
        client.delivered("db", Some(0));
        assert_eq!(first.delivery("db"), Some(Delivery::Listed(0)));
        client.delivered("db", None);
        assert_eq!(first.delivery("db"), Some(Delivery::Failed));
        drop(first);
        assert_eq!(Gate::listen().unwrap().delivery("db"), None);
    }

    #[test]
    fn declared_preview_keeps_known_arguments_and_falls_back_for_unknown_fields() {
        use crate::plugins::declarative::Preview;
        let preview: Preview = serde_json::from_value(json!({
            "allow": ["projects","select","environment","repeat","retries","requestId","source"],
            "parts": ["{projects}", "筛选 {select.grep}", "环境 {environment}", "源码 {source.app} · {source.revision}",
                      "重复 {repeat} 次", "重试 {retries} 次"],
            "values": {"projects": {"ios": "iOS", "android": "Android", "api": "接口"}}})).unwrap();
        let mut args = json!({"projects":["ios","android"],"select":{"grep":"券"},
            "repeat":3,"retries":1,"environment":"offline","requestId":"replay"});
        assert_eq!(render_preview(&preview, &args, None).as_deref(),
            Some("iOS、Android · 筛选 券 · 环境 offline · 重复 3 次 · 重试 1 次"));
        args["source"] = json!({"revision":"HEAD"});
        assert_eq!(render_preview(&preview, &args, None), None);
        args["source"] = json!({"app":"{source.revision}","revision":"v1"});
        assert!(render_preview(&preview, &args, None).unwrap().contains("源码 {source.revision} · v1"));
        args["select"]["extra"] = json!("future option");
        assert_eq!(render_preview(&preview, &args, None), None);
        let http: Preview = serde_json::from_value(json!({"allow":["environment","method","path"],
            "parts":["{method=GET} {@target}{path}"]})).unwrap();
        let call = json!({"environment":"local","path":"/api/orders"});
        assert_eq!(render_preview(&http, &call, Some("http://127.0.0.1:8080/")).as_deref(), Some("GET http://127.0.0.1:8080/api/orders"));
        let mut extra = json!({"environment":"local", "path":"/orders", "token":"private"});
        mask(&mut extra);
        assert_eq!(extra["token"], "•••");
        assert_eq!(render_preview(&http, &extra, Some("https://example.test/")), None);
        assert_eq!(render_preview(&http, &json!({"path":"//evil.example"}), Some("http://127.0.0.1:8080/")), None);
    }

    fn wait_prompt(gate: &Gate) -> Prompt {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if let Some(prompt) = gate.pending() {
                return prompt;
            }
            assert!(Instant::now() < deadline, "app question never shown");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn app_questions_cover_once_always_remembered_and_stop() {
        let gate = Gate::listen().unwrap();
        let calculator = crate::extensions::computer::App {
            bundle_id: "com.apple.calculator".into(),
            name: "计算器".into(),
            path: None,
        };
        gate.begin(true);
        let asked = gate.ask_app_for_test(calculator.clone(), false);
        let prompt = wait_prompt(&gate);
        assert_eq!(prompt.app.as_ref().map(|app| app.name.as_str()), Some("计算器"));
        assert!(prompt.preview.is_empty());
        assert!(gate.decide(prompt.id, true));
        assert_eq!(asked.join().unwrap(), Ok(false));
        assert_eq!(gate.operating().as_deref(), Some("计算器"));
        assert_eq!(gate.take_events()[0].app.as_deref(), Some("计算器"));

        gate.begin(true);
        assert_eq!(gate.ask_app_for_test(calculator.clone(), false).join().unwrap(), Ok(false), "仅本次 lasts for the conversation");
        assert!(gate.pending().is_none());

        gate.stop_computer();
        assert!(gate.ask_app_for_test(calculator.clone(), true).join().unwrap().is_err(), "stop beats a remembered app");
        assert_eq!(gate.operating(), None);

        gate.begin(true);
        let asked = gate.ask_app_for_test(calculator.clone(), false);
        let prompt = wait_prompt(&gate);
        gate.stop_computer();
        assert!(asked.join().unwrap().is_err(), "stopping refuses the open question");
        assert!(!gate.remember(prompt.id));

        gate.begin(true);
        let asked = gate.ask_app_for_test(calculator.clone(), false);
        assert!(gate.remember(wait_prompt(&gate).id));
        assert_eq!(asked.join().unwrap(), Ok(true), "始终允许 tells the bridge to save it");
        assert_eq!(gate.ask_app_for_test(calculator.clone(), true).join().unwrap(), Ok(false));

        let asked = gate.ask_app_for_test(crate::extensions::computer::App { bundle_id: "com.apple.TextEdit".into(), name: "文本编辑".into(), path: None }, false);
        assert!(gate.decide(wait_prompt(&gate).id, false));
        assert!(asked.join().unwrap().is_err());
    }

    #[test]
    fn disconnected_approval_and_late_replies_do_not_cross_turns() {
        let gate = Gate::listen().unwrap();
        let client = gate.client();
        let source = agent_core::ConversationId::new_v4();
        gate.begin_turn(true, true, Some(source), false);
        let epoch = client.epoch().unwrap();
        let open = || {
            client.open_request(Action::Approve {
                epoch,
                server: "fixture".into(),
                tool: "save".into(),
                args: json!({}),
            }, IO_TIMEOUT).unwrap()
        };
        let abandoned = open();
        let prompt = wait_prompt(&gate);
        drop(abandoned);
        let deadline = Instant::now() + Duration::from_secs(3);
        while gate.pending().is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!gate.decide(prompt.id, true), "disconnected approval must expire");
        assert!(gate.pending().is_none() && gate.take_events().is_empty());
        assert!(client.check(epoch).is_ok(), "disconnect must not stop unrelated work");

        let stopped = open();
        let other = wait_prompt(&gate);
        gate.stop();
        gate.begin_turn(true, true, Some(source), false);
        assert!(!gate.decide(other.id, true));
        assert!(!parse::<Reply>(&stopped, MAX_REPLY).unwrap().allowed);
        assert!(client.check(epoch).is_err());
        assert!(gate.pending().is_none() && gate.take_events().is_empty());
    }

    #[test]
    fn approval_is_explicit_redacted_and_invalid_after_stop() {
        let gate = Gate::listen().unwrap();
        let client = gate.client();
        assert!(client.epoch().is_err());
        gate.begin(true);
        let epoch = client.epoch().unwrap();
        let next = client.clone();
        let caller = std::thread::spawn(move || {
            next.approve(
                epoch,
                "sample",
                "save",
                &json!({"api_key":"hidden","text":"memo"}),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(8);
        let prompt = loop {
            if let Some(prompt) = gate.pending() {
                break prompt;
            }
            if caller.is_finished() {
                panic!(
                    "approval request finished before display: {:?}",
                    caller.join()
                );
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(prompt.preview.contains("memo") && !prompt.preview.contains("hidden"));
        assert!(gate.decide(prompt.id, true));
        assert!(caller.join().unwrap().is_ok());
        assert!(!gate.decide(prompt.id, true));
        gate.stop();
        assert!(client.check(epoch).is_err());
        gate.begin(false);
        assert!(
            client
                .approve(client.epoch().unwrap(), "sample", "save", &json!({}))
                .is_err()
        );
    }
}
