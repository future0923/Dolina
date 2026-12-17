//! The protocol driver: a state machine that turns an agent's frames into
//! chat items, and the user's actions into frames.
//!
//! A driver does no I/O. Everything it knows comes from `apply`, so a live
//! stage and one rebuilt from its log end up the same. The frames it asks for
//! are logged, applied, and written by `StageRunner`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::PermissionMode;
use crate::model::{ApprovalChoice, ChatItem, ItemChange, ItemId, Level, QuestionAnswer};
use crate::state::{Activity, ChatState, Effort, ModelInfo};

/// A terminal result explicitly confirmed by the command executor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandEnd {
    Stopped,
    TimedOut,
}

/// What happened in a stage, in order. A stage log holds these, one per line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "dir", rename_all = "snake_case")]
pub enum Record {
    /// The agent process started.
    Start { at: u64 },
    /// Process launch context for drivers that negotiate the native target over RPC.
    Launch {
        at: u64, resume: Option<String>, cwd: PathBuf, extra_dirs: Vec<PathBuf>,
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        subagent_display: std::collections::BTreeMap<String, Value>,
    },
    /// A stop may precede the server assigning a turn ID.
    Interrupt { at: u64 },
    /// A frame from the agent.
    In { at: u64, frame: Value },
    /// A frame to the agent.
    Out { at: u64, frame: Value },
    /// What the agent's own session already held when the stage opened it.
    Import { at: u64, frame: Value },
    /// Something Dolina says in the conversation.
    Note { at: u64, level: Level, text: String },
    /// A message held by Dolina until the running turn ends.
    Queue { at: u64, text: String, #[serde(default, skip_serializing_if = "Vec::is_empty")] references: Vec<PathBuf>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")] images: Vec<PromptImage> },
    CancelQueued { at: u64, id: u64 },
    /// The user switched an option.
    #[serde(rename = "option")]
    Setting { at: u64, option: ChatOption },
    /// The user answered an approval or a question.
    Answer { at: u64, request_id: String, answer: Answer },
    /// The process ended. `stderr` is the end of its error output.
    Exit { at: u64, code: Option<i32>, stderr: String },
}

impl Record {
    pub fn at(&self) -> u64 {
        match self {
            Record::Start { at }
            | Record::Launch { at, .. }
            | Record::Interrupt { at }
            | Record::In { at, .. }
            | Record::Out { at, .. }
            | Record::Import { at, .. }
            | Record::Note { at, .. }
            | Record::Queue { at, .. }
            | Record::CancelQueued { at, .. }
            | Record::Setting { at, .. }
            | Record::Answer { at, .. }
            | Record::Exit { at, .. } => *at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ChatOption {
    Mode(PermissionMode),
    Model(ModelInfo),
    Effort(Effort),
    AutoCompaction(bool),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Answer {
    /// `edited` replaces the command the agent proposed; `reason` tells it why the user declined.
    Approval { choice: ApprovalChoice, edited: Option<String>, reason: String },
    Question { answer: QuestionAnswer },
}

/// One-off actions on the agent's session.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionCommand {
    /// Summarize older messages to free context.
    Compact { instructions: Option<String> },
    /// Copy the conversation into a new session and continue there.
    Fork,
    ExportHtml,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct UserMessage {
    pub text: String,
    /// During a turn: wait for it to end instead of going into it.
    pub follow_up: bool,
    /// Absolute paths of the files the text refers to with `@`. Agents that take
    /// structured prompts get them as resource links; the text keeps the references.
    pub references: Vec<PathBuf>,
    pub images: Vec<PromptImage>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptImage {
    pub mime_type: String,
    pub data: String,
}

/// Things the window reacts to once, rather than renders.
#[derive(Debug, Clone, PartialEq)]
pub enum Signal {
    Notify(String),
    /// Queued messages taken back by a stop, for the composer.
    RestoreDraft(String),
    /// A tool that can change files finished, or a turn ended.
    FilesChanged,
    /// A turn ended on its own, not stopped by the user.
    Finished,
    /// The agent switched to a native copy. The host must give it a different ID.
    Forked,
    ModelConfirmed,
    Compacted { before: Option<u64>, after: Option<u64>, auto: bool },
    CompactionFailed(String),
    RefreshSessionUsage,
    /// A registered OpenCode command was dispatched but ACP did not follow its turn.
    RecoverOpenCodeReply { id: u64, session: String, sent_at: u64 },
    /// ACP reported the launcher complete while the child is still running.
    RecoverOpenCodeSubagent { call: String, child: String, parent: String, sent_at: u64 },
}

/// Why the stage cannot take an action now, in words for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection(pub String);

impl std::fmt::Display for Rejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Rejection {}

/// What a conversation-local command rule compares. `context` covers the
/// native thread, directory and execution environment and never the command.
/// `argv` is the agent's own argument vector when it supplied one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandScope {
    pub context: String,
    pub command: String,
    pub argv: Option<Vec<String>>,
}

/// The editable submission and, only when different, the exact provider echo.
pub struct ForkPrompt {
    pub text: String,
    pub native: Option<String>,
}

pub trait ChatDriver: Send {
    fn apply(&mut self, record: &Record);
    fn configure_extensions(&mut self, _extensions: &crate::ExtensionSet) {}
    fn wire_frame(&self, _frame: &Value) -> Option<Value> { None }
    fn instructions_available(&self) -> bool { true }
    /// Reconstruct history once, treating native history and local frames as
    /// potentially overlapping sources, not two consecutive conversations.
    fn restore(&mut self, native: Option<Value>, stages: &[Vec<Record>]);
    /// Frames owed to the agent now: settings chosen before it started, state to refresh.
    fn due(&self) -> Vec<Value>;
    /// The process is up and takes messages.
    fn ready(&self) -> bool;
    /// Some protocols must negotiate a native target before accepting the first prompt.
    fn needs_handshake(&self) -> bool { false }
    fn startup_error(&self) -> Option<&str> { None }
    fn startup_needs_login(&self) -> bool { false }
    fn plan_stopped(&self, _id: u64) -> bool { false }
    fn items(&self) -> &[ChatItem];
    /// Exact provider text when validating a native branch against the displayed rows.
    fn native_fork_prompt(&self, _id: ItemId) -> Option<&str> { None }
    fn native_fork_boundary(&self, _id: ItemId) -> Option<&str> { None }
    fn state(&self) -> &ChatState;
    fn activity(&self) -> Activity;
    /// Items added or changed since the last call.
    fn take_changes(&mut self) -> Vec<ItemChange>;
    /// Signals raised since the last call. A replay drops them.
    fn take_signals(&mut self) -> Vec<Signal>;

    fn send(&self, message: &UserMessage) -> Result<Vec<Value>, Rejection>;
    /// The message waits in Dolina, not in the agent, until the running turn ends.
    /// The runner then records it for the driver instead of writing frames.
    fn queues(&self, _message: &UserMessage) -> bool {
        false
    }
    fn cancelable_follow_ups(&self) -> Vec<u64> { Vec::new() }
    fn respond(&self, request_id: &str, answer: &Answer) -> Result<Vec<Value>, Rejection>;
    /// A live command approval that a conversation-local rule may answer.
    fn command_approval_scope(&self, _request_id: &str) -> Option<&CommandScope> { None }
    /// Stop the turn, cancelling what waits for the user.
    fn interrupt(&self) -> Vec<Value>;

    /// Live, single-use capability. Never inferred from a displayed command or PID.
    fn command_handle(&self, _item: ItemId) -> Option<&str> { None }
    fn take_command_stop(&mut self, _item: ItemId, _handle: &str) -> Option<Value> { None }
    fn command_end(&self, _item: ItemId) -> Option<CommandEnd> { None }
    /// Optional private runtime exchange. Neither side is a conversation event.
    fn runtime_reply(&mut self, _frame: &Value, _probe: &mut crate::runtime::SearchProbe) -> Option<Value> { None }
    /// Optional pre-turn exchange, separate from user input and replay.
    fn prepare_runtime(&mut self, _probe: &crate::runtime::SearchProbe) -> Option<Value> { None }
    fn runtime_pending(&self) -> bool { false }
    fn runtime_ack(&mut self, _frame: &Value) -> bool { false }
    fn set_option(&self, option: &ChatOption) -> Result<Vec<Value>, Rejection>;
    fn command(&self, command: &SessionCommand) -> Result<Vec<Value>, Rejection>;

    /// What of an incoming frame the log keeps, or None. It must replay to the same
    /// items and state, even if the process stops before sending a final frame.
    fn logged(&self, frame: &Value) -> Option<Value>;

    fn item(&self, id: ItemId) -> Option<&ChatItem> {
        let items = self.items();
        items.binary_search_by_key(&id, |item| item.id).ok().map(|index| &items[index])
    }
}
