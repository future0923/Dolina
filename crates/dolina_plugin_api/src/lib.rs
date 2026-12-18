#![recursion_limit = "256"]
//! Protocol shared by Dolina's trusted Worker host and the development SDK.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub mod ui;
pub mod service;
pub mod tasks;
pub mod task_spec;
pub mod jobs;
pub mod blocks;
pub mod composer;
pub mod points;
pub mod runtime;

pub const API: &str = "1.3";
pub const PROTOCOL: u32 = 1;
pub const MAX_FRAME: usize = 8 * 1024 * 1024;
pub const MAX_IN_FLIGHT: usize = 4;
pub const CAPABILITY_DENIED: i32 = -32001;
pub const INVALID_PARAMS: i32 = -32602;
pub const METHOD_NOT_FOUND: i32 = -32601;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub enum Capability {
    #[serde(rename = "storage:own")]
    Storage,
    #[serde(rename = "settings:own")]
    Settings,
    #[serde(rename = "notifications")]
    Notifications,
    /// Outbound network from inside the sandbox. API ^1.7.
    #[serde(rename = "network")]
    Network,
    /// Running system programs from inside the sandbox. API ^1.7.
    #[serde(rename = "process")]
    Process,
    /// Reading the changes about to be committed or reviewed. API ^1.7.
    #[serde(rename = "changes:read")]
    ChangesRead,
    /// Reading a finished automation run. API ^1.7.
    #[serde(rename = "automation:read")]
    AutomationRead,
}

