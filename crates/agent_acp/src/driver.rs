//! The ACP driver: one state machine for every agent that speaks ACP. It does
//! no I/O; a live stage and one rebuilt from its log end up the same.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use agent_core::{
    Activity, AgentCommand, Answer, ApprovalChoice, ApprovalOutcome, ApprovalPrompt, ChatDriver, ChatItem, ChatOption,
    ChatState, DriverOptions, Effort, FileDiff, ItemChange, ItemKind, Level, LiveTurn, ModelInfo,
    PermissionMode, Record, Rejection, ReplyUsage, SessionCommand, Signal, Stats, Todo, TodoStatus, Tool, ToolKind,
    TokenTotals, ToolLocation, ToolStatus, UserMessage,
};
use serde_json::{Value, json};

use crate::dialect::AcpDialect;

/// The only ACP version Dolina speaks.
pub const PROTOCOL_VERSION: u64 = 1;
/// Marks the content block that lists the other directories, so the chat shows only what the user wrote.
const NOTE_META: &str = "dolina/note";

pub(crate) fn request(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

fn reply(id: &Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

/// Files and terminals stay with the agent: Dolina declares neither.
pub(crate) fn initialize(id: u64) -> Value {
    request(
        id,
        "initialize",
        json!({
            "protocolVersion":PROTOCOL_VERSION,
            "clientInfo":{"name":"dolina","title":"Dolina","version":env!("CARGO_PKG_VERSION")},
            "clientCapabilities":{"fs":{"readTextFile":false,"writeTextFile":false},"terminal":false}
        }),
    )
}

pub(crate) fn effort(value: &str) -> Option<Effort> {
    Effort::ALL.into_iter().find(|level| level.as_str() == value && *level != Effort::Off)
}

/// A `file://` URI for an absolute path.
fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for byte in path.to_string_lossy().bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

/// One entry of the session's `configOptions`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ConfigOption {
    pub id: String,
    pub category: String,
    pub current: String,
    /// (value, name)
    pub options: Vec<(String, String)>,
}

pub(crate) fn config_options(value: &Value) -> Option<Vec<ConfigOption>> {
    let entries = value.as_array()?;
    Some(
        entries
            .iter()
            .filter_map(|entry| {
                let mut options = Vec::new();
                for option in entry["options"].as_array().into_iter().flatten() {
                    // Options may come grouped.
                    let members = option["options"].as_array().map_or_else(|| vec![option], |group| group.iter().collect());
                    for member in members {
                        if let Some(value) = member["value"].as_str() {
                            options.push((value.to_owned(), member["name"].as_str().unwrap_or(value).to_owned()));
                        }
                    }
                }
                Some(ConfigOption {
                    id: entry["id"].as_str()?.to_owned(),
                    category: entry["category"].as_str().unwrap_or_default().to_owned(),
                    current: entry["currentValue"].as_str().unwrap_or_default().to_owned(),
                    options,
                })
            })
            .collect(),
    )
}

/// What a model is called without the provider its name starts with.
fn model_name(name: &str) -> String {
    name.rsplit_once(" / ").or_else(|| name.split_once('/')).map_or(name, |(_, model)| model).trim().to_owned()
}

pub(crate) fn model_info(dialect: &AcpDialect, value: &str, name: &str, efforts: Vec<Effort>, default: Option<Effort>) -> ModelInfo {
    ModelInfo {
        id: value.to_owned(),
        name: model_name(name),
        provider: dialect.id.to_owned(),
        reasoning: !efforts.is_empty(),
        supported_efforts: efforts,
        default_effort: default,
        ..Default::default()
    }
}

fn tool_kind(kind: &str) -> ToolKind {
    match kind {
        "read" => ToolKind::Read,
        "edit" => ToolKind::Edit,
        "delete" => ToolKind::Delete,
        "move" => ToolKind::Move,
        "search" => ToolKind::Search,
        "execute" => ToolKind::Execute,
        "think" => ToolKind::Think,
        "fetch" => ToolKind::Fetch,
        _ => ToolKind::Other,
    }
}

/// Image bytes stay out of logs.
fn strip_images(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("image") && map.contains_key("data") {
                map.insert("data".into(), Value::String(String::new()));
            }
            for child in map.values_mut() {
                strip_images(child);
            }
        }
        Value::Array(values) => values.iter_mut().for_each(strip_images),
        _ => {}
    }
}

