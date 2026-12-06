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
