//! Protocol shared by Peregrine's trusted Worker host and the development SDK.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub mod ui;
pub mod tasks;
pub mod blocks;
pub mod composer;
pub mod points;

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
pub struct WorkerManifest {
    pub manifest_version: u32,
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub version: String,
    pub api: String,
    pub execution: String,
    pub main: String,
    /// Additional local files used by the SDK packer and development watcher.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(default, deserialize_with = "unique_capabilities")]
    pub capabilities: BTreeSet<Capability>,
    #[serde(default)]
    pub contributes: Contributions,
}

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
    format!(
        r#"// Generated by peregrine --plugin-worker-types; do not edit.
export type Capability = {caps};
export type Json = null | boolean | number | string | Json[] | {{ [key: string]: Json }};
export type Hook = "prompt.before";
export type View = {{ id: string; title: string }} & (
  {{ surface: "sidebarPage" | "composerButton" }} |
  {{ surface: "taskSource"; taskConnection?: "sharedPassword" }} |
  {{ surface: "composerSource"; taskSource?: string; taskMcp?: {{ server: string; routes: {{ kind: "bug" | "task" | "story"; list: string; detail: string; idParam: string }}[] }} }}
);
export type ComposerChoice = {{ id: string; title: string; detail?: string }};
export type ComposerContent = {{ kind: "text"; text: string }} | {{ kind: "image" | "file"; name: string; data: string }};
export type TaskKind = "bug" | "task" | "story";
export type Task = {{ id: string; kind: TaskKind; title: string; status: string; updated?: string;
  severity?: string; fields?: [string, string][]; sections?: [string, string][]; history?: string[];
  path?: string; resolve?: {{ assignedTo?: string; build?: string; builds?: [string, string][] }};
  screenshots?: {{ id: string; name: string }}[] }};
export type TaskConnection = {{ url: string; account: string; product: string; execution: string; token: boolean; secret: string; allowWrite?: boolean; writeBug?: string }};
export type McpTaskList = {{ backend: "mcp"; rows: {{ kind: TaskKind; payload: Json }}[] }};
export type McpTaskDetail = {{ backend: "mcp"; payload: Json }};
export type TaskSource = {{
  list(connection: TaskConnection | McpTaskList): Promise<Task[]>;
  get(connection: TaskConnection | McpTaskDetail, task: {{ id: string; kind: TaskKind }}): Promise<Task | {{ issue: "missing" | "denied" | "unknown" }}>;
  lookup?(connection: TaskConnection, query: {{ id: string; kinds: TaskKind[] }}): Promise<(Task | {{ issue: "missing" | "denied" | "unknown" }})[]>;
  image?(connection: TaskConnection, task: {{ id: string; kind: TaskKind; image: string }}): Promise<{{ data: string }}>;
  write?(connection: TaskConnection, task: {{ id: string; kind: TaskKind; note: string; assignedTo?: string; build?: string; operation?: "comment" | "resolve" | "activate"; resolution?: string; duplicate?: string; status?: string; updated?: string }}): Promise<void | {{ applied: true }} | {{ rejected: string }}>;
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
export type ViewNode =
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
  api: "^{API}" | "^{ui_api}" | "^{task_api}" | "^{composer_api}" | "^{points_api}";
  execution: "worker";
  main: string;
  files?: string[];
  capabilities?: Capability[];
  contributes?: {{ commands?: {{ id: string; title: string }}[]; hooks?: Hook[]; views?: View[]; statusBarItems?: StatusItem[]; messageBlocks?: MessageBlock[];
    commitMessage?: {{ title: string }}; reviewProviders?: {{ id: string; title: string }}[];
    handoffTargets?: {{ id: string; title: string; description?: string }}[];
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
  views?: Record<string, {{ render(host: Host): ViewNode | Promise<ViewNode>;
    action?(action: string, host: Host): ViewNode | Promise<ViewNode> }}>;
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
            "routes": {"type": "array", "minItems": 1, "maxItems": 3, "items": {
                "type": "object", "additionalProperties": false, "required": ["kind","list","detail","idParam"],
                "properties": {"kind": {"enum": ["bug","task","story"]}, "list": tool_id.clone(),
                    "detail": tool_id.clone(), "idParam": tool_id}
            }}
        }
    });
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Peregrine trusted Worker manifest",
        "description": "The host additionally verifies file containment, byte limits, and duplicate command IDs.",
        "type": "object", "additionalProperties": false,
        "required": ["manifestVersion", "id", "name", "version", "api", "execution", "main"],
        "properties": {
            "manifestVersion": { "const": 1 },
            "id": { "type": "string", "maxLength": 64, "pattern": r"^(?!peregrine\.)[a-z][a-z0-9-]*(\.[a-z][a-z0-9-]*)+$" },
            "name": { "type": "string", "minLength": 1, "maxLength": 96 },
            "description": { "type": "string", "maxLength": 300 },
            "version": { "type": "string", "pattern": r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?(\+[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$" },
            "api": { "enum": [format!("^{API}"),format!("^{}",ui::API),format!("^{}",tasks::API),format!("^{}",composer::API),format!("^{}",points::API)] },
            "execution": { "const": "worker" },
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
                "automationActions": provider_list(&point, false),
                "automationTriggers": triggers
            } }
        },
        "allOf": [
            { "if": { "properties": { "api": { "const": format!("^{API}") } } },
              "then": { "properties": { "contributes": { "properties": { "views": { "maxItems": 0 }, "statusBarItems": { "maxItems": 0 } } } } } },
            { "if": { "properties": { "api": { "not": { "enum": [format!("^{}",tasks::API), format!("^{}",composer::API), format!("^{}",points::API)] } } } },
              "then": { "properties": { "contributes": { "properties": { "messageBlocks": { "maxItems": 0 } } } } } },
            { "if": { "properties": { "api": { "not": { "enum": [format!("^{}",composer::API), format!("^{}",points::API)] } } } },
              "then": { "properties": { "contributes": { "properties": { "views": { "items": { "properties": { "surface": { "enum": ["sidebarPage", "taskSource"] } } } } } } } } },
            { "if": { "properties": { "api": { "not": { "const": format!("^{}",points::API) } } } },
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
