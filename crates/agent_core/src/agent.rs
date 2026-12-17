//! What one kind of agent is (`AgentDescriptor`, plain data) and how to find,
//! start and talk to it (`AgentAdapter`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::driver::ChatDriver;
use crate::state::{AgentCommand, Effort, ModelInfo};
use crate::NativeResume;

/// Permission modes by meaning. Each agent offers the ones it really has, under its own names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    /// Read and search only; every change is refused.
    ReadOnly,
    /// Read only, propose a plan, carry it out once approved.
    Plan,
    /// Ask before editing files and before running commands.
    Ask,
    /// Edit files freely, ask before running commands.
    AcceptEdits,
    /// Native model review of escalation requests, never a bypass fallback.
    Auto,
    /// Never ask.
    Bypass,
}

#[derive(Debug, Clone, Copy)]
pub struct ModeEntry {
    pub mode: PermissionMode,
    pub label: &'static str,
    pub description: &'static str,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Capabilities {
    /// Messages sent during a turn go into it.
    pub steer: bool,
    /// Messages can wait for the turn to end.
    pub follow_up: bool,
    /// The conversation can be summarized to free context.
    pub compact: bool,
    pub auto_compaction: bool,
    /// The whole conversation can be copied into a new session.
    pub fork: bool,
    pub export_html: bool,
}

#[derive(Debug)]
pub struct AgentDescriptor {
    /// Stable id, written into logs and settings.
    pub id: &'static str,
    pub label: &'static str,
    /// The command the user runs in a terminal.
    pub cli: &'static str,
    pub modes: &'static [ModeEntry],
    pub default_mode: PermissionMode,
    pub read_only_mode: Option<PermissionMode>,
    pub capabilities: Capabilities,
}

impl AgentDescriptor {
    pub fn conversation_modes(&self) -> impl Iterator<Item = &'static ModeEntry> {
        self.modes.iter().filter(|entry| !matches!(entry.mode, PermissionMode::ReadOnly | PermissionMode::Plan))
    }

    /// Fall back only towards stricter modes. Codex workspace writes also
    /// allow commands, which would broaden an edits-only grant.
    pub fn inherited_mode(&self, parent: &AgentDescriptor, mode: PermissionMode) -> Option<PermissionMode> {
        use PermissionMode::*;
        let candidates: &[PermissionMode] = match mode {
            ReadOnly | Plan => &[ReadOnly, Plan],
            Ask => &[Ask],
            AcceptEdits if self.id == "codex" && parent.id != "codex" => &[Ask],
            AcceptEdits => &[AcceptEdits, Ask],
            Auto => &[Auto, AcceptEdits, Ask],
            Bypass => &[Bypass, Auto, AcceptEdits, Ask],
        };
        candidates.iter().copied().find(|m| self.mode(*m).is_some())
    }

    pub fn mode(&self, mode: PermissionMode) -> Option<&'static ModeEntry> {
        self.modes.iter().find(|entry| entry.mode == mode)
    }
}

/// What one start of the agent asks for.
#[derive(Debug, Clone)]
pub struct Launch {
    pub extra_dirs: Vec<PathBuf>,
    pub cwd: PathBuf,
    /// The agent's own session to continue.
    pub resume: Option<String>,
    pub mode: PermissionMode,
    pub extensions: ExtensionSet,
}

