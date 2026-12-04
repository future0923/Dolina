//! Wire types for `pi --mode rpc`.
//!
//! Field names follow pi's JSON exactly. Data the UI does not use yet stays
//! as `serde_json::Value`, so newer pi releases keep parsing.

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingLevel {
    Off,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ThinkingLevel {
    pub const ALL: [ThinkingLevel; 7] = [
        ThinkingLevel::Off,
        ThinkingLevel::Minimal,
        ThinkingLevel::Low,
        ThinkingLevel::Medium,
        ThinkingLevel::High,
        ThinkingLevel::Xhigh,
        ThinkingLevel::Max,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ThinkingLevel::Off => "off",
            ThinkingLevel::Minimal => "minimal",
            ThinkingLevel::Low => "low",
            ThinkingLevel::Medium => "medium",
            ThinkingLevel::High => "high",
            ThinkingLevel::Xhigh => "xhigh",
            ThinkingLevel::Max => "max",
        }
    }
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

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub context_window: u64,
    /// US dollars per million tokens.
    #[serde(default)]
    pub cost: ModelCost,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCost {
    #[serde(default)]
    pub input: f64,
    #[serde(default)]
    pub output: f64,
    #[serde(default)]
    pub cache_read: f64,
    #[serde(default)]
    pub cache_write: f64,
}

impl Model {
    /// pi reports a placeholder with provider `unknown` when no model is configured.
    pub fn is_configured(&self) -> bool {
        !self.provider.is_empty() && self.provider != "unknown"
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct AvailableModels {
    pub models: Vec<Model>,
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

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsage {
    pub tokens: Option<u64>,
    #[serde(default)]
    pub context_window: u64,
    pub percent: Option<f64>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenTotals {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
    #[serde(default)]
    pub total: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStats {
    pub session_file: Option<String>,
    #[serde(default)]
    pub user_messages: u64,
    #[serde(default)]
    pub assistant_messages: u64,
    #[serde(default)]
    pub tool_calls: u64,
    #[serde(default)]
    pub tokens: TokenTotals,
    #[serde(default)]
    pub cost: f64,
    pub context_usage: Option<ContextUsage>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct QueueContents {
    #[serde(default)]
    pub steering: Vec<String>,
    #[serde(default, rename = "followUp")]
    pub follow_up: Vec<String>,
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

/// Everything pi pushes to the client besides command responses.
#[derive(Debug, Clone)]
pub enum Incoming {
    Event(Event),
    UiRequest(ExtensionUiRequest),
    /// A stdout record this client does not model.
    Unknown(Value),
    /// One stderr line. pi writes warnings and diagnostics there.
    Log(String),
    /// The process exited. Nothing follows.
    Exited(Option<i32>),
}

pub(crate) enum Record {
    Response(Response),
    Incoming(Incoming),
}

pub(crate) fn parse_record(line: &str) -> Result<Record, serde_json::Error> {
    let value: Value = serde_json::from_str(line)?;
    let kind = value.get("type").and_then(Value::as_str).unwrap_or_default();
    let record = match kind {
        "response" => Record::Response(serde_json::from_value(value)?),
        "extension_ui_request" => Record::Incoming(Incoming::UiRequest(serde_json::from_value(value)?)),
        _ => match Event::deserialize(&value) {
            Ok(event) => Record::Incoming(Incoming::Event(event)),
            Err(_) => Record::Incoming(Incoming::Unknown(value)),
        },
    };
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let Ok(Record::Incoming(Incoming::Event(Event::MessageUpdate { event, .. }))) = parse_record(line) else {
            panic!("expected message_update");
        };
        assert!(matches!(event, AssistantMessageEvent::TextDelta { delta, .. } if delta == "He"));

        let line = r#"{"type":"tool_execution_end","toolCallId":"c1","toolName":"bash","result":{"content":[{"type":"text","text":"ok"}],"details":{}},"isError":false}"#;
        assert!(matches!(
            parse_record(line),
            Ok(Record::Incoming(Incoming::Event(Event::ToolExecutionEnd { .. })))
        ));

        let line = r#"{"type":"something_new","x":1}"#;
        assert!(matches!(parse_record(line), Ok(Record::Incoming(Incoming::Unknown(_)))));
    }
}
