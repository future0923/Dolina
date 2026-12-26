//! Wire types for `pi --mode rpc`.
//!
//! Field names follow pi's JSON exactly. Data the UI does not use yet stays
//! as `serde_json::Value`, so newer pi releases keep parsing.

pub use agent_core::{
    ContextUsage, Effort as ThinkingLevel, ModelCost, ModelInfo as Model, Queue as QueueContents, Stats as SessionStats,
    TokenTotals,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

// ---------------------------------------------------------------------------
// Commands (stdin)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StreamingBehavior {
    Steer,
    FollowUp,
}

/// An image attached to a prompt, serialized as `{"type":"image","data":..,"mimeType":..}`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename = "image")]
pub struct ImageContent {
    pub data: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    Prompt {
        message: String,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageContent>,
        #[serde(rename = "streamingBehavior", skip_serializing_if = "Option::is_none")]
        streaming_behavior: Option<StreamingBehavior>,
    },
    Steer {
        message: String,
    },
    FollowUp {
        message: String,
    },
    Abort,
    ClearQueue,
    NewSession,
    GetState,
    GetMessages,
    SetModel {
        provider: String,
        #[serde(rename = "modelId")]
        model_id: String,
    },
    GetAvailableModels,
    SetThinkingLevel {
        level: ThinkingLevel,
    },
    Compact {
        #[serde(rename = "customInstructions", skip_serializing_if = "Option::is_none")]
        custom_instructions: Option<String>,
    },
    SetAutoCompaction {
        enabled: bool,
    },
    ExportHtml,
    Clone,
    SwitchSession {
        #[serde(rename = "sessionPath")]
        session_path: String,
    },
    GetSessionStats,
    SetSessionName {
        name: String,
    },
    GetCommands,
}

/// The answer to an `extension_ui_request` dialog.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum UiAnswer {
    Value { value: String },
    Confirmed { confirmed: bool },
    Cancelled { cancelled: bool },
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename = "extension_ui_response")]
pub struct ExtensionUiResponse {
    pub id: String,
    #[serde(flatten)]
    pub answer: UiAnswer,
}

// ---------------------------------------------------------------------------
// Responses (stdout)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct Response {
    pub id: Option<String>,
    pub command: String,
    pub success: bool,
    #[serde(default)]
    pub data: Value,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AvailableModels {
    pub models: Vec<Model>,
}

pub(crate) fn available_commands(data: &Value, include_project: bool) -> Option<Vec<agent_core::AgentCommand>> {
    Some(data.get("commands")?.as_array()?.iter().filter_map(|entry| {
        if !include_project && entry["sourceInfo"]["scope"].as_str() == Some("project") {
            return None;
        }
        let name = entry.get("name")?.as_str()?;
        if name.is_empty() || name == "dolina-approval" || name.contains(|ch: char| ch.is_whitespace() || ch == '/') {
            return None;
        }
        Some(agent_core::AgentCommand {
            name: name.to_owned(),
            description: entry.get("description").and_then(Value::as_str).unwrap_or_default().to_owned(),
            hint: None,
        })
    }).collect())
}