/// Native history policy for a single process launch. Dolina's own stage
/// logs are independent of the provider's persistence.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SessionPersistence {
    #[default]
    Native,
    Ephemeral,
    /// A private directory for providers that require a file to resume.
    Managed(PathBuf),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionSet {
    #[serde(skip)]
    pub persistence: SessionPersistence,
    pub mcp: Vec<McpLaunch>,
    pub skills: Vec<PathBuf>,
    pub skill_root: Option<PathBuf>,
    pub claude_plugin: Option<PathBuf>,
    #[serde(default)]
    pub claude_plugins: Vec<PathBuf>,
    #[serde(default)]
    pub subagent_display: std::collections::BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub opencode_agents: std::collections::BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub codex_agents: std::collections::BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub gemini_home: Option<PathBuf>,
    pub instructions: Option<String>,
    #[serde(skip)]
    pub user_preferences: Option<String>,
    #[serde(skip)]
    pub runtime_search: bool,
    /// Test task selected by the user. Never inferred from arbitrary prompt text.
    #[serde(skip)]
    pub test_service: Option<String>,
    pub skill_instructions: Option<String>,
    /// MCP servers in `mcp` whose permissions Dolina enforces, including
    /// its bounded read-only tools. The agent need not ask a second time.
    #[serde(default)]
    pub approved_mcp: Vec<String>,
    /// The agent's own MCP servers (from its config file) turned off for this conversation.
    #[serde(default)]
    pub disabled_mcp: Vec<String>,
    /// Process-scoped model/provider injection from Dolina's unified model catalog.
    /// Skipped during serialization so API keys never land in conversation logs.
    #[serde(skip)]
    pub model_injection: Option<ModelInjection>,
}

/// Wire protocol spoken by a unified model provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WireApi {
    OpenaiCompletions,
    OpenaiResponses,
    AnthropicMessages,
    GoogleGenerativeAi,
}

impl WireApi {
    pub fn pi_api(self) -> &'static str {
        match self {
            Self::OpenaiCompletions => "openai-completions",
            Self::OpenaiResponses => "openai-responses",
            Self::AnthropicMessages => "anthropic-messages",
            Self::GoogleGenerativeAi => "google-generative-ai",
        }
    }
}

/// OpenRouter-compatible decimal USD per token. Keep the original strings so
/// catalog refreshes never round tiny prices or confuse zero with unknown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenPricing {
    pub prompt: String,
    pub completion: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_cache_read: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_cache_write: Option<String>,
}

impl TokenPricing {
    pub fn per_million(&self) -> Option<crate::ModelCost> {
        fn rate(decimal: &str) -> Option<f64> {
            let value = format!("{decimal}e6").parse::<f64>().ok()?;
            (value.is_finite() && value >= 0.).then_some(value)
        }
        Some(crate::ModelCost {
            input: rate(&self.prompt)?,
            output: rate(&self.completion)?,
            cache_read: self.input_cache_read.as_deref().and_then(rate).unwrap_or_default(),
            cache_write: self.input_cache_write.as_deref().and_then(rate).unwrap_or_default(),
        })
    }
}

/// Minimal model metadata passed to an agent process at launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InjectedModelDef {
    pub id: String,
    pub name: String,
    pub context_window: u64,
    pub max_tokens: u64,
    pub image: bool,
    pub reasoning: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<TokenPricing>,
}

/// One unified provider definition injected into a single agent process.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InjectedProvider {
    pub id: String,
    pub name: String,
    /// Gateway root URL (used by Anthropic / Gemini) or direct provider base URL.
    pub base_url: String,
    /// OpenAI `/v1` base URL (same as `base_url` for direct OpenAI providers, `{url}/v1` for Magpie).
    pub v1_url: String,
    pub api: WireApi,
    pub managed: bool,
    #[serde(skip)]
    pub api_key: Option<String>,
    pub models: Vec<InjectedModelDef>,
}

impl std::fmt::Debug for InjectedProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InjectedProvider")
            .field("id", &self.id)
            .field("api", &self.api)
            .field("models", &self.models.len())
            .finish_non_exhaustive()
    }
}

/// Process-scoped model selection and provider catalog passed at agent launch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInjection {
    pub provider_id: String,
    pub model_id: String,
    pub providers: Vec<InjectedProvider>,
}