impl Capability {
    pub const ALL: [Self; 7] = [Self::Storage, Self::Settings, Self::Notifications, Self::Network, Self::Process, Self::ChangesRead, Self::AutomationRead];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Storage => "storage:own",
            Self::Settings => "settings:own",
            Self::Notifications => "notifications",
            Self::Network => "network",
            Self::Process => "process",
            Self::ChangesRead => "changes:read",
            Self::AutomationRead => "automation:read",
        }
    }

    /// Permissions that only Worker API ^1.7 may declare.
    pub const fn since_points(self) -> bool {
        matches!(self, Self::Network | Self::Process | Self::ChangesRead | Self::AutomationRead)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CodeManifest {
    pub manifest_version: u32,
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub version: String,
    pub api: String,
    pub execution: String,
    #[serde(default, deserialize_with = "runtime::optional", skip_serializing_if = "Option::is_none")]
    pub runtime: Option<runtime::NodeRuntime>,
    pub main: String,
    /// Additional local files used by the SDK packer and development watcher.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(default, deserialize_with = "unique_capabilities")]
    pub capabilities: BTreeSet<Capability>,
    #[serde(default)]
    pub contributes: Contributions,
}

/// Existing Worker wire format, including its mandatory JavaScript entry.
pub use CodeManifest as WorkerManifest;

fn unique_capabilities<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeSet<Capability>, D::Error> {
    let list = Vec::<Capability>::deserialize(deserializer)?;
    let count = list.len();
    let unique = list.into_iter().collect::<BTreeSet<_>>();
    if unique.len() != count {
        return Err(serde::de::Error::custom("duplicate Worker capability"));
    }
    Ok(unique)
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Contributions {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jobs: Vec<jobs::Job>,
    #[serde(default)]
    pub commands: Vec<Command>,
    /// The developer host only exposes an observation-only prompt hook.
    #[serde(default)]
    pub hooks: Vec<Hook>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub views: Vec<ui::View>,
    #[serde(default, rename = "statusBarItems", skip_serializing_if = "Vec::is_empty")]
    pub status_bar_items: Vec<ui::StatusItem>,
    #[serde(default, rename = "messageBlocks", skip_serializing_if = "Vec::is_empty")]
    pub message_blocks: Vec<blocks::Block>,
    #[serde(default, rename = "commitMessage", skip_serializing_if = "Option::is_none")]
    pub commit_message: Option<points::CommitMessage>,
    #[serde(default, rename = "reviewProviders", skip_serializing_if = "Vec::is_empty")]
    pub review_providers: Vec<points::Provider>,
    #[serde(default, rename = "handoffTargets", skip_serializing_if = "Vec::is_empty")]
    pub handoff_targets: Vec<points::HandoffTarget>,
    #[serde(default, rename = "automationActions", skip_serializing_if = "Vec::is_empty")]
    pub automation_actions: Vec<points::Provider>,
    #[serde(default, rename = "automationTriggers", skip_serializing_if = "Vec::is_empty")]
    pub automation_triggers: Vec<points::Trigger>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub enum Hook {
    #[serde(rename = "prompt.before")]
    PromptBefore,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
}

pub fn request(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

pub fn success(id: &Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

pub fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

pub fn typescript() -> String {
    let caps = Capability::ALL
        .map(|cap| format!("\"{}\"", cap.name()))
        .join(" | ");
    let ui_api = ui::API;
    let task_api = tasks::API;
    let composer_api = composer::API;
    let points_api = points::API;
    let spec_api = task_spec::API;
    let extended_api = task_spec::EXTENDED_API;
    format!(
        r#"// Generated by dolina --plugin-worker-types; do not edit.
export type Capability = {caps};
export type Json = null | boolean | number | string | Json[] | {{ [key: string]: Json }};
export type Hook = "prompt.before";
export type View = {{ id: string; title: string }} & (
  {{ surface: "sidebarPage" | "composerButton" }} |
  {{ surface: "taskSource"; taskConnection?: "sharedPassword"; task?: TaskSpec }} |
  {{ surface: "composerSource"; taskSource?: string; taskMcp?: {{ server: string; routes: {{ kind: TaskKind; list: string; detail: string; idParam: string }}[] }} }}
);
export type ComposerChoice = {{ id: string; title: string; detail?: string }};
export type ComposerContent = {{ kind: "text"; text: string }} | {{ kind: "image" | "file"; name: string; data: string }};
export type TaskField = {{ id: string; label: string; placeholder?: string; help?: string; required?: boolean; numeric?: boolean }};
export type TaskSpec = {{
  reuseSession?: boolean; writeAuthorization?: "perAction"; connection: TaskField[];
  kinds: {{ id: TaskKind; label: string; aliases: string[]; prompt?: string }}[];
  resolve?: {{ choices: [string,string][]; default: string; build: string; buildLabel: string; duplicateLabel: string }};
  operations?: {{ id: string; fields?: TaskField[]; label: string; kinds: TaskKind[]; statuses?: string[] }}[];
}};
export type TaskKind = string;
export type Task = {{ id: string; kind: TaskKind; title: string; status: string; updated?: string;
  severity?: string; fields?: [string, string][]; sections?: [string, string][]; history?: string[];
  path?: string; resolve?: {{ assignedTo?: string; build?: string; builds?: [string, string][] }};
  screenshots?: {{ id: string; name: string }}[] }};
export type TaskConnection = {{ url: string; account: string; product: string; execution: string; token: boolean; secret: string; allowWrite?: boolean; writeBug?: string; writeId?: string; fields?: Record<string,string> }};
export type McpTaskList = {{ backend: "mcp"; rows: {{ kind: TaskKind; payload: Json }}[] }};
export type McpTaskDetail = {{ backend: "mcp"; payload: Json }};
export type TaskSource = {{
  list(connection: TaskConnection | McpTaskList): Promise<Task[]>;
  get(connection: TaskConnection | McpTaskDetail, task: {{ id: string; kind: TaskKind }}): Promise<Task | {{ issue: "missing" | "denied" | "unknown" }}>;
  lookup?(connection: TaskConnection, query: {{ id: string; kinds: TaskKind[] }}): Promise<(Task | {{ issue: "missing" | "denied" | "unknown" }})[]>;
  image?(connection: TaskConnection, task: {{ id: string; kind: TaskKind; image: string }}): Promise<{{ data: string }}>;
  write?(connection: TaskConnection, task: {{ id: string; kind: TaskKind; note: string; assignedTo?: string; build?: string; operation?: string; fields?: Record<string,string>; resolution?: string; duplicate?: string; status?: string; updated?: string; history?: string[] }}): Promise<void | {{ applied: true }} | {{ rejected: string }}>;
}};
export type Tone = "neutral" | "success" | "warning" | "danger";
export type StatusItem = {{ id: string; title: string; view: string }};
export type StatusValue = {{ text: string; tone: Tone; detail?: string }};
export type MessageBlock = {{ id: string; view: string; title: string }};
export type Changes = {{ project: string; files: {{ path: string; status: string; binary?: boolean }}[]; diff: string; truncated: boolean }};
export type ReviewComment = {{ path: string; line?: number; severity: "error" | "warning" | "info"; text: string }};
export type Handoff = {{ title: string; summary: string; project: string }};
export type AutomationRun = {{ plan: string; project: string; status: "complete" | "failed"; reply: string }};
export type AutomationCheck = {{ plan: string; project: string }};
export type TurnEnd = {{ agent: string; turn: number }};
export type BlockValue = {{ text: string; tree: ViewNode }};
export type ViewUpdate = ViewNode
  | {{ kind: "snapshot"; revision: number; root: ViewNode }}
  | {{ kind: "patch"; base: number; next: number; ops: {{ op: "replace"; key: string; node: ViewNode }}[] }};
export type ViewNode = {{ key?: string }} & ViewComponent;
export type ViewComponent =
  | {{ type: "meter"; label: string; value: string; detail?: string }}
  | {{ type: "split"; left: ViewNode; right: ViewNode; basis?: number; below?: number }}
  | {{ type: "outline"; children: ViewNode[] }}
  | {{ type: "branch"; title: string; action: string; expanded: boolean; children: ViewNode[] }}
  | {{ type: "panel"; children: ViewNode[] }}
  | {{ type: "columns"; basis?: number; children: ViewNode[] }}
  | {{ type: "tabs"; selected: string; items: {{ type: "button"; text: string; action: string; disabled?: boolean }}[] }}
  | {{ type: "table"; headers: string[]; rows: ViewNode[][] }}
  | {{ type: "progress"; id: string; value?: number; max?: number; label?: string }}
  | {{ type: "stack" | "row"; children: ViewNode[] }}
  | {{ type: "list"; items: ViewNode[] }}
  | {{ type: "heading" | "text" | "quote"; text: string }}
  | {{ type: "badge" | "callout"; text: string; tone?: Tone }}
  | {{ type: "button"; text: string; action: string; disabled?: boolean }}
  | {{ type: "listItem"; title: string; detail?: string; badge?: string }}
  | {{ type: "keyValue"; label: string; value: string }}
  | {{ type: "emptyState"; title: string; detail?: string }};
export interface WorkerManifest {{
  manifestVersion: 1;
  id: string;
  name: string;
  description?: string;
  version: string;
  api: "^{API}" | "^{ui_api}" | "^{task_api}" | "^{composer_api}" | "^{points_api}" | "^{spec_api}" | "^{extended_api}";
  execution: "worker";
  /** A host-managed Node range, e.g. ">=24 <27". Omit to keep the legacy runtime policy. */
  runtime?: {{ node: string }};
  main: string;
  files?: string[];
  capabilities?: Capability[];
  contributes?: {{ commands?: {{ id: string; title: string }}[]; hooks?: Hook[]; views?: View[]; statusBarItems?: StatusItem[]; messageBlocks?: MessageBlock[];
    commitMessage?: {{ title: string }}; reviewProviders?: {{ id: string; title: string }}[];
    handoffTargets?: {{ id: string; title: string; description?: string }}[];
    jobs?: {{ id: string; title: string; version: number; schedule: boolean; provider: {{kind: "worker"}}; input: Record<string, unknown> }}[];
    automationActions?: {{ id: string; title: string }}[]; automationTriggers?: {{ id: string; title: string; minutes: number }}[] }};
}}
export type Host = {{
  has(name: string): Promise<boolean>;
  storage: {{ get(key: string): Promise<Json>; set(key: string, value: Json): Promise<void> }};
  settings: {{ get(key: string): Promise<Json> }};
  notifications: {{ show(text: string): Promise<void> }};
}};
export interface Handlers {{
  commands?: Record<string, (args: Json, host: Host) => Json | Promise<Json>>;
  hooks?: Partial<Record<Hook, (event: {{ text: string }}, host: Host) => void | Promise<void>>>;
  views?: Record<string, {{ render(host: Host): ViewUpdate | Promise<ViewUpdate>;
    action?(action: string, host: Host): ViewUpdate | Promise<ViewUpdate> }}>;
  statusBarItems?: Record<string, (host: Host) => StatusValue | null | Promise<StatusValue | null>>;
  messageBlocks?: Record<string, {{
    render(event: TurnEnd, host: Host): BlockValue | null | Promise<BlockValue | null>;
    action?(action: string, event: TurnEnd, host: Host): BlockValue | Promise<BlockValue>;
  }}>;
  taskSources?: Record<string, TaskSource>;
  composerActions?: Record<string, {{
    run?(host: Host): ComposerContent | null | Promise<ComposerContent | null>;
    list?(host: Host): ComposerChoice[] | Promise<ComposerChoice[]>;
    select?(id: string, host: Host): ComposerContent | null | Promise<ComposerContent | null>;
  }}>;
  commitMessage?: (changes: Changes, host: Host) => {{ message: string }} | Promise<{{ message: string }}>;
  reviewProviders?: Record<string, (changes: Changes, host: Host) => {{ comments: ReviewComment[] }} | Promise<{{ comments: ReviewComment[] }}>>;
  handoffTargets?: Record<string, (handoff: Handoff, host: Host) => {{ message: string; url?: string }} | Promise<{{ message: string; url?: string }}>>;
  jobs?: Record<string, Record<"describe" | "start" | "lookup" | "status" | "cancel" | "result", (request: Record<string, unknown>, host: Host) => unknown>>;
  automationActions?: Record<string, (run: AutomationRun, host: Host) => {{ message?: string }} | void | Promise<{{ message?: string }} | void>>;
  automationTriggers?: Record<string, (check: AutomationCheck, host: Host) => {{ fire: boolean; note?: string }} | Promise<{{ fire: boolean; note?: string }}>>;
}}
export function serve(handlers: Handlers): void;
"#
    )
}

fn provider_list(point: &Value, described: bool) -> Value {
    let mut properties = json!({ "id": point["id"].clone(), "title": point["title"].clone() });
    if described { properties["description"] = json!({ "type": "string", "maxLength": 120 }); }
    json!({ "type": "array", "maxItems": points::MAX_PROVIDERS, "items": { "type": "object",
        "additionalProperties": false, "required": ["id", "title"], "properties": properties } })
}

pub fn manifest_schema() -> Value {
    let label = json!({"type":"string","minLength":1,"maxLength":64});
    let kind = json!({"type":"string","pattern":"^[a-z][a-zA-Z0-9_-]{0,31}$","not":{"enum":["constructor","prototype"]}});
    let field=json!({"type":"object","additionalProperties":false,"required":["id","label"],"properties":{
        "id":kind,"label":label,"required":{"type":"boolean"},"numeric":{"type":"boolean"},
        "placeholder":{"type":"string","maxLength":512},"help":{"type":"string","maxLength":1024}}});
    let no_write_controls = json!({"not":{"contains":{"properties":{
        "id":{"enum":["allowWrite","writeId","writeBug"]}
    }}}});
    let task_spec = json!({"type":"object","additionalProperties":false,"required":["connection","kinds"],"properties":{
        "reuseSession":{"type":"boolean"},
        "writeAuthorization":{"const":"perAction"},
        "connection":{"type":"array","minItems":3,"maxItems":13,"items":field},
        "kinds":{"type":"array","minItems":1,"maxItems":16,"items":{"type":"object","additionalProperties":false,
            "required":["id","label","aliases"],"properties":{"id":kind,"label":label,"aliases":{"type":"array","minItems":1,"maxItems":16,"items":label},"prompt":{"type":"string"}}}},
        "resolve":{"type":"object","additionalProperties":false,"required":["choices","default","build","buildLabel","duplicateLabel"],
            "properties":{"choices":{"type":"array","minItems":1,"maxItems":16,"items":{"type":"array","minItems":2,"maxItems":2,"items":label}},
                "default":label,"build":label,"buildLabel":label,"duplicateLabel":label}},
        "operations":{"type":"array","maxItems":16,"items":{"type":"object","additionalProperties":false,
            "required":["id","label","kinds"],"properties":{"id":kind,"label":label,"fields":{"type":"array","maxItems":8,"items":field},
                "kinds":{"type":"array","minItems":1,"maxItems":16,"items":kind},"statuses":{"type":"array","maxItems":32,"items":label}}}}
    },
    "if":{"required":["writeAuthorization"]},
    "then":{"required":["operations"],"properties":{
        "operations":{"minItems":1},"connection":no_write_controls
    }},
    "else":{
        "if":{"required":["operations"],"properties":{"operations":{"minItems":1}}},
        "then":{"properties":{"connection":{"allOf":[
            {"contains":{"properties":{"id":{"const":"allowWrite"}}},"maxContains":1},
            {"contains":{"properties":{"id":{"enum":["writeId","writeBug"]}}},"maxContains":1}
        ]}}},
        "else":{"properties":{"connection":no_write_controls}}
    }});
    let point = json!({
        "id": { "type": "string", "pattern": "^[A-Za-z0-9_-]{1,64}$" },
        "title": { "type": "string", "minLength": 1, "maxLength": 64 }
    });
    let commit = json!({ "type": "object", "additionalProperties": false, "required": ["title"],
        "properties": { "title": point["title"].clone() } });
    let triggers = json!({ "type": "array", "maxItems": points::MAX_PROVIDERS, "items": { "type": "object",
        "additionalProperties": false, "required": ["id", "title", "minutes"], "properties": {
            "id": point["id"].clone(), "title": point["title"].clone(),
            "minutes": { "type": "integer", "minimum": points::MIN_MINUTES, "maximum": 1440 }
        }
    } });
    let older = json!({ "capabilities": { "items": { "enum": Capability::ALL.into_iter().filter(|cap| !cap.since_points()).map(Capability::name).collect::<Vec<_>>() } },
        "contributes": { "properties": { "commitMessage": false, "reviewProviders": { "maxItems": 0 }, "handoffTargets": { "maxItems": 0 },
            "automationActions": { "maxItems": 0 }, "automationTriggers": { "maxItems": 0 } } } });
    let path = r"^(?!\.)(?!.*(?:/\.|//))[^\\/:\x00-\x1f]+(?:/[^\\/:\x00-\x1f]+)*$";
    let tool_id = json!({"type": "string", "pattern": "^[A-Za-z0-9_-]{1,64}$"});
    let task_mcp = json!({
        "type": "object", "additionalProperties": false, "required": ["server", "routes"], "properties": {
            "server": tool_id.clone(),
            "routes": {"type": "array", "minItems": 1, "maxItems": 16, "items": {
                "type": "object", "additionalProperties": false, "required": ["kind","list","detail","idParam"],
                "properties": {"kind": kind, "list": tool_id.clone(),
                    "detail": tool_id.clone(), "idParam": tool_id}
            }}
        }
    });
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Dolina trusted Worker manifest",
        "description": "The host additionally verifies file containment, byte limits, and duplicate command IDs.",
        "type": "object", "additionalProperties": false,
        "required": ["manifestVersion", "id", "name", "version", "api", "execution", "main"],
        "properties": {
            "manifestVersion": { "const": 1 },
            "id": { "type": "string", "maxLength": 64, "pattern": r"^(?!dolina\.)[a-z][a-z0-9-]*(\.[a-z][a-z0-9-]*)+$" },
            "name": { "type": "string", "minLength": 1, "maxLength": 96 },
            "description": { "type": "string", "maxLength": 300 },
            "version": { "type": "string", "pattern": r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?(\+[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$" },
            "api": { "enum": [format!("^{API}"),format!("^{}",ui::API),format!("^{}",tasks::API),format!("^{}",composer::API),format!("^{}",points::API), format!("^{}",task_spec::API),format!("^{}",task_spec::EXTENDED_API)] },
            "execution": { "const": "worker" },
            "runtime": runtime::schema(),
            "main": { "type": "string", "allOf": [{ "pattern": path }, { "pattern": r"\.mjs$" }] },
            "files": { "type": "array", "maxItems": 125, "uniqueItems": true, "items": { "type": "string", "pattern": path } },
            "capabilities": { "type": "array", "uniqueItems": true, "items": { "enum": Capability::ALL.map(Capability::name) } },
            "contributes": { "type": "object", "additionalProperties": false, "properties": {
                "commands": { "type": "array", "maxItems": 32, "items": {
                    "type": "object", "additionalProperties": false, "required": ["id", "title"],
                    "properties": { "id": { "type": "string", "pattern": "^[A-Za-z0-9_-]{1,64}$" },
                                    "title": { "type": "string", "minLength": 1, "maxLength": 128 } }
                } },
                "hooks": { "type": "array", "maxItems": 1, "items": { "const": "prompt.before" } },
                "views": { "type": "array", "maxItems": ui::MAX_VIEWS, "items": { "type": "object", "additionalProperties": false,
                    "required": ["id", "title", "surface"], "properties": {
                       "id": { "type": "string", "pattern": "^[A-Za-z0-9_-]{1,64}$" },
                       "title": { "type": "string", "minLength": 1, "maxLength": 64 },
                       "surface": { "enum": ["sidebarPage", "taskSource", "composerButton", "composerSource"] },
                       "taskSource": { "type": "string", "pattern": "^[A-Za-z0-9_-]{1,64}$" },
                       "taskConnection": { "const": "sharedPassword" },
                       "task": task_spec,
                       "taskMcp": task_mcp
                    }
                } },
                "statusBarItems": { "type": "array", "maxItems": ui::MAX_STATUS_ITEMS, "items": { "type": "object",
                    "additionalProperties": false, "required": ["id", "title", "view"], "properties": {
                        "id": { "type": "string", "pattern": "^[A-Za-z0-9_-]{1,64}$" },
                        "title": { "type": "string", "minLength": 1, "maxLength": 32 },
                        "view": { "type": "string", "pattern": "^[A-Za-z0-9_-]{1,64}$" }
                    }
                } },
                "messageBlocks": { "type": "array", "maxItems": blocks::MAX_BLOCKS, "items": { "type": "object",
                    "additionalProperties": false, "required": ["id", "title", "view"],
                    "properties": {
                        "id": { "type": "string", "pattern": "^[A-Za-z0-9_-]{1,64}$" },
                        "title": { "type": "string", "minLength": 1, "maxLength": 64 },
                        "view": { "type": "string", "pattern": "^[A-Za-z0-9_-]{1,64}$" }
                    }
                } },
                "commitMessage": commit,
                "reviewProviders": provider_list(&point, false),
                "handoffTargets": provider_list(&point, true),
                "jobs": {"type":"array","maxItems":32,"items":{"type":"object","additionalProperties":false,"required":["id","title","version","schedule","provider","input"],"properties":{
                    "id":{"type":"string","pattern":"^[A-Za-z0-9_-]{1,64}$"},"title":{"type":"string","minLength":1,"maxLength":96},"version":{"type":"integer","minimum":1},"schedule":{"type":"boolean"},"provider":{"const":{"kind":"worker"}},"input":{"type":"object"}
                }}},
                "automationActions": provider_list(&point, false),
                "automationTriggers": triggers
            } }
        },
        "allOf": [
            {"if":{"properties":{"api":{"not":{"const":format!("^{}",task_spec::EXTENDED_API)}}}},
             "then":{"properties":{"contributes":{"properties":{
                 "jobs":{"maxItems":0},
                 "views":{"items":{"properties":{"task":{"properties":{"writeAuthorization":false}}}}}
             }}}}},
            {"if":{"properties":{"api":{"not":{"enum":[format!("^{}",task_spec::API),format!("^{}",task_spec::EXTENDED_API)]}}}},
             "then":{"properties":{"contributes":{"properties":{"views":{"items":{"not":{"required":["task"]}}}}}}}},
            { "if": { "properties": { "api": { "const": format!("^{API}") } } },
              "then": { "properties": { "contributes": { "properties": { "views": { "maxItems": 0 }, "statusBarItems": { "maxItems": 0 } } } } } },
            { "if": { "properties": { "api": { "not": { "enum": [format!("^{}",tasks::API), format!("^{}",composer::API), format!("^{}",points::API), format!("^{}",task_spec::API),format!("^{}",task_spec::EXTENDED_API)] } } } },
              "then": { "properties": { "contributes": { "properties": { "messageBlocks": { "maxItems": 0 } } } } } },
            { "if": { "properties": { "api": { "not": { "enum": [format!("^{}",composer::API), format!("^{}",points::API), format!("^{}",task_spec::API),format!("^{}",task_spec::EXTENDED_API)] } } } },
              "then": { "properties": { "contributes": { "properties": { "views": { "items": { "properties": { "surface": { "enum": ["sidebarPage", "taskSource"] } } } } } } } } },
            { "if": { "properties": { "api": { "not": { "enum": [format!("^{}",points::API), format!("^{}",task_spec::API),format!("^{}",task_spec::EXTENDED_API)] } } } },
              "then": { "properties": older } }
        ]
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn checked_in_sdk_types_match_the_protocol() {
        assert_eq!(
            super::typescript(),
            include_str!("../../../sdk/typescript/index.d.ts")
        );
    }

    #[test]
    fn checked_in_worker_schema_matches_the_protocol() {
        let stored = serde_json::from_str::<serde_json::Value>(include_str!(
            "../../../sdk/typescript/worker-manifest.schema.json"
        ))
        .unwrap();
        assert_eq!(super::manifest_schema(), stored);
    }

    #[test]
    fn duplicate_capabilities_are_not_silently_normalized() {
        let input = serde_json::json!({
            "manifestVersion":1, "id":"test.worker", "name":"Worker",
            "version":"1.0.0", "api":"^1.3", "execution":"worker", "main":"main.mjs",
            "capabilities":["storage:own","storage:own"]
        });
        assert!(
            serde_json::from_value::<super::WorkerManifest>(input)
                .unwrap_err()
                .to_string()
                .contains("duplicate Worker capability")
        );
    }
}