pub fn display_skill_prompt(text: &str) -> Option<String> {
    let (header, body) = text.strip_prefix("<skill name=\"")?.split_once('\n')?;
    let (name, location) = header.strip_suffix("\">")?.split_once("\" location=\"")?;
    if name.is_empty() || location.is_empty() || name.contains(|ch: char| ch.is_whitespace() || matches!(ch, '/' | '"'))
        || !body.starts_with("References are relative to ")
    {
        return None;
    }
    let (_, suffix) = body.split_once("\n</skill>")?;
    if suffix.is_empty() {
        return Some(format!("/skill:{name}"));
    }
    let args = suffix.strip_prefix("\n\n")?;
    Some(format!("/skill:{name} {args}"))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionState {
    pub model: Option<Model>,
    pub thinking_level: ThinkingLevel,
    pub is_streaming: bool,
    #[serde(default)]
    pub is_compacting: bool,
    pub session_file: Option<String>,
    pub session_id: String,
    pub session_name: Option<String>,
    #[serde(default = "default_true")]
    pub auto_compaction_enabled: bool,
    #[serde(default)]
    pub message_count: u64,
    #[serde(default)]
    pub pending_message_count: u64,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
pub struct Messages {
    pub messages: Vec<AgentMessage>,
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type")]
pub enum ContentBlock {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "thinking")]
    Thinking {
        #[serde(default)]
        thinking: String,
    },
    #[serde(rename = "toolCall")]
    ToolCall {
        id: String,
        name: String,
        #[serde(default)]
        arguments: Value,
    },
    #[serde(rename = "image")]
    Image {
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum MessageContent {
    Text(String),
    Blocks(Vec<ContentBlock>),
}

impl Default for MessageContent {
    fn default() -> Self {
        MessageContent::Blocks(Vec::new())
    }
}

impl MessageContent {
    /// All text blocks joined by newlines.
    pub fn plain_text(&self) -> String {
        match self {
            MessageContent::Text(text) => text.clone(),
            MessageContent::Blocks(blocks) => blocks
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }

    pub fn blocks(&self) -> &[ContentBlock] {
        match self {
            MessageContent::Text(_) => &[],
            MessageContent::Blocks(blocks) => blocks,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
    #[serde(default)]
    pub total_tokens: u64,
}

/// One `AgentMessage`. Role-specific fields are optional so every role,
/// including roles added by extensions, parses into the same shape.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentMessage {
    pub role: String,
    #[serde(default)]
    pub content: MessageContent,
    /// Unix milliseconds.
    pub timestamp: Option<u64>,
    // assistant
    pub usage: Option<Usage>,
    pub stop_reason: Option<String>,
    pub error_message: Option<String>,
    // toolResult
    #[serde(default)]
    pub details: Value,
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub is_error: bool,
    pub duration_ms: Option<u64>,
    // bashExecution
    pub command: Option<String>,
    pub output: Option<String>,
    pub exit_code: Option<i64>,
    // branchSummary and compactionSummary
    pub summary: Option<String>,
}

// ---------------------------------------------------------------------------
// Events (stdout)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AssistantMessageEvent {
    TextDelta {
        #[serde(rename = "contentIndex")]
        content_index: usize,
        delta: String,
    },
    TextEnd {
        #[serde(rename = "contentIndex")]
        content_index: usize,
        content: String,
    },
    ThinkingDelta {
        #[serde(rename = "contentIndex")]
        content_index: usize,
        delta: String,
    },
    ThinkingEnd {
        #[serde(rename = "contentIndex")]
        content_index: usize,
        content: String,
    },
    #[serde(rename = "toolcall_start")]
    ToolCallStart {
        #[serde(rename = "contentIndex")]
        content_index: usize,
        id: String,
        #[serde(rename = "toolName")]
        tool_name: String,
    },
    /// `text_start`, `thinking_start`, `toolcall_delta`, `toolcall_end`, and
    /// anything newer. The final `message_end` carries the complete content.
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ToolResult {
    #[serde(default)]
    pub content: MessageContent,
    #[serde(default)]
    pub details: Value,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    AgentStart,
    AgentEnd {
        #[serde(default, rename = "willRetry")]
        will_retry: bool,
    },
    AgentSettled {
        #[serde(default)]
        aborted: bool,
    },
    TurnStart,
    TurnEnd,
    MessageStart {
        message: AgentMessage,
    },
    MessageUpdate {
        usage: Option<Usage>,
        #[serde(rename = "assistantMessageEvent")]
        event: AssistantMessageEvent,
    },
    MessageEnd {
        message: AgentMessage,
    },
    ToolExecutionStart {
        #[serde(rename = "toolCallId")]
        tool_call_id: String,
        #[serde(rename = "toolName")]
        tool_name: String,
        #[serde(default)]
        args: Value,
    },
    ToolExecutionUpdate {
        #[serde(rename = "toolCallId")]
        tool_call_id: String,
        #[serde(rename = "partialResult")]
        partial_result: Option<ToolResult>,
    },
    ToolExecutionEnd {
        #[serde(rename = "toolCallId")]
        tool_call_id: String,
        #[serde(rename = "toolName")]
        tool_name: String,
        result: Option<ToolResult>,
        #[serde(default, rename = "isError")]
        is_error: bool,
        #[serde(rename = "durationMs")]
        duration_ms: Option<u64>,
    },
    QueueUpdate {
        #[serde(default)]
        steering: Vec<String>,
        #[serde(default, rename = "followUp")]
        follow_up: Vec<String>,
    },
    SessionInfoChanged {
        name: Option<String>,
    },
    ThinkingLevelChanged {
        level: ThinkingLevel,
    },
    CompactionStart {
        reason: String,
    },
    CompactionEnd {
        #[serde(default)]
        aborted: bool,
        #[serde(rename = "errorMessage")]
        error_message: Option<String>,
    },
    AutoRetryStart {
        attempt: u32,
        #[serde(rename = "maxAttempts")]
        max_attempts: u32,
        #[serde(rename = "errorMessage")]
        error_message: Option<String>,
    },
    AutoRetryEnd {
        success: bool,
        #[serde(rename = "finalError")]
        final_error: Option<String>,
    },
    ExtensionError {
        #[serde(rename = "extensionPath")]
        extension_path: String,
        error: String,
    },
}

/// A request from an extension calling `ctx.ui.*`.
#[derive(Debug, Clone, Deserialize)]
pub struct ExtensionUiRequest {
    pub id: String,
    pub method: String,
    pub title: Option<String>,
    pub message: Option<String>,
    #[serde(default)]
    pub options: Vec<String>,
    pub placeholder: Option<String>,
    pub prefill: Option<String>,
    #[serde(rename = "notifyType")]
    pub notify_type: Option<String>,
    #[serde(rename = "statusKey")]
    pub status_key: Option<String>,
    #[serde(rename = "statusText")]
    pub status_text: Option<String>,
    pub timeout: Option<u64>,
}

impl ExtensionUiRequest {
    /// Dialog methods block pi until a response arrives. The rest are fire-and-forget.
    pub fn expects_response(&self) -> bool {
        matches!(self.method.as_str(), "select" | "confirm" | "input" | "editor")
    }
}

/// One line pi writes to stdout.
#[derive(Debug, Clone)]
pub enum Frame {
    Response(Response),
    Event(Event),
    /// A request from an extension calling `ctx.ui.*`.
    UiRequest(ExtensionUiRequest),
    /// A record this crate does not model.
    Unknown(Value),
}

pub fn parse_frame(value: &Value) -> Frame {
    let kind = value.get("type").and_then(Value::as_str).unwrap_or_default();
    let parsed = match kind {
        "response" => Response::deserialize(value).map(Frame::Response),
        "extension_ui_request" => ExtensionUiRequest::deserialize(value).map(Frame::UiRequest),
        _ => Event::deserialize(value).map(Frame::Event),
    };
    parsed.unwrap_or_else(|_| Frame::Unknown(value.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Frame {
        parse_frame(&serde_json::from_str(line).unwrap())
    }

    #[test]
    fn global_commands_exclude_the_probe_directories_project_resources() {
        let data = serde_json::json!({ "commands": [
            { "name": "skill:user-check", "sourceInfo": { "scope": "user" } },
            { "name": "skill:project-check", "sourceInfo": { "scope": "project" } },
            { "name": "dolina-approval", "source": "extension" }
        ] });
        let names = |include_project| available_commands(&data, include_project).unwrap()
            .into_iter().map(|command| command.name).collect::<Vec<_>>();
        assert_eq!(names(false), ["skill:user-check"]);
        assert_eq!(names(true), ["skill:user-check", "skill:project-check"]);
    }

    #[test]
    fn display_skill_prompt_preserves_the_argument_and_ignores_plain_text() {
        let expanded = "<skill name=\"diff-review\" location=\"/fixtures/SKILL.md\">\nReferences are relative to /fixtures.\n\nCheck the file.\n</skill>";
        assert_eq!(display_skill_prompt(expanded).as_deref(), Some("/skill:diff-review"));
        assert_eq!(display_skill_prompt(&format!("{expanded}\n\nsrc/main.rs")).as_deref(), Some("/skill:diff-review src/main.rs"));
        assert_eq!(display_skill_prompt("/skill:diff-review src/main.rs"), None);
        assert_eq!(display_skill_prompt("<skill name=\"diff-review\" location=\"/fixtures/SKILL.md\">\nUser text.\n</skill>"), None);
    }

    #[test]
    fn serializes_commands_like_pi_docs() {
        let prompt = Command::Prompt {
            message: "hi".into(),
            images: vec![ImageContent { data: "AA==".into(), mime_type: "image/png".into() }],
            streaming_behavior: Some(StreamingBehavior::FollowUp),
        };
        assert_eq!(
            serde_json::to_string(&prompt).unwrap(),
            r#"{"type":"prompt","message":"hi","images":[{"type":"image","data":"AA==","mimeType":"image/png"}],"streamingBehavior":"followUp"}"#
        );
        let model = Command::SetModel { provider: "anthropic".into(), model_id: "m".into() };
        assert_eq!(
            serde_json::to_string(&model).unwrap(),
            r#"{"type":"set_model","provider":"anthropic","modelId":"m"}"#
        );
        let answer = ExtensionUiResponse { id: "u1".into(), answer: UiAnswer::Confirmed { confirmed: true } };
        assert_eq!(
            serde_json::to_string(&answer).unwrap(),
            r#"{"type":"extension_ui_response","id":"u1","confirmed":true}"#
        );
    }

    #[test]
    fn parses_stream_events() {
        let line = r#"{"type":"message_update","usage":{"input":1,"output":2,"cacheRead":0,"cacheWrite":0,"totalTokens":3,"cost":{"total":0}},"assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"He"}}"#;
        let Frame::Event(Event::MessageUpdate { event, .. }) = parse(line) else {
            panic!("expected message_update");
        };
        assert!(matches!(event, AssistantMessageEvent::TextDelta { delta, .. } if delta == "He"));

        let line = r#"{"type":"tool_execution_end","toolCallId":"c1","toolName":"bash","result":{"content":[{"type":"text","text":"ok"}],"details":{}},"isError":false}"#;
        assert!(matches!(parse(line), Frame::Event(Event::ToolExecutionEnd { .. })));

        let line = r#"{"type":"something_new","x":1}"#;
        assert!(matches!(parse(line), Frame::Unknown(_)));

        let line = r#"{"type":"response","id":"p1","command":"prompt","success":true,"data":{"disposition":"started"}}"#;
        assert!(matches!(parse(line), Frame::Response(Response { success: true, .. })));
    }
}