impl ModelInjection {
    pub fn active_provider(&self) -> Option<&InjectedProvider> {
        self.providers.iter().find(|provider| provider.id == self.provider_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpLaunch {
    pub name: String,
    pub command: PathBuf,
    pub args: Vec<String>,
}

impl McpLaunch {
    /// How long an agent should wait on one call to a Dolina MCP server:
    /// up to ten minutes for the user to answer an approval question, then
    /// the call itself, which the bridge caps at a minute.
    pub const CALL_TIMEOUT_SECS: u64 = 660;

    pub fn stdio(&self) -> serde_json::Value {
        serde_json::json!({"command":self.command,"args":self.args})
    }

    pub fn as_map(servers: &[Self]) -> serde_json::Value {
        serde_json::Value::Object(servers.iter().map(|server| (server.name.clone(), server.stdio())).collect())
    }

    /// `as_map` with the agent's own per-call timeout key, in seconds, set on every server.
    pub fn as_map_with_timeout(servers: &[Self], key: &str) -> serde_json::Value {
        Self::as_map_with(servers, key, Self::CALL_TIMEOUT_SECS)
    }

    /// `as_map` with the agent's own per-call timeout key, in milliseconds, set on every server.
    pub fn as_map_with_timeout_ms(servers: &[Self], key: &str) -> serde_json::Value {
        Self::as_map_with(servers, key, Self::CALL_TIMEOUT_SECS * 1000)
    }

    fn as_map_with(servers: &[Self], key: &str, value: u64) -> serde_json::Value {
        let mut map = Self::as_map(servers);
        if let Some(entries) = map.as_object_mut() {
            for entry in entries.values_mut() {
                entry[key] = serde_json::json!(value);
            }
        }
        map
    }
}

/// A process to start: an argv, never a shell line.
#[derive(Debug, Clone)]
pub struct Spawn {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
}

/// What a driver starts from. A log replays only into a driver made with the same options.
#[derive(Debug, Clone)]
pub struct DriverOptions {
    pub title: Option<String>,
    pub resume: Option<String>,
    pub mode: PermissionMode,
}

/// The models an agent offers, and the ones it uses when nobody picks.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub commands: Vec<AgentCommand>,
    pub models: Vec<ModelInfo>,
    pub default_model: Option<ModelInfo>,
    pub default_effort: Option<Effort>,
}

pub trait AgentAdapter: Send + Sync {
    fn descriptor(&self) -> &'static AgentDescriptor;
    /// Validate that the existing native session can really be resumed.
    fn resume_argument(&self, reference: &NativeResume) -> std::io::Result<String>;
    /// Native history for the driver, without starting an agent process.
    fn load_history(&self, reference: &NativeResume) -> std::io::Result<serde_json::Value>;
    /// Some providers need a live process to read saved model settings.
    fn read_saved_state_on_open(&self) -> bool { true }
    /// How long the process may take to accept the first message.
    fn startup_timeout(&self) -> Duration { Duration::from_secs(15) }
    /// After a stop is sent, how long the turn may take to end before the process is killed.
    /// None leaves the process running until the agent ends the turn itself.
    fn stop_grace(&self) -> Option<Duration> { None }
    /// Non-mutating installation/account probe; None means the service cannot tell.
    fn signed_in(&self, _program: &Path) -> Result<Option<bool>, String> { Ok(None) }
    /// The agent's executable, if it is installed.
    fn locate(&self) -> Option<PathBuf>;
    /// Ask a short-lived process for the models. Blocks: run it in the background.
    fn catalog(&self, program: &Path) -> Result<Catalog, String>;
    /// A fresh menu may need project-scoped discovery even before a session starts.
    fn project_commands(&self, _program: &Path, _cwd: &Path) -> Option<Result<Vec<AgentCommand>, String>> { None }
    fn has_project_commands(&self) -> bool { false }
    /// The command line for one start.
    fn command(&self, program: &Path, launch: &Launch) -> Spawn;
    fn create_driver(&self, options: DriverOptions) -> Box<dyn ChatDriver>;
}
