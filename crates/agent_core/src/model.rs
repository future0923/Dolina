//! The conversation as the window shows it, whichever agent is behind it.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub type ItemId = u64;

/// One entry in the conversation. Ids increase in the order items appear and
/// never change; `revision` grows with every change to the item.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatItem {
    pub id: ItemId,
    pub revision: u64,
    pub sent_at: Option<u64>,
    pub kind: ItemKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ItemKind {
    User { text: String },
    Assistant { text: String, streaming: bool },
    Reasoning { text: String, streaming: bool },
    Tool(Tool),
    /// Something the agent asks the user: a choice, a yes or no, or text to enter.
    Question(Question),
    /// The agent's plan for the turn. Each report replaces the whole list.
    Todos(Vec<Todo>),
    Notice { level: Level, text: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Todo {
    pub text: String,
    pub status: TodoStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TodoStatus {
    Pending,
    InProgress,
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    /// The model is still writing the call.
    Pending,
    Running,
    AwaitingApproval,
    Done,
    Failed,
    Denied,
    Stopped,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub call_id: String,
    pub name: String,
    pub input: Value,
    pub output: String,
    pub status: ToolStatus,
    pub duration_ms: Option<u64>,
    /// What the call does, where the agent says so (ACP's tool kind).
    pub kind: Option<ToolKind>,
    /// Files the call touches, as the agent reports them.
    pub locations: Vec<ToolLocation>,
    /// File changes the call proposes or made.
    pub diffs: Vec<FileDiff>,
    /// The approval request waiting for the user, while it waits.
    pub approval_request: Option<String>,
    /// Native prompts may restrict the decisions or disallow rewriting the action.
    /// None retains the original Pi command-approval behavior.
    pub approval_prompt: Option<ApprovalPrompt>,
    /// How the user answered the approval request, once they did.
    pub approval: Option<ApprovalOutcome>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    Other,
}

impl ToolKind {
    /// Whether a call of this kind changes files.
    pub fn writes(self) -> bool {
        matches!(self, ToolKind::Edit | ToolKind::Delete | ToolKind::Move)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolLocation {
    pub path: PathBuf,
    pub line: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub path: PathBuf,
    /// None for a new file.
    pub old_text: Option<String>,
    pub new_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalPrompt {
    pub title: String,
    pub target: String,
    pub detail: String,
    pub choices: Vec<ApprovalChoice>,
    /// Some native requests offer cancel rather than decline-and-continue.
    pub denial_stops_turn: bool,
    /// An extra-permissions grant is scoped to the turn, not one command.
    pub allow_for_turn: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalOutcome {
    Allowed { always: bool, edited: Option<String> },
    Denied { reason: String },
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalChoice {
    Allow,
    AllowForSession,
    Deny,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestionKind {
    Select,
    Confirm,
    Input,
    Editor,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    pub request_id: String,
    pub kind: QuestionKind,
    pub title: String,
    pub message: Option<String>,
    pub options: Vec<String>,
    pub placeholder: Option<String>,
    pub prefill: Option<String>,
    /// The agent answers for the user after this long.
    pub timeout_ms: Option<u64>,
    pub answer: Option<QuestionAnswer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum QuestionAnswer {
    /// One of the options of a `Select`.
    Chosen(String),
    Confirmed(bool),
    /// The text of an `Input` or `Editor`.
    Entered(String),
    Skipped,
    Cancelled,
    TimedOut,
}

/// What changed in the item list since the window last looked. Items are only ever appended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemChange {
    Added(ItemId),
    Updated(ItemId),
}