/// Updates that make up the conversation. Restoring replays them before the session is set up.
const HISTORY: [&str; 8] = [
    "user_message_chunk",
    "agent_message_chunk",
    "agent_thought_chunk",
    "tool_call",
    "tool_call_update",
    "plan",
    "session_info_update",
    "usage_update",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Bootstrap {
    Offline,
    Initialize,
    Authenticate,
    Open,
    Waiting,
    Ready,
    Failed,
}

/// A request Dolina sent and waits on.
#[derive(Clone, Debug)]
struct Call {
    method: String,
    /// For a config switch: which option.
    config: Option<String>,
    legacy_value: Option<String>,
    at: u64,
    session: Option<String>,
}

#[derive(Clone, Debug)]
struct Pending {
    id: Value,
    row: usize,
    /// (optionId, kind)
    options: Vec<(String, String)>,
}

/// What a tool call said of itself, kept to rebuild what the card shows as updates arrive.
#[derive(Clone, Debug, Default)]
struct RawTool {
    name: Option<String>,
    title: String,
    input: Value,
    first_seen: u64,
    native_role: Option<String>,
    background_child: Option<String>,
    background_started_at: Option<u64>,
    /// The calls an OpenCode code-mode `execute` script made, as OpenCode reports them.
    calls: Vec<Value>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ending {
    Completed,
    Stopped,
    Failed,
}

struct QueuedPrompt {
    id: u64,
    text: String,
    references: Vec<PathBuf>,
    images: Vec<agent_core::PromptImage>,
}

pub struct AcpDriver {
    dialect: &'static AcpDialect,
    state: ChatState,
    items: Vec<ChatItem>,
    changes: Vec<ItemChange>,
    signals: Vec<Signal>,
    rows: BTreeMap<String, usize>,
    raw: BTreeMap<String, RawTool>,
    background_subagents: BTreeMap<String, String>,
    calls: BTreeMap<u64, Call>,
    next: u64,
    bootstrap: Bootstrap,
    /// Rebuilding from the local log, which holds no replayed history: every update counts,
    /// even in a stage that began after the handshake was logged elsewhere.
    restoring: bool,
    /// The session's options are as Dolina wants them; set once after the session opens.
    configured: bool,
    startup_error: Option<String>,
    startup_needs_login: bool,
    stopped_plans: BTreeSet<u64>,
    cwd: PathBuf,
    extra_dirs: Vec<PathBuf>,
    extensions: agent_core::ExtensionSet,
    extensions_announced: bool,
    resume: Option<String>,
    session: Option<String>,
    can_load: bool,
    can_resume: bool,
    directories: bool,
    /// `session/resume` failed and `session/load` was tried instead.
    load_fallback: bool,
    config: Vec<ConfigOption>,
    /// Standard session modes, where the agent has no mode config option.
    session_mode: Option<String>,
    legacy_models: Option<ConfigOption>,
    want_model: Option<ModelInfo>,
    reassert_model: bool,
    want_effort: Option<Effort>,
    pending: BTreeMap<String, Pending>,
    /// Responses owed to the agent: refusals Dolina makes on the user's behalf.
    owed: BTreeMap<String, Value>,
    /// Why the user declined, by request.
    reasons: BTreeMap<String, String>,
    queue: Vec<QueuedPrompt>,
    next_queued_id: u64,
    turn: u64,
    /// The kind and row key of the last text chunk without a message id.
    last_chunk: Option<(&'static str, String)>,
    stop_requested: bool,
    cancel_sent: bool,
    unknown: BTreeSet<String>,
    dirs_announced: bool,
    turn_user: Option<(usize, String)>,
    detached: Option<u64>,
    manual_compact: Option<u64>,
    compaction_before: Option<u64>,
    compaction_id: Option<String>,
    last_compaction: Option<String>,
}

#[cfg(test)]
mod detached_tests {
    use super::*;

    #[test]
    fn compaction_requires_the_native_event_after_the_prompt_ack() {
        let mut driver = AcpDriver::new(&crate::OPENCODE_DIALECT, DriverOptions {
            title: None, resume: None, mode: PermissionMode::AcceptEdits,
        });
        driver.bootstrap = Bootstrap::Initialize;
        assert_eq!(driver.due()[0]["params"]["clientCapabilities"]["session"]["compaction"], json!({}));
        driver.bootstrap = Bootstrap::Ready;
        driver.configured = true;
        driver.session = Some("ses_test".into());
        driver.state.set_context_usage(Some(42000), Some(100000));
        let frame = driver.command(&SessionCommand::Compact { instructions: None }).unwrap().remove(0);
        let id = frame["id"].clone();
        driver.sent(1, &frame);
        driver.received(2, &json!({"id":id,"result":{"stopReason":"end_turn"}}));
        assert_eq!(driver.activity(), Activity::Running);
        assert!(driver.take_signals().is_empty());
        let completed = json!({"sessionId":"ses_test","update":{"sessionUpdate":"compaction_update",
            "status":"completed","compactionId":"comp_test"}});
        driver.update(&completed, 3);
        driver.update(&completed, 4);
        assert!(driver.state.context_after_compaction);
        assert_eq!(driver.state.context_tokens(), None);
        assert_eq!(driver.take_signals(), [
            Signal::Compacted { before: Some(42000), after: None, auto: false }, Signal::RefreshSessionUsage,
        ]);
        driver.update(&json!({"sessionId":"ses_test","update":{"sessionUpdate":"usage_update","used":12000,"size":100000}}), 5);
        assert_eq!(driver.state.context_tokens(), Some(12000));
        assert!(!driver.state.context_after_compaction);
        assert_eq!(driver.state.stats.unwrap().cost, None);
    }

    #[test]
    fn native_open_carries_stdio_mcp_without_environment_secrets() {
        let mut driver = AcpDriver::new(&crate::OPENCODE_DIALECT, DriverOptions {
            title: None, resume: None, mode: PermissionMode::AcceptEdits,
        });
        driver.configure_extensions(&agent_core::ExtensionSet {
            mcp: vec![agent_core::McpLaunch { name: "pg".into(), command: "/app".into(), args: vec!["--mcp-bridge".into()] }],
            ..Default::default()
        });
        driver.bootstrap = Bootstrap::Open;
        let open = driver.due().remove(0);
        assert_eq!(open["method"], "session/new");
        assert_eq!(open["params"]["mcpServers"], json!([{"name":"pg","command":"/app","args":["--mcp-bridge"],"env":[]}]));
    }

    #[test]
    fn gemini_mcp_calls_are_named_by_their_server() {
        let servers = ["dolina", "dolina_input", "dolina-knowledge"];
        let name = |id: &str| gemini_mcp_name(id, servers.iter().copied());
        assert_eq!(name("mcp_dolina-knowledge_knowledge_search__call_7f9e").as_deref(), Some("mcp__dolina-knowledge__knowledge_search"));
        assert_eq!(name("mcp_dolina_input_dolina_ask_user__call_1").as_deref(), Some("mcp__dolina_input__dolina_ask_user"));
        assert_eq!(name("mcp_dolina_tool_search__call_2").as_deref(), Some("mcp__dolina__tool_search"));
        assert_eq!(name("mcp_other_tool__call_3"), None);
        assert_eq!(name("read_file__call_4"), None);

        let mut driver = AcpDriver::new(&crate::GEMINI_DIALECT, DriverOptions {
            title: None, resume: None, mode: PermissionMode::Ask,
        });
        driver.configure_extensions(&agent_core::ExtensionSet {
            mcp: servers.iter().map(|name| agent_core::McpLaunch { name: (*name).into(), command: "/app".into(), args: vec![] }).collect(),
            ..Default::default()
        });
        driver.bootstrap = Bootstrap::Ready;
        let id = "mcp_dolina-knowledge_knowledge_search__call_7f9e";
        driver.apply(&Record::In { at: 10, frame: json!({"method":"session/update","params":{"sessionId":"ses","update":{
            "sessionUpdate":"tool_call","toolCallId":id,"status":"pending","title":"knowledge_search(query: 发布暗号)","kind":"other"}}}) });
        assert_eq!(driver.tool_at(&format!("tool:{id}")).unwrap().name, "mcp__dolina-knowledge__knowledge_search");
    }

    #[test]
    fn opencode_code_mode_shows_the_mcp_call_inside_execute() {
        let options = || DriverOptions { title: None, resume: None, mode: PermissionMode::AcceptEdits };
        let mut driver = AcpDriver::new(&crate::OPENCODE_DIALECT, options());
        driver.bootstrap = Bootstrap::Ready;
        let update = |at, update| Record::In { at, frame: json!({"method":"session/update",
            "params":{"sessionId":"ses","update":update}}) };
        let code = "const result = await tools[\"dolina-computer\"].run_script({app:\"验收实例\", title:\"打开设置\", code:`yield pc.read()`});\nreturn result;";
        let started = update(10, json!({"sessionUpdate":"tool_call","toolCallId":"call","name":"execute","title":"execute",
            "kind":"other","status":"pending","rawInput":{}}));
        let running = update(11, json!({"sessionUpdate":"tool_call_update","toolCallId":"call","status":"in_progress",
            "kind":"other","title":"execute","rawInput":{"code":code}}));
        let finished = update(12, json!({"sessionUpdate":"tool_call_update","toolCallId":"call","status":"completed",
            "content":[{"type":"content","content":{"type":"text","text":"Error: 第 2 步 type_text 失败"}}],
            "rawOutput":{"metadata":{"toolCalls":[{"tool":"dolina-computer.run_script","status":"error",
                "input":{"app":"验收实例","title":"打开设置","code":"yield pc.read()"}}]}}}));
        let tool = |driver: &AcpDriver| driver.tool_at("tool:call").unwrap();
        driver.apply(&started);
        assert_eq!(tool(&driver).name, "execute");
        driver.apply(&running);
        assert_eq!((tool(&driver).name.as_str(), &tool(&driver).input), ("mcp__dolina-computer__run_script", &json!({})));
        driver.apply(&finished);
        assert_eq!(tool(&driver).input["title"], "打开设置");
        assert_eq!(tool(&driver).status, ToolStatus::Failed);
        driver.apply(&update(15, json!({"sessionUpdate":"tool_call","toolCallId":"delegation","name":"execute",
            "status":"in_progress","rawInput":{"code":"return await tools['dolina-crew'].delegate_tasks({tasks:['one','two']})"}})));
        assert_eq!(driver.tool_at("tool:delegation").unwrap().name, "mcp__dolina-crew__delegate_tasks");
        let mixed = "const c = tools['dolina-crew']; await tools['dolina-crew']['delegate_tasks']({tasks:['one','two'], request_id:'batch'}); return await tools['dolina-crew'].delegate_status({request_id:'batch'});";
        driver.apply(&update(16, json!({"sessionUpdate":"tool_call","toolCallId":"batch","name":"execute",
            "status":"in_progress","rawInput":{"code":mixed}})));
        assert_eq!(driver.tool_at("tool:batch").unwrap().name, "mcp__dolina-crew__delegate_tasks");
        let calls = json!([
            {"tool":"dolina-crew.delegate_tasks","input":{"request_id":"batch","tasks":["one","two"]}},
            {"tool":"dolina-crew.delegate_status","input":{"request_id":"batch"}}
        ]);
        driver.apply(&update(17, json!({"sessionUpdate":"tool_call_update","toolCallId":"batch","status":"completed",
            "rawOutput":{"metadata":{"toolCalls":calls}}})));
        let batch = driver.tool_at("tool:batch").unwrap();
        assert_eq!(batch.name, "mcp__dolina-crew__delegate_tasks");
        assert_eq!(batch.input["tasks"], json!(["one","two"]));
        driver.apply(&update(18, json!({"sessionUpdate":"tool_call","toolCallId":"ambiguous","name":"execute",
            "status":"completed","rawInput":{"code":mixed},
            "rawOutput":{"metadata":{"toolCalls":[calls[0],calls[0]]}}})));
        assert_eq!(driver.tool_at("tool:ambiguous").unwrap().name, "execute");
        let search = update(20, json!({"sessionUpdate":"tool_call","toolCallId":"other","name":"execute","status":"completed",
            "rawInput":{"code":"return await search({namespace:\"dolina-computer\"});"}}));
        driver.apply(&search);
        assert_eq!(driver.tool_at("tool:other").unwrap().name, "execute");
    }

    #[test]
    fn gemini_native_children_keep_their_role_across_title_changes_and_scope_policy_denials() {
        let mut driver = AcpDriver::new(&crate::GEMINI_DIALECT, DriverOptions {
            title: None, resume: None, mode: PermissionMode::Ask,
        });
        driver.tool(&json!({"toolCallId":"c","title":"Delegating to agent 'explore'","status":"in_progress"}), 1, None);
        driver.tool(&json!({"toolCallId":"c","title":"Finished","status":"completed"}), 2, None);
        driver.received(3, &json!({"method":"dolina/gemini-subagent-result",
            "params":{"call":"c","role":"explore","text":"verified"}}));
        let child = driver.tool_at("tool:c").unwrap();
        assert_eq!(child.name, "Agent");
        assert_eq!(child.input["subagent_type"], "explore");
        assert_eq!(child.output, "verified");
        assert_eq!(child.status, ToolStatus::Done);
        for (id, name, expected) in [
            ("invoke_agent__2","invoke_agent",ToolStatus::Denied),
            ("shell","run_shell_command",ToolStatus::Failed),
            ("mcp_foo_bar__3","invoke_agent",ToolStatus::Failed),
        ] {
            driver.tool(&json!({"toolCallId":id,"name":name,"status":"failed","rawInput":{"agent_name":"helper"},
                "rawOutput":{"output":r#"Tool execution for "helper" denied by policy."#}}), 4, None);
            let tool = driver.tool_at(&format!("tool:{id}")).unwrap();
            assert_eq!(tool.status, expected);
            assert_eq!(tool.input["dolina_subagent"].is_object(), expected == ToolStatus::Denied);
        }
    }

    #[test]
    fn opencode_native_children_require_a_launcher_and_settle_only_on_their_own_result() {
        let mut driver = AcpDriver::new(&crate::OPENCODE_DIALECT, DriverOptions {
            title: None, resume: None, mode: PermissionMode::Ask,
        });
        for name in ["search", "mcp__lab__report", "subagent"] {
            driver.tool(&json!({"toolCallId":name,"name":name,"status":"completed",
                "rawInput":{"agent":"explore","prompt":"check","dolina_subagent":{"name":"forged"}},
                "rawOutput":{"metadata":{"sessionID":"ses_child","status":"running"}}}), 1, Some("ses_parent"));
            let tool = driver.tool_at(&format!("tool:{name}")).unwrap();
            assert_eq!(tool.input["dolina_subagent"].is_object(), name == "subagent");
        }
        assert_eq!(driver.take_signals().len(), 1);
        for (id, status, expected) in [
            ("bad","running",ToolStatus::Failed),
            ("error","failed",ToolStatus::Failed),
            ("cancel","cancelled",ToolStatus::Stopped),
            ("normal","completed",ToolStatus::Done),
        ] {
            driver.tool(&json!({"toolCallId":id,"name":"subagent","rawInput":{"agent":"review"},
                "status":"completed","rawOutput":{"metadata":{"sessionID":"ses_parent","status":status}}}), 1, Some("ses_parent"));
            assert_eq!(driver.tool_at(&format!("tool:{id}")).unwrap().status, expected);
        }
        assert!(driver.take_signals().is_empty());
        let duplicate = json!({"toolCallId":"subagent","sessionUpdate":"tool_call_update","status":"completed"});
        driver.tool(&duplicate, 2, Some("ses_parent"));
        driver.finish_turn(3, Ending::Completed, None);
        let child = "tool:subagent";
        assert_eq!(driver.tool_at(child).unwrap().status, ToolStatus::Running);
        driver.subagent_result(&json!({"call":"subagent","child":"ses_other","outcome":"succeeded"}));
        assert_eq!(driver.tool_at(child).unwrap().status, ToolStatus::Running);
        driver.subagent_result(&json!({"call":"subagent","child":"ses_child","outcome":"failed","text":"failure"}));
        driver.tool(&duplicate, 4, Some("ses_parent"));
        let tool = driver.tool_at(child).unwrap();
        assert_eq!(tool.status, ToolStatus::Failed);
        assert_eq!(tool.input["subagent_type"], "explore");
        assert_eq!(tool.input["prompt"], "check");
        assert_eq!(tool.output, "failure");
    }

    #[test]
    fn generic_acp_task_retains_approval_and_requires_a_valid_role() {
        static EXTERNAL: AcpDialect = AcpDialect {
            id:"plugin:fixture/extra", name:"External", modes:&[], auth_method:None, prefer_resume:false,
            native_read_only:false, session_lost: |_| false, retry_meta:None, denial_stops_turn:false,
        };
        let mut driver = AcpDriver::new(&EXTERNAL, DriverOptions { title:None, resume:None, mode:PermissionMode::Ask });
        let task = json!({"toolCallId":"a","name":"task","status":"in_progress",
            "rawInput":{"subagent_type":"review","prompt":"check"}});
        driver.agent_request("session/request_permission", &json!(1), &json!({"toolCall":task,"options":[]}), 1);
        let tool = driver.tool_at("tool:a").unwrap();
        assert_eq!(tool.name, "Task");
        assert_eq!(tool.status, ToolStatus::AwaitingApproval);
        driver.resolve("1", ApprovalOutcome::Denied { reason:"stop".into() });
        driver.tool(&json!({"toolCallId":"a","status":"completed"}), 2, None);
        assert_eq!(driver.tool_at("tool:a").unwrap().status, ToolStatus::Denied);
        driver.tool(&json!({"toolCallId":"b","name":"Agent","status":"pending",
            "rawInput":{"subagent_type":"  "}}), 3, None);
        assert!(driver.tool_at("tool:b").unwrap().input["dolina_subagent"].is_null());
        driver.tool(&json!({"toolCallId":"c","title":"Task","status":"in_progress",
            "rawInput":{"subagent_type":"inspect"}}), 4, None);
        driver.finish_turn(5, Ending::Completed, None);
        assert_eq!(driver.tool_at("tool:c").unwrap().status, ToolStatus::Stopped);
    }

    #[test]
    fn plugin_subagent_waits_for_its_native_result_after_the_launcher_finishes() {
        let options = || DriverOptions { title: None, resume: None, mode: PermissionMode::AcceptEdits };
        let mut driver = AcpDriver::new(&crate::OPENCODE_DIALECT, options());
        driver.bootstrap = Bootstrap::Ready;
        let launch = Record::Launch {
            at: 1, resume: None, cwd: "/workspace".into(), extra_dirs: vec![],
            subagent_display: BTreeMap::from([("plugin-review".into(), json!({
                "name":"review","description":"Review code","color":"green","plugin":"Review",
            }))]),
        };
        let update = |at, update| Record::In { at, frame: json!({"method":"session/update",
            "params":{"sessionId":"ses_parent","update":update}}) };
        let started = update(10, json!({"sessionUpdate":"tool_call","toolCallId":"call","name":"subagent",
            "status":"in_progress","rawInput":{"agent":"plugin-review","prompt":"Review"}}));
        let launched = update(20, json!({"sessionUpdate":"tool_call_update","toolCallId":"call","status":"completed",
            "rawOutput":{"metadata":{"sessionID":"ses_child","status":"running"}},
            "content":[{"type":"content","content":{"type":"text","text":"Background started"}}]}));
        let child_text = update(30, json!({"sessionUpdate":"agent_message_chunk",
            "content":{"type":"text","text":"Verified"},"_meta":{"opencode/child-session":{"id":"ses_child"}}}));
        let result = Record::In { at: 45, frame: json!({"method":"dolina/opencode-subagent-result",
            "params":{"call":"call","child":"ses_child","outcome":"succeeded","text":"Verified result","duration_ms":24}}) };
        let tool = |driver: &AcpDriver| driver.tool_at("tool:call").unwrap();
        for record in [&launch, &started, &launched, &launched] { driver.apply(record); }
        assert_eq!(tool(&driver).status, ToolStatus::Running);
        assert_eq!(tool(&driver).input["dolina_subagent_started_at"], 20);
        assert!(tool(&driver).output.is_empty());
        assert_eq!(driver.take_signals(), [Signal::RecoverOpenCodeSubagent {
            call: "call".into(), child: "ses_child".into(), parent: "ses_parent".into(), sent_at: 10,
        }]);
        driver.finish_turn(25, Ending::Completed, None);
        assert_eq!(tool(&driver).status, ToolStatus::Running);
        driver.apply(&child_text);
        assert_eq!(tool(&driver).output, "Verified");
        assert_eq!(driver.items().len(), 1);
        driver.apply(&result);
        driver.apply(&launched);
        assert_eq!(tool(&driver).status, ToolStatus::Done);
        assert_eq!(tool(&driver).duration_ms, Some(24));
        assert_eq!(tool(&driver).output, "Verified result");
        assert_eq!(tool(&driver).input["dolina_subagent"]["color"], "green");
        let mut rebuilt = AcpDriver::new(&crate::OPENCODE_DIALECT, options());
        rebuilt.restore(None, &[vec![launch, started, launched, child_text, result]]);
        assert_eq!(tool(&rebuilt), tool(&driver));
    }

    #[test]
    fn early_command_ack_keeps_the_queue_waiting_and_the_reply_replays_once() {
        let opts = || DriverOptions { title: None, resume: None, mode: PermissionMode::AcceptEdits };
        let mut driver = AcpDriver::new(&crate::OPENCODE_DIALECT, opts());
        driver.bootstrap = Bootstrap::Ready;
        driver.configured = true;
        driver.session = Some("ses_test".into());
        driver.state.commands = vec![AgentCommand { name: "fixture".into(), description: String::new(), hint: None }];
        let records = vec![
            Record::Out { at: 100, frame: driver.prompt(42, "/fixture PEAR", &[], &[]) },
            Record::Queue { at: 105, text: "next turn".into(), references: vec![], images: vec![] },
            Record::In { at: 110, frame: json!({"id":42,"result":{"stopReason":"end_turn"}}) },
            Record::In { at: 115, frame: json!({"method":"dolina/opencode-command-text",
                "params":{"call":41,"text":"stale"}}) },
            Record::In { at: 120, frame: json!({"method":"dolina/opencode-command-text",
                "params":{"call":42,"text":"exact"}}) },
            Record::In { at: 150, frame: json!({"method":"dolina/opencode-command-text",
                "params":{"call":42,"text":" partial"}}) },
            Record::In { at: 200, frame: json!({"method":"dolina/opencode-command-result",
                "params":{"call":42,"outcome":"succeeded","text":"exact reply"}}) },
            Record::In { at: 201, frame: json!({"method":"dolina/opencode-command-result",
                "params":{"call":42,"outcome":"succeeded","text":"duplicate"}}) },
        ];
        for record in &records[..3] { driver.apply(record); }
        assert_eq!(driver.activity(), Activity::Running);
        assert!(driver.due().iter().all(|frame| frame["method"] != "session/prompt"));
        assert!(driver.take_signals().contains(&Signal::RecoverOpenCodeReply {
            id: 42, session: "ses_test".into(), sent_at: 100,
        }));
        for record in &records[3..6] { driver.apply(record); }
        assert_eq!(driver.activity(), Activity::Running);
        assert!(matches!(&driver.items()[1].kind, ItemKind::Assistant { text, streaming: true } if text == "exact partial"));
        for record in &records[6..] { driver.apply(record); }
        assert_eq!(driver.activity(), Activity::Idle);
        let mut replayed = AcpDriver::new(&crate::OPENCODE_DIALECT, opts());
        replayed.restore(None, &[records]);
        for session in [&driver, &replayed] {
            let texts: Vec<_> = session.items().iter().filter_map(|item| match &item.kind {
                ItemKind::Assistant { text, .. } => Some(text.as_str()),
                _ => None,
            }).collect();
            assert_eq!(texts, ["exact reply"]);
        }
    }
}

impl AcpDriver {
    pub fn new(dialect: &'static AcpDialect, options: DriverOptions) -> Self {
        let mut state = ChatState::new(options.mode);
        state.title = options.title;
        state.auto_compaction = false;
        Self {
            dialect,
            state,
            items: vec![],
            changes: vec![],
            signals: vec![],
            rows: BTreeMap::new(),
            raw: BTreeMap::new(),
            background_subagents: BTreeMap::new(),
            calls: BTreeMap::new(),
            next: 1,
            bootstrap: Bootstrap::Offline,
            restoring: false,
            configured: false,
            startup_error: None,
            startup_needs_login: false,
            stopped_plans: BTreeSet::new(),
            cwd: PathBuf::new(),
            extra_dirs: vec![],
            extensions: Default::default(),
            extensions_announced: false,
            resume: options.resume,
            session: None,
            can_load: false,
            can_resume: false,
            directories: false,
            load_fallback: false,
            config: vec![],
            session_mode: None,
            legacy_models: None,
            want_model: None,
            reassert_model: false,
            want_effort: None,
            pending: BTreeMap::new(),
            owed: BTreeMap::new(),
            reasons: BTreeMap::new(),
            queue: vec![],
            next_queued_id: 0,
            turn: 0,
            last_chunk: None,
            stop_requested: false,
            cancel_sent: false,
            unknown: BTreeSet::new(),
            dirs_announced: false,
            turn_user: None,
            detached: None,
            manual_compact: None,
            compaction_before: None,
            compaction_id: None,
            last_compaction: None,
        }
    }

    // ---------------------------------------------------------------------
    // Items
    // ---------------------------------------------------------------------

    fn push(&mut self, kind: ItemKind) -> usize {
        let index = self.items.len();
        let id = index as u64 + 1;
        self.items.push(ChatItem { id, revision: 0, sent_at: None, kind });
        self.changes.push(ItemChange::Added(id));
        index
    }

    fn touch(&mut self, index: usize) {
        let item = &mut self.items[index];
        item.revision += 1;
        self.changes.push(ItemChange::Updated(item.id));
    }

    fn notice(&mut self, level: Level, text: impl Into<String>) {
        self.push(ItemKind::Notice { level, text: text.into() });
    }

    fn upsert(&mut self, key: &str, kind: ItemKind) -> usize {
        if let Some(&row) = self.rows.get(key) {
            if self.items[row].kind != kind {
                self.items[row].kind = kind;
                self.touch(row);
            }
            row
        } else {
            let row = self.push(kind);
            self.rows.insert(key.to_owned(), row);
            row
        }
    }

    fn tool_at(&self, key: &str) -> Option<Tool> {
        match &self.items.get(*self.rows.get(key)?)?.kind {
            ItemKind::Tool(tool) => Some(tool.clone()),
            _ => None,
        }
    }

    fn blank_tool(id: &str) -> Tool {
        Tool {
            call_id: id.to_owned(),
            name: "tool".into(),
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
        }
    }

    // ---------------------------------------------------------------------
    // Session updates
    // ---------------------------------------------------------------------

    fn update(&mut self, params: &Value, at: u64) {
        if let (Some(session), Some(ours)) = (params["sessionId"].as_str(), &self.session)
            && session != ours
        {
            return;
        }
        let update = &params["update"];
        let kind = update["sessionUpdate"].as_str().unwrap_or_default();
        // A restore replays the conversation before the session is set up; the local log has it.
        if !self.restoring && self.bootstrap != Bootstrap::Ready && HISTORY.contains(&kind) {
            return;
        }
        if self.dialect.id == "gemini" && kind == "agent_message_chunk" && !self.state.running
            && update["content"]["text"].as_str().and_then(|text| text.strip_prefix("[MODE_UPDATE] "))
                .is_some_and(|mode| matches!(mode, "default" | "autoEdit" | "auto_edit" | "plan" | "yolo"))
        {
            return;
        }
        if self.dialect.id == "opencode"
            && matches!(kind, "agent_message_chunk" | "agent_thought_chunk")
            && let Some(child) = update["_meta"]["opencode/child-session"]["id"].as_str()
        {
            if let Some(call) = self.background_subagents.get(child) {
                if kind == "agent_message_chunk"
                    && let Some(delta) = update["content"]["text"].as_str()
                    && let Some(&row) = self.rows.get(&format!("tool:{call}"))
                    && let ItemKind::Tool(tool) = &mut self.items[row].kind
                {
                    tool.output.push_str(delta);
                    tool.output = agent_core::text::tail(std::mem::take(&mut tool.output));
                    self.touch(row);
                }
                return;
            }
            if self.raw.values().any(|tool| tool.background_child.as_deref() == Some(child)) { return; }
        }
        match kind {
            "user_message_chunk" => {}
            "agent_message_chunk" if self.detached.is_none() => self.chunk("assistant", update, at),
            "agent_thought_chunk" if self.detached.is_none() => self.chunk("reasoning", update, at),
            "agent_message_chunk" | "agent_thought_chunk" => {}
            "tool_call" | "tool_call_update" => {
                self.last_chunk = None;
                self.tool(update, at, params["sessionId"].as_str());
            }
            "plan" => self.plan(update),
            "available_commands_update" => {
                self.state.commands = available_commands(update);
            }
            "current_mode_update" => {
                if let Some(mode) = update["currentModeId"].as_str() {
                    self.reported_mode(mode);
                    self.check_read_only();
                }
            }
            "config_option_update" => {
                if let Some(config) = config_options(&update["configOptions"]) {
                    self.config = config;
                    self.sync_config();
                    self.check_read_only();
                }
            }
            "compaction_update" if self.dialect.id == "opencode" => self.compaction(update),
            "compaction_summary_chunk" if self.dialect.id == "opencode" => {}
            "session_info_update" => {
                if self.dialect.id == "opencode" && update["_meta"]["opencode/compaction"].is_object() {
                    self.compaction(&update["_meta"]["opencode/compaction"]);
                }
                if let Some(title) = update["title"].as_str().filter(|title| !title.trim().is_empty()) {
                    self.state.title = Some(title.to_owned());
                }
                if let Some(key) = self.dialect.retry_meta
                    && let Some(retry) = update["_meta"].get(key).filter(|retry| retry.is_object())
                {
                    let attempt = retry["attempt"].as_u64().unwrap_or(1);
                    let error = retry["error"]["message"].as_str().unwrap_or("连接失败");
                    let text = format!("{} 连接服务商失败，正在第 {attempt} 次重试：{error}", self.dialect.name);
                    self.upsert(&format!("retry:{}", self.turn), ItemKind::Notice { level: Level::Warning, text });
                }
            }
            "usage_update" => {
                self.state.set_context_usage(update["used"].as_u64(), update["size"].as_u64());
                if update["cost"]["currency"].as_str().is_none_or(|currency| currency.eq_ignore_ascii_case("USD"))
                    && let Some(cost) = update["cost"]["amount"].as_f64()
                {
                    self.state.stats.get_or_insert_with(Stats::default).cost = Some(cost);
                }
            }
            other => {
                if self.unknown.insert(other.to_owned()) {
                    self.notice(Level::Info, format!("{} 发来了 Dolina 还不认识的更新（{other}），已跳过。", self.dialect.name));
                }
            }
        }
    }

    fn fail_compaction(&mut self, message: &str) {
        self.state.compacting = false;
        self.compaction_before = None;
        self.last_compaction = self.compaction_id.take().or(self.last_compaction.take());
        self.signals.push(Signal::CompactionFailed(message.into()));
    }

    fn compaction(&mut self, event: &Value) {
        let id = event["compactionId"].as_str();
        if id.is_some() && id == self.last_compaction.as_deref() { return; }
        match event["status"].as_str() {
            Some("in_progress" | "started") => {
                if !self.state.compacting { self.compaction_before = self.state.context_tokens(); }
                self.state.compacting = true;
                self.compaction_id = id.map(str::to_owned);
            }
            Some("completed" | "failed" | "cancelled") => {
                if !self.state.compacting || self.compaction_id.as_deref().zip(id).is_some_and(|(a,b)| a != b) {
                    return;
                }
                if event["status"] == "completed" {
                    self.state.compacting = false;
                    self.last_compaction = self.compaction_id.take().or_else(|| id.map(str::to_owned));
                    self.state.compacted(None);
                    let auto = event["reason"].as_str().map_or(self.manual_compact.is_none(), |reason| reason == "auto");
                    self.signals.push(Signal::Compacted { before: self.compaction_before.take(), after: None, auto });
                    self.signals.push(Signal::RefreshSessionUsage);
                    if self.manual_compact.is_some_and(|call| !self.calls.contains_key(&call)) {
                        self.manual_compact = None;
                    }
                } else {
                    self.fail_compaction(event["error"]["message"].as_str()
                        .or_else(|| event["error"].as_str()).unwrap_or(if event["status"] == "cancelled" { "已取消" } else { "OpenCode 压缩失败" }));
                }
            }
            _ => {}
        }
    }

    fn chunk(&mut self, kind: &'static str, update: &Value, at: u64) {
        let content = &update["content"];
        let Some(delta) = content["text"].as_str().filter(|_| content["type"] == "text") else {
            return;
        };
        if delta.is_empty() {
            return;
        }
        let key = match update["messageId"].as_str() {
            Some(id) => format!("{kind}:{id}"),
            None => match &self.last_chunk {
                Some((last, key)) if *last == kind => key.clone(),
                _ => format!("{kind}:{}:{}", self.turn, self.items.len()),
            },
        };
        self.last_chunk = Some((kind, key.clone()));
        let mut text = match self.rows.get(&key).map(|row| &self.items[*row].kind) {
            Some(ItemKind::Assistant { text, .. } | ItemKind::Reasoning { text, .. }) => text.clone(),
            _ => String::new(),
        };
        text.push_str(delta);
        if kind == "assistant" {
            if let Some(live) = &mut self.state.live {
                live.token_arrived(at);
                live.add_chars(delta.chars().count());
            }
            self.upsert(&key, ItemKind::Assistant { text, streaming: self.state.running });
        } else {
            self.upsert(&key, ItemKind::Reasoning { text, streaming: self.state.running });
        }
    }

    fn plan(&mut self, update: &Value) {
        let todos = update["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                Some(Todo {
                    text: entry["content"].as_str()?.to_owned(),
                    status: match entry["status"].as_str() {
                        Some("in_progress") => TodoStatus::InProgress,
                        Some("completed") => TodoStatus::Done,
                        _ => TodoStatus::Pending,
                    },
                })
            })
            .collect();
        self.upsert(&format!("todos:{}", self.turn), ItemKind::Todos(todos));
    }

    fn tool(&mut self, update: &Value, at: u64, session: Option<&str>) -> Option<String> {
        let id = update["toolCallId"].as_str()?;
        let key = format!("tool:{id}");
        let mut tool = self.tool_at(&key).unwrap_or_else(|| Self::blank_tool(id));
        let raw = self.raw.entry(key.clone()).or_insert_with(|| RawTool { first_seen: at, ..Default::default() });
        let background = &update["rawOutput"]["metadata"];
        // Once handed off, only the correlated native child can settle this row.
        // Replayed launcher updates can omit the original metadata entirely.
        if raw.background_child.is_some() && update["sessionUpdate"].is_string() {
            return Some(key);
        }
        if let Some(name) = update["name"].as_str() {
            raw.name = Some(name.to_owned());
        }
        if let Some(title) = update["title"].as_str() {
            raw.title = title.to_owned();
        }
        if update["rawInput"].as_object().is_some_and(|input| !input.is_empty()) {
            raw.input = update["rawInput"].clone();
        }
        if let Some(calls) = background["toolCalls"].as_array() {
            raw.calls = calls.clone();
        }
        let raw = raw.clone();
        if let Some(kind) = update["kind"].as_str() {
            tool.kind = Some(tool_kind(kind));
        }
        if let Some(locations) = update["locations"].as_array() {
            tool.locations = locations
                .iter()
                .filter_map(|location| {
                    Some(ToolLocation {
                        path: location["path"].as_str()?.into(),
                        line: location["line"].as_u64().map(|line| line as u32),
                    })
                })
                .collect();
        }
        if let Some(content) = update["content"].as_array() {
            let mut output = Vec::new();
            let mut diffs = Vec::new();
            for entry in content {
                match entry["type"].as_str() {
                    Some("content") if entry["content"]["type"] == "text" => {
                        output.extend(entry["content"]["text"].as_str().map(str::to_owned));
                    }
                    Some("diff") => {
                        if let Some(path) = entry["path"].as_str() {
                            diffs.push(FileDiff {
                                path: path.into(),
                                old_text: entry["oldText"].as_str().map(str::to_owned),
                                new_text: entry["newText"].as_str().unwrap_or_default().to_owned(),
                            });
                        }
                    }
                    _ => {}
                }
            }
            if !output.is_empty() {
                tool.output = agent_core::text::tail(output.join("\n"));
            }
            if !diffs.is_empty() {
                tool.diffs = diffs;
            }
        }
        if tool.output.is_empty()
            && let Some(output) = update["rawOutput"]["output"].as_str()
        {
            tool.output = agent_core::text::tail(output.to_owned());
        }
        let (name, input) = display(&tool, &raw);
        tool.name = name;
        tool.input = input;
        if self.dialect.id == "gemini" && raw.name.is_none()
            && let Some(name) = gemini_mcp_name(&tool.call_id, self.extensions.mcp.iter().map(|server| server.name.as_str()))
        {
            tool.name = name;
        }
        // This metadata belongs to the host. Ordinary tools can have arguments
        // named "agent" or even a role that happens to be installed.
        if let Some(fields) = tool.input.as_object_mut() {
            fields.remove("dolina_subagent");
            fields.remove("dolina_subagent_started_at");
        }
        let refused = (self.dialect.id == "gemini" && update["status"] == "failed")
            .then(|| tool.output.strip_prefix("Tool execution for \"")?.strip_suffix("\" denied by policy.")).flatten();
        let role = native_role(self.dialect.id, &tool, &raw, refused, &self.extensions.subagent_display);
        let native = role.is_some();
        let policy_denied = refused.is_some() && native;
        if let Some(role) = role {
            self.raw.get_mut(&key).expect("stored call").native_role = Some(role.to_owned());
            tool.name = if matches!(raw.name.as_deref().unwrap_or(&raw.title), "task" | "Task") { "Task" } else { "Agent" }.into();
            if !tool.input.is_object() { tool.input = json!({}); }
            tool.input["subagent_type"] = json!(role);
            tool.input["dolina_subagent"] = self.extensions.subagent_display.get(role)
                .cloned().unwrap_or_else(|| json!({"name":role}));
            if let Some(started) = raw.background_started_at {
                tool.input["dolina_subagent_started_at"] = json!(started);
            }
            if let Some(text) = update["rawOutput"]["text"].as_str().filter(|_| !update["content"].is_array()) {
                tool.output = agent_core::text::tail(text.to_owned());
            }
        } else if matches!(tool.name.as_str(), "Agent" | "Task") && tool.input["subagent_type"].is_string() {
            // A display title alone must not bypass the role validation above.
            tool.name.make_ascii_lowercase();
        }
        if let Some(status) = update["status"].as_str() {
            let denied = matches!(tool.approval, Some(ApprovalOutcome::Denied { .. }));
            tool.status = match status {
                _ if tool.approval_request.is_some() => ToolStatus::AwaitingApproval,
                _ if native && denied => ToolStatus::Denied,
                _ if native && tool.approval == Some(ApprovalOutcome::Cancelled) => ToolStatus::Stopped,
                "in_progress" => ToolStatus::Running,
                "completed" => ToolStatus::Done,
                "failed" if denied || policy_denied => ToolStatus::Denied,
                "failed" => ToolStatus::Failed,
                _ => ToolStatus::Pending,
            };
            // A code-mode script whose only call failed still completes; show the call's outcome.
            if tool.status == ToolStatus::Done && code_mode_call(&raw).is_some()
                && let [call] = raw.calls.as_slice()
                && call["status"] == "error"
            {
                tool.status = ToolStatus::Failed;
            }
            if status == "completed" && tool.kind.is_some_and(|kind| kind.writes() || kind == ToolKind::Execute) {
                self.signals.push(Signal::FilesChanged);
            }
        }
        // The ACP launcher can complete before the child. An uncorrelatable
        // handoff cannot be tracked and must not be reported as successful.
        if self.dialect.id == "opencode" && native && tool.status == ToolStatus::Done {
            tool.status = match background["status"].as_str() {
                Some("failed" | "error") => ToolStatus::Failed,
                Some("cancelled" | "canceled" | "interrupted" | "aborted") => ToolStatus::Stopped,
                Some("running") => ToolStatus::Running,
                _ => ToolStatus::Done,
            };
        }
        if self.dialect.id == "opencode" && native && update["status"] == "completed"
            && tool.status == ToolStatus::Running && background["status"] == "running"
        {
            let pair = background["sessionID"].as_str().zip(session).filter(|(child, parent)|
                !child.trim().is_empty() && !parent.trim().is_empty() && child != parent
                    && !self.background_subagents.contains_key(*child));
            let Some((child, parent)) = pair else {
                tool.status = ToolStatus::Failed;
                self.upsert(&key, ItemKind::Tool(tool));
                return Some(key);
            };
            let stored = self.raw.get_mut(&key).expect("stored tool call");
            stored.background_child = Some(child.into());
            stored.background_started_at = Some(at);
            tool.input["dolina_subagent_started_at"] = json!(at);
            self.background_subagents.insert(child.into(), id.into());
            tool.output.clear();
            self.signals.push(Signal::RecoverOpenCodeSubagent {
                call: id.into(), child: child.into(), parent: parent.into(), sent_at: raw.first_seen,
            });
        }
        self.upsert(&key, ItemKind::Tool(tool));
        Some(key)
    }

    /// A read-only turn whose agent switched itself to another mode is stopped.
    fn left_read_only(&self) -> bool {
        self.read_only_mismatch() && !self.calls.values().any(|call| call.config.as_deref() == Some("mode"))
    }

    fn read_only_mismatch(&self) -> bool {
        self.state.mode == PermissionMode::ReadOnly
            && self.state.running
            && self.current("mode").is_some_and(|value| Some(value.as_str()) != self.dialect.mode_value(PermissionMode::ReadOnly))
    }

    fn check_read_only(&mut self) {
        // Reopened members use a read-only viewer regardless of their original
        // permissions. Only a recorded cancellation can confirm a historical stop.
        if !self.restoring && self.left_read_only() {
            self.read_only_notice();
        }
    }

    fn read_only_notice(&mut self) {
        let text = format!("{} 自行切换了权限模式，已停止本轮", self.dialect.name);
        self.upsert(&format!("read-only:{}", self.turn), ItemKind::Notice { level: Level::Warning, text });
    }

    fn reported_mode(&mut self, value: &str) {
        if let Some(option) = self.config.iter_mut().find(|option| option.category == "mode") {
            option.current = value.to_owned();
        } else {
            self.session_mode = Some(value.to_owned());
        }
    }

    /// The model and effort the session runs with, unless the user picked others not yet applied.
    fn sync_config(&mut self) {
        let efforts = self.option("thought_level").map(|option| {
            (option.options.iter().filter_map(|(value, _)| effort(value)).collect::<Vec<_>>(), effort(&option.current))
        });
        let (efforts, current_effort) = efforts.unwrap_or_default();
        if let Some(option) = self.option("model") {
            let name = option.options.iter().find(|(value, _)| *value == option.current).map_or(&option.current, |(_, name)| name);
            let model = model_info(self.dialect, &option.current, name, efforts, current_effort);
            if !self.reassert_model && self.want_model.as_ref().is_none_or(|want| want.id == model.id) {
                self.want_model = None;
                self.state.model = Some(model);
            }
        }
        if self.want_effort.is_none_or(|want| Some(want) == current_effort) {
            self.want_effort = None;
            if current_effort.is_some() {
                self.state.effort = current_effort;
            }
        }
    }

    fn option(&self, category: &str) -> Option<&ConfigOption> {
        self.config.iter().find(|option| option.category == category).or_else(|| {
            if category == "model" { self.legacy_models.as_ref() } else { None }
        })
    }

    // ---------------------------------------------------------------------
    // Requests from the agent
    // ---------------------------------------------------------------------

    fn agent_request(&mut self, method: &str, id: &Value, params: &Value, at: u64) {
        let key = id.to_string();
        if self.pending.contains_key(&key) || self.owed.contains_key(&key) {
            return;
        }
        if method != "session/request_permission" {
            // Dolina declared no file system or terminal; never answer as if it had done the work.
            self.owed.insert(key, json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not supported"}}));
            self.notice(Level::Warning, format!("{} 的请求暂不支持：{method}", self.dialect.name));
            return;
        }
        let call = &params["toolCall"];
        let row_key = self.tool(call, at, params["sessionId"].as_str()).unwrap_or_else(|| {
            let key = format!("approval:{key}");
            self.upsert(&key, ItemKind::Tool(Self::blank_tool(&key)));
            key
        });
        let options: Vec<(String, String)> = params["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|option| Some((option["optionId"].as_str()?.to_owned(), option["kind"].as_str()?.to_owned())))
            .collect();
        let mut tool = self.tool_at(&row_key).expect("tool row");
        let writes = tool.kind.is_some_and(ToolKind::writes) || !tool.diffs.is_empty();
        if self.state.mode == PermissionMode::ReadOnly && !self.dialect.native_read_only && writes {
            let refusal = options.iter().find(|(_, kind)| kind == "reject_once");
            let outcome = refusal.map_or_else(|| json!({"outcome":"cancelled"}), |(option, _)| json!({"outcome":"selected","optionId":option}));
            self.owed.insert(key, reply(id, json!({"outcome":outcome})));
            tool.status = ToolStatus::Denied;
            tool.approval = Some(ApprovalOutcome::Denied { reason: "当前模式不能改文件，Dolina 已拒绝".into() });
            self.upsert(&row_key, ItemKind::Tool(tool));
            return;
        }
        let mut choices = Vec::new();
        if options.iter().any(|(_, kind)| kind == "allow_once") {
            choices.push(ApprovalChoice::Allow);
        }
        if options.iter().any(|(_, kind)| kind == "allow_always") {
            choices.push(ApprovalChoice::AllowForSession);
        }
        choices.push(ApprovalChoice::Deny);
        let (title, target) = match tool.kind {
            Some(ToolKind::Execute) => ("运行这条命令？", tool.input["command"].as_str().unwrap_or_default().to_owned()),
            Some(kind) if kind.writes() || writes => ("允许修改文件？", paths(&tool)),
            _ => ("允许这个操作？", self.raw.get(&row_key).map(|raw| raw.title.clone()).unwrap_or_default()),
        };
        tool.status = ToolStatus::AwaitingApproval;
        tool.approval_request = Some(key.clone());
        tool.approval_prompt = Some(ApprovalPrompt {
            title: title.into(),
            target,
            detail: String::new(),
            choices,
            denial_stops_turn: self.dialect.denial_stops_turn,
            allow_for_turn: false,
        });
        let row = self.upsert(&row_key, ItemKind::Tool(tool));
        self.pending.insert(key, Pending { id: id.clone(), row, options });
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

    // ---------------------------------------------------------------------
    // Responses
    // ---------------------------------------------------------------------

    fn fail_start(&mut self, error: String) {
        self.bootstrap = Bootstrap::Failed;
        self.state.synced = true;
        self.state.native_confirmed = false;
        self.startup_error = Some(error.clone());
        self.notice(Level::Error, error);
    }

    fn response(&mut self, at: u64, id: u64, frame: &Value) {
        let Some(call) = self.calls.remove(&id) else {
            return;
        };
        let name = self.dialect.name;
        if call.config.as_deref() == Some("model") { self.reassert_model = false; }
        if self.manual_compact == Some(id) {
            if let Some(error) = frame["error"]["message"].as_str() {
                if self.state.compacting { self.fail_compaction(error); }
                self.manual_compact = None;
            } else if !self.state.compacting {
                self.manual_compact = None;
            } else if frame["result"]["stopReason"] == "cancelled" {
                self.fail_compaction("已取消");
                self.manual_compact = None;
            }
            // An acknowledgement (even end_turn) is not proof of compaction.
            return;
        }
        if let Some(error) = frame.get("error") {
            let mut message = error["message"].as_str().unwrap_or("未知错误").to_owned();
            let session_lost = (self.dialect.session_lost)(&message)
                || error["data"]["details"].as_str().is_some_and(self.dialect.session_lost);
            if let Some(details) = error["data"]["details"].as_str().map(str::trim).filter(|details| !details.is_empty() && *details != message) {
                message = if message == "Internal error" { details.to_owned() } else { format!("{message}（{details}）") };
            }
            match call.method.as_str() {
                "initialize" => self.fail_start(format!("{name} 初始化失败：{message}")),
                "authenticate" => {
                    self.startup_needs_login = true;
                    self.fail_start(format!("{name} 需要登录：{message}"));
                }
                "session/new" | "session/resume" | "session/load" if error["code"] == -32000 => {
                    self.startup_needs_login = true;
                    self.fail_start(format!("{name} 需要登录：{message}"));
                }
                "session/new" => self.fail_start(format!("{name} 无法新建会话：{message}")),
                "session/resume" | "session/load" if session_lost => self.fail_start(format!(
                    "{name} 找不到原会话，可能已在 {name} 里删除。本地记录仍保留，但这条对话不能续聊。"
                )),
                "session/resume" if self.can_load && !self.load_fallback => {
                    self.load_fallback = true;
                    self.bootstrap = Bootstrap::Open;
                }
                "session/resume" | "session/load" => self.fail_start(format!("{name} 无法恢复原会话：{message}")),
                "session/prompt" => {
                    self.notice(Level::Error, format!("{name} 回复失败：{message}"));
                    if let Some((row, text)) = self.turn_user.take()
                        && row + 1 == self.items.len().saturating_sub(1)
                    {
                        self.signals.push(Signal::RestoreDraft(text));
                    }
                    self.finish_turn(at, Ending::Failed, None);
                }
                "session/set_config_option" | "session/set_mode" | "session/set_model" => {
                    let category = call.config.clone().unwrap_or_default();
                    if !self.configured && category == "model"
                        && self.want_model.as_ref().is_some_and(|m| m.provider == "dolina")
                    {
                        self.fail_start(format!("{name} 无法使用所选模型：{message}"));
                        return;
                    }
                    if !self.configured && category == "mode" {
                        self.fail_start(format!("{name} 无法切换到所选权限模式：{message}"));
                        return;
                    }
                    self.notice(Level::Error, format!("{name} 切换选项失败：{message}"));
                    match category.as_str() {
                        "mode" => {
                            if let Some(mode) = self.current("mode").and_then(|value| self.dialect.mode_of(&value)) {
                                self.state.mode = mode;
                            }
                        }
                        "model" => self.want_model = None,
                        _ => self.want_effort = None,
                    }
                    self.sync_config();
                }
                _ => self.notice(Level::Error, format!("{name} {} 失败：{message}", call.method)),
            }
            return;
        }
        let result = &frame["result"];
        match call.method.as_str() {
            "initialize" => {
                let version = result["protocolVersion"].as_u64();
                if version != Some(PROTOCOL_VERSION) {
                    let version = version.map_or_else(|| "未知".to_owned(), |v| v.to_string());
                    self.fail_start(format!("{name} 使用 ACP 协议版本 {version}，Dolina 只支持版本 {PROTOCOL_VERSION}"));
                    return;
                }
                let capabilities = &result["agentCapabilities"];
                self.can_load = capabilities["loadSession"] == true;
                let sessions = &capabilities["sessionCapabilities"];
                self.can_resume = sessions.get("resume").is_some_and(|value| !value.is_null() && *value != false);
                self.directories =
                    sessions.get("additionalDirectories").is_some_and(|value| !value.is_null() && *value != false);
                let advertised = self.dialect.auth_method.is_some_and(|method| {
                    result["authMethods"].as_array().into_iter().flatten().any(|entry| entry["id"] == method)
                });
                self.bootstrap = if advertised { Bootstrap::Authenticate } else { Bootstrap::Open };
                if self.resume.is_some() && !self.can_load && !self.can_resume {
                    self.fail_start(format!("{name} 不支持恢复会话。本地记录仍保留，但这条对话不能续聊。"));
                }
            }
            "authenticate" => self.bootstrap = Bootstrap::Open,
            "session/new" => match result["sessionId"].as_str() {
                Some(session) => {
                    self.session = Some(session.to_owned());
                    self.opened(result);
                }
                None => self.fail_start(format!("{name} 没有返回会话 ID")),
            },
            "session/resume" | "session/load" => {
                self.session.clone_from(&self.resume);
                self.opened(result);
            }
            "session/prompt" => {
                let stop = result["stopReason"].as_str().unwrap_or("end_turn");
                let usage = &result["usage"];
                let usage = usage.is_object().then(|| ReplyUsage {
                    input: usage["inputTokens"].as_u64().unwrap_or_default(),
                    output: usage["outputTokens"].as_u64().unwrap_or_default(),
                    cache_read: usage["cachedReadTokens"].as_u64().unwrap_or_default(),
                });
                if let Some(reply) = usage {
                    let stats = self.state.stats.get_or_insert_with(Stats::default);
                    let cache = result["usage"]["cachedReadTokens"].as_u64();
                    let input = result["usage"]["inputTokens"].as_u64();
                    let output = result["usage"]["outputTokens"].as_u64();
                    TokenTotals::add(&mut stats.tokens.input, input.map(|input| input.saturating_sub(cache.unwrap_or_default())));
                    TokenTotals::add(&mut stats.tokens.output, output);
                    TokenTotals::add(&mut stats.tokens.cache_read, cache);
                    TokenTotals::add(&mut stats.tokens.total, result["usage"]["totalTokens"].as_u64()
                        .or_else(|| input.zip(output).map(|_| reply.input + reply.output)));
                }
                self.signals.push(Signal::RefreshSessionUsage);
                if self.dialect.id == "opencode" && stop == "end_turn" && usage.is_none()
                    && let Some((row, text)) = &self.turn_user && *row + 1 == self.items.len()
                    && let Some(name) = text.strip_prefix('/').and_then(|text| text.split_whitespace().next())
                    && name != "compact"
                {
                    if !self.stop_requested
                        && (self.restoring || self.state.commands.iter().any(|command| command.name == name))
                        && let Some(session) = call.session
                    {
                        self.detached = Some(id);
                        if !self.restoring {
                            self.signals.push(Signal::RecoverOpenCodeReply { id, session, sent_at: call.at });
                        }
                        return;
                    }
                    if !self.stop_requested {
                        self.notice(Level::Warning, format!(
                            "OpenCode 已接收 /{name}，但未返回结果。命令可能仍在执行，请勿重复发送。"
                        ));
                    }
                }
                match stop {
                    "cancelled" => self.finish_turn(at, Ending::Stopped, usage),
                    "refusal" => {
                        self.notice(Level::Warning, format!("{name} 拒绝了这个请求。"));
                        self.finish_turn(at, Ending::Failed, usage);
                    }
                    "max_tokens" | "max_turn_requests" => {
                        self.notice(Level::Warning, format!("{name} 的回复达到上限，已中止。"));
                        self.finish_turn(at, Ending::Failed, usage);
                    }
                    _ => self.finish_turn(at, Ending::Completed, usage),
                }
            }
            "session/set_config_option" => {
                if let Some(config) = config_options(&result["configOptions"]) {
                    self.config = config;
                }
                self.sync_config();
            }
            "session/set_mode" => {
                self.session_mode = call.legacy_value;
            }
            "session/set_model" => {
                if let (Some(models), Some(model)) = (&mut self.legacy_models, call.legacy_value) {
                    models.current = model;
                    self.sync_config();
                }
            }
            _ => {}
        }
        self.settle();
    }

    fn opened(&mut self, result: &Value) {
        // OpenCode 2.4 can advertise the new config default on resume but
        // still use the last message's provider. Explicitly select it once,
        // awaiting the ACP acknowledgement before sending the next prompt.
        if self.dialect.id == "opencode" && self.resume.is_some()
            && let Some(route) = &self.extensions.model_injection
        {
            self.want_model = Some(ModelInfo {
                provider: "dolina".into(),
                id: format!("{}/{}", route.provider_id, route.model_id),
                ..Default::default()
            });
            self.reassert_model = true;
        }
        self.bootstrap = Bootstrap::Ready;
        self.state.provider_session_id.clone_from(&self.session);
        self.state.native_confirmed = true;
        self.state.synced = true;
        if let Some(config) = config_options(&result["configOptions"]) {
            self.config = config;
        }
        self.session_mode = result["modes"]["currentModeId"].as_str().map(str::to_owned);
        let models = &result["models"];
        self.legacy_models = models["currentModelId"].as_str().map(|current| ConfigOption {
            id: "model".into(),
            category: "model".into(),
            current: current.to_owned(),
            options: models["availableModels"].as_array().into_iter().flatten().filter_map(|model| {
                let id = model["modelId"].as_str()?;
                Some((id.to_owned(), model["name"].as_str().unwrap_or(id).to_owned()))
            }).collect(),
        });
        self.sync_config();
    }

    /// After the session opens, it takes messages once its options are Dolina's.
    fn settle(&mut self) {
        if self.bootstrap == Bootstrap::Ready
            && !self.configured
            && !self.calls.values().any(|call| call.config.is_some())
            && self.config_frames(self.next).is_empty()
        {
            self.configured = true;
        }
    }

    fn current(&self, category: &str) -> Option<String> {
        match self.option(category) {
            Some(option) => Some(option.current.clone()),
            None if category == "mode" => self.session_mode.clone(),
            None => None,
        }
    }

    /// Requests that bring the session's options to what Dolina wants, skipping those in flight.
    fn config_frames(&self, first_id: u64) -> Vec<Value> {
        self.frames_for(self.state.mode, self.want_model.as_ref().map(|model| model.id.clone()), self.want_effort, first_id)
    }

    fn frames_for(&self, mode: PermissionMode, model: Option<String>, effort: Option<Effort>, first_id: u64) -> Vec<Value> {
        let Some(session) = &self.session else {
            return vec![];
        };
        let wanted = [
            ("mode", self.dialect.mode_value(mode).map(str::to_owned)),
            ("model", model),
            ("thought_level", effort.map(|effort| effort.as_str().to_owned())),
        ];
        let mut frames = Vec::new();
        for (category, value) in wanted {
            let Some(value) = value else { continue };
            if (!(category == "model" && self.reassert_model) && self.current(category).as_deref() == Some(value.as_str()))
                || self.calls.values().any(|call| call.config.as_deref() == Some(category))
            {
                continue;
            }
            let id = first_id + frames.len() as u64;
            let frame = match self.config.iter().find(|option| option.category == category) {
                Some(option) => request(
                    id,
                    "session/set_config_option",
                    json!({"sessionId":session,"configId":option.id,"value":value}),
                ),
                None if category == "mode" && self.session_mode.is_some() => {
                    request(id, "session/set_mode", json!({"sessionId":session,"modeId":value}))
                }
                None if category == "model" => {
                    request(id, "session/set_model", json!({"sessionId":session,"modelId":value}))
                }
                None => continue,
            };
            frames.push(frame);
        }
        frames
    }

    fn finish_turn(&mut self, at: u64, ending: Ending, usage: Option<ReplyUsage>) {
        self.detached = None;
        if (self.stop_requested || ending == Ending::Stopped)
            && let Some(&row) = self.rows.get(&format!("todos:{}", self.turn))
        {
            self.stopped_plans.insert(self.items[row].id);
        }
        for key in self.pending.keys().cloned().collect::<Vec<_>>() {
            self.resolve(&key, ApprovalOutcome::Cancelled);
        }
        for index in 0..self.items.len() {
            match &mut self.items[index].kind {
                ItemKind::Assistant { streaming, .. } | ItemKind::Reasoning { streaming, .. } if *streaming => {
                    *streaming = false;
                    self.touch(index);
                }
                ItemKind::Tool(tool) if matches!(tool.status, ToolStatus::Running | ToolStatus::Pending)
                    && !self.background_subagents.values().any(|call| call == &tool.call_id) => {
                    tool.status = match ending {
                        // A parent completing is not evidence that a still-open child completed.
                        Ending::Completed if tool.input["dolina_subagent"].is_object() => ToolStatus::Stopped,
                        Ending::Completed => ToolStatus::Done,
                        Ending::Failed => ToolStatus::Failed,
                        Ending::Stopped => ToolStatus::Stopped,
                    };
                    self.touch(index);
                }
                _ => {}
            }
        }
        if let Some(mut live) = self.state.live.take() {
            live.message_finished(at, usage);
            self.state.finish_turn(&self.items, live.summary(at));
        }
        self.state.running = false;
        self.turn_user = None;
        self.last_chunk = None;
        self.signals.push(Signal::FilesChanged);
        if ending == Ending::Completed && !self.stop_requested {
            self.signals.push(Signal::Finished);
        }
        self.stop_requested = false;
        self.cancel_sent = false;
    }

    fn subagent_result(&mut self, params: &Value) {
        let (Some(child), Some(call)) = (params["child"].as_str(), params["call"].as_str()) else { return; };
        if self.background_subagents.get(child).is_none_or(|current| current != call) { return; }
        self.background_subagents.remove(child);
        let key = format!("tool:{call}");
        let Some(mut tool) = self.tool_at(&key) else { return; };
        tool.status = match params["outcome"].as_str() {
            Some("succeeded") => ToolStatus::Done,
            Some("cancelled" | "canceled" | "interrupted" | "aborted") => ToolStatus::Stopped,
            _ => ToolStatus::Failed,
        };
        tool.duration_ms = params["duration_ms"].as_u64();
        if let Some(text) = params["text"].as_str().filter(|text| !text.is_empty()) {
            tool.output = agent_core::text::tail(text.to_owned());
        }
        self.upsert(&key, ItemKind::Tool(tool));
    }

    fn received(&mut self, at: u64, frame: &Value) {
        match (frame["method"].as_str(), frame.get("id")) {
            (Some("dolina/opencode-compaction-unconfirmed"), None) if self.manual_compact.is_some() && self.state.compacting => {
                self.fail_compaction("等待 OpenCode 的原生完成事件超时");
                self.manual_compact = None;
            }
            (Some(method), Some(id)) => self.agent_request(method, id, &frame["params"], at),
            (Some("session/update"), None) => self.update(&frame["params"], at),
            (Some("dolina/gemini-subagent-result"), None) if self.dialect.id == "gemini" => {
                let params = &frame["params"];
                if let Some(id) = params["call"].as_str() {
                    let key = format!("tool:{id}");
                    if let Some(mut tool) = self.tool_at(&key)
                        && tool.input["dolina_subagent"].is_object() && tool.input["subagent_type"] == params["role"]
                        && tool.status == ToolStatus::Done && tool.output.is_empty()
                        && let Some(text) = params["text"].as_str()
                    {
                        tool.output = agent_core::text::tail(text.into());
                        if params["failed"] == true { tool.status = ToolStatus::Failed; }
                        self.upsert(&key, ItemKind::Tool(tool));
                    }
                }
            }
            (Some("dolina/opencode-subagent-result"), None) if self.dialect.id == "opencode" => {
                self.subagent_result(&frame["params"]);
            }
            (Some("dolina/opencode-command-text"), None) => {
                let params = &frame["params"];
                if let Some(call) = self.detached.filter(|call| params["call"].as_u64() == Some(*call))
                    && !self.stop_requested && let Some(delta) = params["text"].as_str()
                {
                    let key = format!("detached:{call}");
                    let prior = self.rows.get(&key).and_then(|row| match &self.items[*row].kind {
                        ItemKind::Assistant { text, .. } => Some(text.as_str()),
                        _ => None,
                    }).unwrap_or("");
                    let text = if params["replace"] == true { delta.to_owned() } else { [prior, delta].concat() };
                    if text != prior {
                        if let Some(live) = &mut self.state.live {
                            live.token_arrived(at);
                            live.add_chars(text.chars().count().saturating_sub(prior.chars().count()));
                        }
                        self.upsert(&key, ItemKind::Assistant { text, streaming: true });
                    }
                }
            }
            (Some("dolina/opencode-command-result"), None) => {
                let params = &frame["params"];
                if let Some(call) = self.detached.filter(|call| params["call"].as_u64() == Some(*call)) {
                    let succeeded = params["outcome"] == "succeeded";
                    if !self.stop_requested && let Some(reply) = params["text"].as_str().filter(|reply| !reply.trim().is_empty())
                    {
                        self.upsert(&format!("detached:{call}"), ItemKind::Assistant { text: reply.into(), streaming: false });
                    }
                    if params["outcome"] == "unconfirmed" {
                        self.notice(Level::Warning, "OpenCode 已收到命令，但未能确认结果。为避免重复执行，没有重发。");
                        if !self.queue.is_empty() {
                            let draft = self.queue.drain(..).map(|queued| queued.text).collect::<Vec<_>>().join("\n\n");
                            self.state.queue.follow_up.clear();
                            self.signals.push(Signal::RestoreDraft(draft));
                        }
                    } else if !succeeded && !self.stop_requested {
                        self.notice(Level::Warning, "OpenCode 的原生命令未成功完成。");
                    }
                    let ending = if self.stop_requested { Ending::Stopped }
                        else if succeeded { Ending::Completed } else { Ending::Failed };
                    self.finish_turn(at, ending, None);
                }
            }
            (Some(_), None) => {}
            (None, Some(id)) => {
                if let Some(id) = id.as_u64() {
                    self.response(at, id, frame);
                }
            }
            (None, None) => {}
        }
    }

    // ---------------------------------------------------------------------
    // Frames Dolina sent
    // ---------------------------------------------------------------------

    fn sent(&mut self, at: u64, frame: &Value) {
        let Some(method) = frame["method"].as_str() else {
            self.answered(frame);
            return;
        };
        let params = &frame["params"];
        if let Some(id) = frame["id"].as_u64() {
            self.next = self.next.max(id.saturating_add(1));
            let config = match method {
                "session/set_config_option" => {
                    let id = params["configId"].as_str().unwrap_or_default();
                    self.config.iter().find(|option| option.id == id).map(|option| option.category.clone())
                }
                "session/set_mode" => Some("mode".into()),
                "session/set_model" => Some("model".into()),
                _ => None,
            };
            let legacy_value = match method {
                "session/set_mode" => params["modeId"].as_str().map(str::to_owned),
                "session/set_model" => params["modelId"].as_str().map(str::to_owned),
                _ => None,
            };
            self.calls.insert(id, Call { method: method.to_owned(), config, legacy_value, at,
                session: params["sessionId"].as_str().map(str::to_owned) });
        }
        match method {
            "initialize" | "authenticate" | "session/new" | "session/resume" | "session/load" => {
                self.bootstrap = Bootstrap::Waiting;
            }
            "session/prompt" if self.dialect.id == "opencode"
                && params["prompt"].as_array().is_some_and(|blocks| blocks.len() == 1 && blocks[0]["text"] == "/compact") => {
                    self.manual_compact = frame["id"].as_u64();
                    self.compaction_before = self.state.context_tokens();
                    self.state.compacting = true;
                }
            "session/prompt" => self.prompt_sent(at, params),
            "session/cancel" => {
                self.cancel_sent = true;
                // A mode reset request can already be in flight before the cancel.
                if self.restoring && !self.stop_requested && self.read_only_mismatch() {
                    self.read_only_notice();
                }
            }
            _ => {}
        }
    }

    fn prompt_sent(&mut self, at: u64, params: &Value) {
        self.manual_compact = None;
        let blocks = params["prompt"].as_array().cloned().unwrap_or_default();
        let text = blocks
            .iter()
            .filter(|block| block["type"] == "text" && block["_meta"][NOTE_META] != true)
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if self.queue.first().is_some_and(|queued| queued.text == text) {
            self.queue.remove(0);
            if !self.state.queue.follow_up.is_empty() {
                self.state.queue.follow_up.remove(0);
            }
        }
        if self.state.title.is_none() {
            self.state.title = Some(agent_core::text::first_line(&text));
        }
        self.turn += 1;
        let row = self.push(ItemKind::User { text: text.clone() });
        self.items[row].sent_at = Some(at);
        self.turn_user = Some((row, text));
        self.dirs_announced = true;
        self.extensions_announced = true;
        self.state.running = true;
        self.state.live = Some(LiveTurn::new(at));
        self.last_chunk = None;
    }

    /// A response to the agent's request went out: the decision it carried is what happened.
    fn answered(&mut self, frame: &Value) {
        let key = frame["id"].to_string();
        self.owed.remove(&key);
        let Some(pending) = self.pending.get(&key) else {
            return;
        };
        let outcome = &frame["result"]["outcome"];
        let kind = outcome["optionId"]
            .as_str()
            .and_then(|chosen| pending.options.iter().find(|(option, _)| option == chosen))
            .map(|(_, kind)| kind.as_str());
        let reason = self.reasons.remove(&key).unwrap_or_default();
        let resolved = match kind {
            Some("allow_once") => ApprovalOutcome::Allowed { always: false, edited: None },
            Some("allow_always") => ApprovalOutcome::Allowed { always: true, edited: None },
            _ if self.stop_requested => ApprovalOutcome::Cancelled,
            _ => ApprovalOutcome::Denied { reason: reason.clone() },
        };
        if matches!(resolved, ApprovalOutcome::Denied { .. }) && !reason.is_empty() {
            // ACP has no field for it: the agent hears why once its turn is over.
            let text = format!("我拒绝了上一步操作，原因：{reason}");
            self.push_queued(text, Vec::new(), Vec::new());
        }
        self.resolve(&key, resolved);
    }

    fn prompt(&self, id: u64, text: &str, references: &[PathBuf], images: &[agent_core::PromptImage]) -> Value {
        let mut blocks = Vec::new();
        if !self.extensions_announced {
            for text in [self.extensions.instructions.as_deref(), self.extensions.skill_instructions.as_deref()].into_iter().flatten() {
                blocks.push(json!({"type":"text","text":text,"_meta":{NOTE_META:true}}));
            }
        }
        if !self.directories && !self.dirs_announced && !self.extra_dirs.is_empty() {
            let dirs = self.extra_dirs.iter().map(|dir| format!("- {}", dir.display())).collect::<Vec<_>>().join("\n");
            blocks.push(json!({
                "type":"text",
                "text":format!("除了工作目录，这次对话还可以使用这些目录：\n{dirs}"),
                "_meta":{NOTE_META:true}
            }));
        }
        blocks.push(json!({"type":"text","text":text}));
        blocks.extend(images.iter().map(|image| json!({"type":"image","mimeType":image.mime_type,"data":image.data})));
        for path in references {
            let name = path.file_name().map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy());
            blocks.push(json!({"type":"resource_link","uri":file_uri(path),"name":name}));
        }
        request(id, "session/prompt", json!({"sessionId":self.session,"prompt":blocks}))
    }

    fn push_queued(&mut self, text: String, references: Vec<PathBuf>, images: Vec<agent_core::PromptImage>) {
        self.next_queued_id += 1;
        self.state.queue.follow_up.push(text.clone());
        self.queue.push(QueuedPrompt { id: self.next_queued_id, text, references, images });
    }

    fn apply_setting(&mut self, option: &ChatOption) {
        match option {
            ChatOption::Mode(mode) => self.state.mode = *mode,
            ChatOption::Model(model) => {
                self.want_effort = None;
                self.state.effort = model.default_effort;
                self.want_model = Some(model.clone());
                self.state.model = Some(model.clone());
            }
            ChatOption::Effort(effort) => {
                self.want_effort = Some(*effort);
                self.state.effort = Some(*effort);
            }
            ChatOption::AutoCompaction(_) => {}
        }
        self.settle();
    }

    fn ready_to_prompt(&self) -> bool {
        self.bootstrap == Bootstrap::Ready && self.configured
    }
}

// ACP has no standard child role. Require a native launcher and its own
// schema, never a role-like argument or a substring in an arbitrary title.
fn native_role<'a>(
    dialect: &str, tool: &Tool, raw: &'a RawTool, refused: Option<&'a str>, displays: &BTreeMap<String, Value>,
) -> Option<&'a str> {
    if tool.call_id.starts_with("mcp_") || tool.name.starts_with("mcp__")
        || !matches!(tool.kind, None | Some(ToolKind::Other | ToolKind::Think))
    {
        return None;
    }
    let name = raw.name.as_deref().filter(|name| !name.is_empty());
    let role = if let Some(role) = &raw.native_role {
        role.as_str()
    } else if dialect == "gemini" {
        // Gemini 0.72 can omit rawInput and report only the exact title.
        if name.is_some_and(|name| name != "invoke_agent") { return None; }
        let title = raw.title.strip_prefix("Delegating to agent '").and_then(|s| s.strip_suffix('\''));
        let invoke = name.is_some() || tool.call_id.starts_with("invoke_agent__");
        title.or_else(|| raw.input["agent_name"].as_str().filter(|r| invoke || displays.contains_key(*r)))
            .or_else(|| refused.filter(|r| (invoke && *r != "invoke_agent") || displays.contains_key(*r)))?
    } else {
        match name.unwrap_or(&raw.title) {
            "subagent" | "Subagent" => raw.input["agent"].as_str().or_else(|| raw.input["subagent_type"].as_str())?,
            "Agent" | "Task" | "agent" | "task" => raw.input["subagent_type"].as_str()?,
            _ => return None,
        }
    };
    let role = role.trim();
    (!role.is_empty() && role.len() <= 256 && !role.chars().any(char::is_control)).then_some(role)
}

/// The tool name and input the existing tool cards know, from the ACP kind.
fn display(tool: &Tool, raw: &RawTool) -> (String, Value) {
    if let Some(call) = code_mode_call(raw) {
        return call;
    }
    let input = &raw.input;
    let path = tool
        .locations
        .first()
        .map(|location| location.path.to_string_lossy().into_owned())
        .or_else(|| ["path", "filePath", "file_path"].iter().find_map(|key| input[key].as_str().map(str::to_owned)))
        .unwrap_or_default();
    let text = |keys: &[&str]| keys.iter().find_map(|key| input[*key].as_str()).unwrap_or(&raw.title).to_owned();
    match tool.kind {
        Some(ToolKind::Execute) => ("bash".into(), json!({"command":text(&["command", "cmd"])})),
        Some(ToolKind::Read) => ("read".into(), json!({"path":path})),
        Some(ToolKind::Search) => ("grep".into(), json!({"pattern":text(&["pattern", "query"]),"path":path})),
        Some(ToolKind::Fetch) => ("webfetch".into(), json!({"url":text(&["url"])})),
        Some(ToolKind::Edit | ToolKind::Delete | ToolKind::Move) => {
            if !tool.diffs.is_empty() && tool.diffs.iter().all(|diff| diff.old_text.is_none()) {
                let diff = &tool.diffs[0];
                ("write".into(), json!({"path":diff.path,"content":diff.new_text}))
            } else if !tool.diffs.is_empty() {
                let edits: Vec<Value> = tool
                    .diffs
                    .iter()
                    .map(|diff| json!({"oldText":diff.old_text.clone().unwrap_or_default(),"newText":diff.new_text}))
                    .collect();
                ("edit".into(), json!({"path":path,"edits":edits}))
            } else if input["content"].is_string() {
                ("write".into(), json!({"path":path,"content":input["content"]}))
            } else {
                ("edit".into(), json!({"path":path}))
            }
        }
        _ => {
            let name = raw.name.clone().filter(|name| !name.is_empty()).unwrap_or_else(|| {
                if raw.title.is_empty() { "tool".into() } else { raw.title.clone() }
            });
            (name, input.clone())
        }
    }
}

/// Gemini sends an MCP call without a name. Its ID reads `mcp_<server>_<tool>__<call>`, and
/// server names may hold underscores, so only a server of this conversation can match.
fn gemini_mcp_name<'a>(call_id: &str, servers: impl Iterator<Item = &'a str>) -> Option<String> {
    let (qualified, _) = call_id.strip_prefix("mcp_")?.rsplit_once("__")?;
    let server = servers.filter(|server| qualified.strip_prefix(*server).is_some_and(|rest| rest.len() > 1 && rest.starts_with('_')))
        .max_by_key(|server| server.len())?;
    Some(format!("mcp__{server}__{}", &qualified[server.len() + 1..]))
}

/// OpenCode's code mode wraps tool calls in one `execute` script. When the
/// script calls a single MCP tool, show that call the way other agents' MCP
/// calls show. Until OpenCode reports the call, its arguments are unknown.
fn code_mode_call(raw: &RawTool) -> Option<(String, Value)> {
    let code = raw.input["code"].as_str().filter(|_| raw.name.as_deref() == Some("execute"))?;
    if !raw.calls.is_empty() {
        // A batch can start members and query them inside one execute script.
        // Its single launch is the transcript anchor, including on replay.
        let call = if let [call] = raw.calls.as_slice() { call } else {
            let mut launches = raw.calls.iter().filter(|c| c["tool"] == "dolina-crew.delegate_tasks");
            let launch = launches.next()?;
            if launches.next().is_some() { return None; }
            launch
        };
        let (server, name) = call["tool"].as_str()?.split_once('.')?;
        return Some((format!("mcp__{server}__{name}"), call["input"].clone()));
    }
    let mut named = code.match_indices("tools[").filter_map(|(start, marker)| {
        let rest = &code[start + marker.len()..];
        let quote = rest.chars().next().filter(|ch| matches!(ch, '\'' | '"'))?;
        let (server, rest) = rest.strip_prefix(quote)?.split_once(quote)?;
        let rest = rest.strip_prefix(']')?;
        let method = rest.strip_prefix('.').or_else(|| {
            let rest = rest.strip_prefix('[')?;
            let quote = rest.chars().next().filter(|ch| matches!(ch, '\'' | '"'))?;
            let (name, suffix) = rest.strip_prefix(quote)?.split_once(quote)?;
            suffix.starts_with(']').then_some(name)
        })?;
        let name: String = method.chars().take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_').collect();
        (!name.is_empty()).then(|| format!("mcp__{server}__{name}"))
    });
    let mut launches = named.clone().filter(|name| name == "mcp__dolina-crew__delegate_tasks");
    if let Some(launch) = launches.next() {
        return launches.next().is_none().then(|| (launch, json!({})));
    }
    let first = named.next()?;
    named.all(|other| other == first).then(|| (first, json!({})))
}

fn paths(tool: &Tool) -> String {
    let mut paths: Vec<String> = tool.diffs.iter().map(|diff| diff.path.to_string_lossy().into_owned()).collect();
    if paths.is_empty() {
        paths = tool.locations.iter().map(|location| location.path.to_string_lossy().into_owned()).collect();
    }
    if paths.is_empty()
        && let Some(path) = tool.input["path"].as_str()
    {
        paths.push(path.to_owned());
    }
    paths.join("\n")
}

pub(crate) fn available_commands(update: &Value) -> Vec<AgentCommand> {
    update["availableCommands"].as_array().into_iter().flatten().filter_map(|command| {
        Some(AgentCommand {
            name: command["name"].as_str()?.to_owned(),
            description: command["description"].as_str().unwrap_or_default().to_owned(),
            hint: command["input"]["hint"].as_str().map(str::to_owned),
        })
    }).collect()
}

impl ChatDriver for AcpDriver {
    fn configure_extensions(&mut self, extensions: &agent_core::ExtensionSet) {
        self.extensions.clone_from(extensions);
        self.extensions_announced = false;
    }

    fn apply(&mut self, record: &Record) {
        match record {
            Record::Launch { resume, cwd, extra_dirs, subagent_display, .. } => {
                self.extensions.subagent_display.clone_from(subagent_display);
                self.resume.clone_from(resume);
                self.cwd.clone_from(cwd);
                self.extra_dirs.clone_from(extra_dirs);
            }
            Record::Start { .. } => {
                self.bootstrap = Bootstrap::Initialize;
                self.configured = false;
                self.calls.clear();
                self.owed.clear();
                self.session = None;
                self.reassert_model = false;
                self.config.clear();
                self.session_mode = None;
                self.legacy_models = None;
                self.load_fallback = false;
                self.startup_error = None;
                self.startup_needs_login = false;
                self.state.native_confirmed = false;
                self.state.synced = false;
            }
            Record::In { at, frame } => self.received(*at, frame),
            Record::Out { at, frame } => self.sent(*at, frame),
            Record::Import { .. } => {}
            Record::Note { level, text, .. } => self.notice(*level, text),
            Record::Queue { text, references, images, .. } => {
                self.push_queued(text.clone(), references.clone(), images.clone());
            }
            Record::CancelQueued { id, .. } => {
                if let Some(index) = self.queue.iter().position(|queued| queued.id == *id) {
                    self.queue.remove(index);
                    self.state.queue.follow_up.remove(index);
                }
            }
            Record::Setting { option, .. } => self.apply_setting(option),
            Record::Answer { request_id, answer, .. } => {
                if let Answer::Approval { choice: ApprovalChoice::Deny, reason, .. } = answer {
                    self.reasons.insert(request_id.clone(), reason.trim().to_owned());
                }
            }
            Record::Interrupt { .. } => {
                if self.state.running || !self.pending.is_empty() {
                    self.stop_requested = true;
                }
                if !self.queue.is_empty() {
                    let text = self.queue.drain(..).map(|queued| queued.text).collect::<Vec<_>>().join("\n\n");
                    self.state.queue.follow_up.clear();
                    self.signals.push(Signal::RestoreDraft(text));
                }
            }
            Record::Exit { at, code, .. } => {
                for (_, call) in std::mem::take(&mut self.background_subagents) {
                    let key = format!("tool:{call}");
                    if let Some(mut tool) = self.tool_at(&key) {
                        tool.status = ToolStatus::Stopped;
                        self.upsert(&key, ItemKind::Tool(tool));
                    }
                }
                if self.state.compacting { self.fail_compaction("OpenCode 已退出"); }
                self.manual_compact = None;
                if self.state.running {
                    let stopped = self.stop_requested;
                    self.finish_turn(*at, Ending::Stopped, None);
                    if !stopped {
                        self.notice(Level::Warning, format!("{} 在回复完成前退出。", self.dialect.name));
                    }
                }
                for key in self.pending.keys().cloned().collect::<Vec<_>>() {
                    self.resolve(&key, ApprovalOutcome::Cancelled);
                }
                if code.is_some()
                    && matches!(
                        self.bootstrap,
                        Bootstrap::Initialize | Bootstrap::Authenticate | Bootstrap::Open | Bootstrap::Waiting
                    )
                {
                    self.fail_start(format!("{} 在会话握手完成前退出（{code:?}）", self.dialect.name));
                } else if self.bootstrap != Bootstrap::Failed {
                    self.bootstrap = Bootstrap::Offline;
                }
                if !self.queue.is_empty() {
                    let text = self.queue.drain(..).map(|queued| queued.text).collect::<Vec<_>>().join("\n\n");
                    self.state.queue.follow_up.clear();
                    self.signals.push(Signal::RestoreDraft(text));
                }
                self.configured = false;
                self.state.native_confirmed = false;
                self.state.synced = true;
                self.calls.clear();
                self.owed.clear();
            }
        }
    }

    fn restore(&mut self, _native: Option<Value>, stages: &[Vec<Record>]) {
        // ACP has no history to read without a process: the local stage logs are the conversation.
        self.restoring = true;
        for stage in stages {
            for record in stage {
                self.apply(record);
            }
            if let Some(last) = stage.last()
                && !matches!(last, Record::Exit { .. })
            {
                self.apply(&Record::Exit { at: last.at(), code: None, stderr: String::new() });
            }
        }
        self.restoring = false;
        self.bootstrap = Bootstrap::Offline;
        self.startup_error = None;
        self.startup_needs_login = false;
        self.state.native_confirmed = false;
        self.state.synced = true;
        self.signals.clear();
    }

    fn due(&self) -> Vec<Value> {
        let mut frames = match self.bootstrap {
            Bootstrap::Initialize => {
                let mut frame = initialize(self.next);
                if self.dialect.id == "opencode" {
                    frame["params"]["clientCapabilities"]["session"] = json!({"compaction":{}});
                }
                vec![frame]
            }
            Bootstrap::Authenticate => {
                vec![request(self.next, "authenticate", json!({"methodId":self.dialect.auth_method}))]
            }
            Bootstrap::Open => {
                let servers = self.extensions.mcp.iter().map(|server|
                    json!({"name":server.name,"command":server.command,"args":server.args,"env":[]})
                ).collect::<Vec<_>>();
                let mut params = json!({"cwd":self.cwd,"mcpServers":servers});
                if self.directories && !self.extra_dirs.is_empty() {
                    params["additionalDirectories"] = json!(self.extra_dirs);
                }
                let method = match &self.resume {
                    None => "session/new",
                    Some(_) if self.can_resume && !self.load_fallback && (self.dialect.prefer_resume || !self.can_load) => {
                        "session/resume"
                    }
                    Some(_) => "session/load",
                };
                if let Some(resume) = &self.resume {
                    params["sessionId"] = json!(resume);
                }
                vec![request(self.next, method, params)]
            }
            Bootstrap::Ready => {
                let mut frames = self.config_frames(self.next);
                if self.configured
                    && frames.is_empty()
                    && !self.state.running
                    && !self.calls.values().any(|call| call.method == "session/prompt")
                    && let Some(queued) = self.queue.first()
                {
                    frames.push(self.prompt(self.next, &queued.text, &queued.references, &queued.images));
                }
                frames
            }
            _ => vec![],
        };
        if self.left_read_only() {
            frames.extend(self.interrupt());
        }
        frames.extend(self.owed.values().cloned());
        frames
    }

    fn ready(&self) -> bool {
        self.ready_to_prompt()
    }
    fn needs_handshake(&self) -> bool {
        true
    }
    fn startup_error(&self) -> Option<&str> {
        self.startup_error.as_deref()
    }
    fn startup_needs_login(&self) -> bool {
        self.startup_needs_login
    }
    fn plan_stopped(&self, id: u64) -> bool {
        self.stopped_plans.contains(&id)
    }
    fn items(&self) -> &[ChatItem] {
        &self.items
    }
    fn state(&self) -> &ChatState {
        &self.state
    }
    fn activity(&self) -> Activity {
        if !self.pending.is_empty() {
            Activity::Waiting
        } else if self.state.running || self.state.compacting {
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
        if !self.ready_to_prompt() {
            return Err(Rejection(
                self.startup_error.clone().unwrap_or_else(|| format!("{} 正在连接，请稍候", self.dialect.name)),
            ));
        }
        if self.state.running {
            return Err(Rejection(format!("{} 正在回复，消息会在本轮结束后发送", self.dialect.name)));
        }
        Ok(vec![self.prompt(self.next, &message.text, &message.references, &message.images)])
    }

    fn queues(&self, _message: &UserMessage) -> bool {
        self.ready_to_prompt() && (self.state.running || !self.queue.is_empty())
    }

    fn cancelable_follow_ups(&self) -> Vec<u64> {
        self.queue.iter().map(|queued| queued.id).collect()
    }

    fn respond(&self, request_id: &str, answer: &Answer) -> Result<Vec<Value>, Rejection> {
        let pending =
            self.pending.get(request_id).filter(|_| !self.stop_requested).ok_or_else(|| Rejection("审批已结束".into()))?;
        let Answer::Approval { choice, edited, .. } = answer else {
            return Err(Rejection("需要审批决定".into()));
        };
        if edited.is_some() {
            return Err(Rejection(format!("{} 的审批不能改写操作", self.dialect.name)));
        }
        let wanted = match choice {
            ApprovalChoice::Allow => "allow_once",
            ApprovalChoice::AllowForSession => "allow_always",
            ApprovalChoice::Deny => "reject_once",
        };
        let outcome = match pending.options.iter().find(|(_, kind)| kind == wanted) {
            Some((option, _)) => json!({"outcome":"selected","optionId":option}),
            None if *choice == ApprovalChoice::Deny => json!({"outcome":"cancelled"}),
            None => return Err(Rejection(format!("{} 没有提供这一审批决定", self.dialect.name))),
        };
        Ok(vec![reply(&pending.id, json!({"outcome":outcome}))])
    }

    fn interrupt(&self) -> Vec<Value> {
        if self.cancel_sent || !(self.state.running || self.state.compacting || !self.pending.is_empty()) {
            return vec![];
        }
        let mut frames: Vec<Value> =
            self.pending.values().map(|pending| reply(&pending.id, json!({"outcome":{"outcome":"cancelled"}}))).collect();
        if let Some(session) = &self.session {
            frames.push(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}}));
        }
        frames
    }

    fn set_option(&self, option: &ChatOption) -> Result<Vec<Value>, Rejection> {
        let name = self.dialect.name;
        let valid = match option {
            ChatOption::Mode(mode) => self.dialect.mode_value(*mode).is_some(),
            ChatOption::Model(model) => {
                let allowed_provider = model.provider == self.dialect.id
                    || (matches!(self.dialect.id, "opencode" | "gemini") && model.provider == "dolina");
                allowed_provider
                    && !model.id.is_empty()
                    && (model.provider == "dolina"
                        || self.option("model").is_none_or(|config| config.options.iter().any(|(value, _)| *value == model.id)))
            }
            ChatOption::Effort(level) => match self.option("thought_level") {
                Some(config) => config.options.iter().any(|(value, _)| value == level.as_str()),
                None => self.state.model.as_ref().is_none_or(|model| model.supported_efforts.contains(level)),
            },
            ChatOption::AutoCompaction(_) => false,
        };
        if !valid {
            return Err(Rejection(format!("{name} 不支持这个选项")));
        }
        if self.bootstrap != Bootstrap::Ready {
            return Ok(vec![]);
        }
        let (mut mode, mut model, mut effort) = (self.state.mode, self.want_model.as_ref().map(|m| m.id.clone()), self.want_effort);
        match option {
            ChatOption::Mode(chosen) => mode = *chosen,
            ChatOption::Model(chosen) => {
                model = Some(chosen.id.clone());
                effort = None;
            }
            ChatOption::Effort(chosen) => effort = Some(*chosen),
            ChatOption::AutoCompaction(_) => {}
        }
        Ok(self.frames_for(mode, model, effort, self.next))
    }

    fn command(&self, command: &SessionCommand) -> Result<Vec<Value>, Rejection> {
        if self.dialect.id != "opencode" || !matches!(command, SessionCommand::Compact { instructions: None }) {
            return Err(Rejection(format!("{} 不支持此压缩操作", self.dialect.name)));
        }
        if !self.ready_to_prompt() || self.state.running || self.state.compacting {
            return Err(Rejection("OpenCode 正在连接或回复，请稍候".into()));
        }
        Ok(vec![request(self.next, "session/prompt", json!({
            "sessionId":self.session, "prompt":[{"type":"text","text":"/compact"}]
        }))])
    }

    fn logged(&self, frame: &Value) -> Option<Value> {
        if frame["method"] == "session/update" {
            let kind = frame["params"]["update"]["sessionUpdate"].as_str().unwrap_or_default();
            if self.bootstrap != Bootstrap::Ready && HISTORY.contains(&kind) {
                return None;
            }
        }
        // ACP has no final message: every delta is needed to rebuild the conversation.
        let mut frame = frame.clone();
        strip_images(&mut frame);
        Some(frame)
    }
}
