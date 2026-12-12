//! An ACP agent described by data, as a plugin declares it. Everything it does
//! not name is standard ACP: `session/load` restores, no retry metadata, and a
//! refusal goes back to the model rather than ending the turn.

use std::{io, path::{Path, PathBuf}, time::Duration};

use agent_core::{
    AgentAdapter, AgentDescriptor, Capabilities, Catalog, ChatDriver, DriverOptions, Launch, ModeEntry,
    NativeResume, PermissionMode, Spawn,
};
use serde_json::{Value, json};

use crate::dialect::AcpDialect;
use crate::driver::AcpDriver;
use crate::probe::Probe;

/// What a plugin says about one agent. Strings are owned here and leaked once
/// per declaration by [`GenericAdapter::leak`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenericSpec {
    /// Registry id: `plugin:<plugin>/<agent>`.
    pub id: String,
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    /// Environment variable that points at the executable instead of `PATH`.
    pub bin_env: String,
    pub modes: Vec<(PermissionMode, String)>,
}

pub struct GenericAdapter {
    pub dialect: &'static AcpDialect,
    descriptor: &'static AgentDescriptor,
    command: &'static str,
    args: &'static [String],
    bin_env: &'static str,
}

fn leak(text: &str) -> &'static str {
    Box::leak(text.to_owned().into_boxed_str())
}

fn session_lost(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("session not found") || message.contains("no such session") || message.contains("unknown session")
}

fn mode_entry(mode: PermissionMode) -> ModeEntry {
    match mode {
        PermissionMode::AcceptEdits => ModeEntry { mode, label: "自动接受编辑", description: "自动批准编辑，其他操作仍会询问" },
        PermissionMode::Bypass => ModeEntry { mode, label: "全部自动批准", description: "自动批准所有工具操作" },
        _ => ModeEntry { mode: PermissionMode::Ask, label: "询问", description: "需要权限时询问" },
    }
}

impl GenericAdapter {
    /// Builds the adapter for one declaration. Callers intern the result, so a
    /// declaration leaks once for the life of the process.
    pub fn leak(spec: &GenericSpec) -> &'static Self {
        let mut modes: Vec<(PermissionMode, &'static str)> = spec.modes.iter()
            .filter(|(mode, _)| matches!(mode, PermissionMode::Ask | PermissionMode::AcceptEdits | PermissionMode::Bypass))
            .map(|(mode, value)| (*mode, leak(value))).collect();
        modes.sort_by_key(|(mode, _)| [PermissionMode::Ask, PermissionMode::AcceptEdits, PermissionMode::Bypass].iter().position(|entry| entry == mode));
        let mut entries = vec![mode_entry(PermissionMode::Ask)];
        entries.extend(modes.iter().filter(|(mode, _)| *mode != PermissionMode::Ask).map(|(mode, _)| mode_entry(*mode)));
        let id = leak(&spec.id);
        let name = leak(&spec.name);
        let dialect = Box::leak(Box::new(AcpDialect {
            id,
            name,
            modes: Box::leak(modes.into_boxed_slice()),
            auth_method: None,
            prefer_resume: false,
            native_read_only: false,
            session_lost,
            retry_meta: None,
            denial_stops_turn: false,
        }));
        let descriptor = Box::leak(Box::new(AgentDescriptor {
            id,
            label: name,
            cli: leak(&spec.command),
            modes: Box::leak(entries.into_boxed_slice()),
            default_mode: PermissionMode::Ask,
            read_only_mode: None,
            capabilities: Capabilities {
                steer: false, follow_up: true, compact: false, auto_compaction: false, fork: false, export_html: false,
            },
        }));
        Box::leak(Box::new(Self {
            dialect,
            descriptor,
            command: descriptor.cli,
            args: Box::leak(spec.args.clone().into_boxed_slice()),
            bin_env: leak(&spec.bin_env),
        }))
    }

    fn spawn(&self, program: &Path, cwd: PathBuf) -> Spawn {
        Spawn { program: program.into(), cwd, args: self.args.to_vec(), env: vec![] }
    }
}

impl AgentAdapter for GenericAdapter {
    fn descriptor(&self) -> &'static AgentDescriptor { self.descriptor }

    fn resume_argument(&self, reference: &NativeResume) -> io::Result<String> {
        match reference {
            NativeResume::Provider { id, .. } if !id.trim().is_empty() && id.len() <= 256 && !id.chars().any(char::is_control) => Ok(id.clone()),
            _ => Err(io::Error::new(io::ErrorKind::InvalidData, format!("{} 原生恢复引用缺少有效的会话 ID", self.descriptor.label))),
        }
    }

    fn load_history(&self, reference: &NativeResume) -> io::Result<Value> {
        self.resume_argument(reference).map(|_| Value::Null)
    }

    fn read_saved_state_on_open(&self) -> bool { false }
    fn startup_timeout(&self) -> Duration { Duration::from_secs(45) }
    fn stop_grace(&self) -> Option<Duration> { Some(Duration::from_secs(3)) }

    fn locate(&self) -> Option<PathBuf> {
        if let Some(path) = std::env::var_os(self.bin_env).filter(|path| !path.is_empty()) {
            let path = PathBuf::from(path);
            return agent_core::executable(&path).then_some(path);
        }
        agent_core::locate_command(self.command)
    }

    fn catalog(&self, program: &Path) -> Result<Catalog, String> {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let spawn = self.spawn(program, temp.path().to_path_buf());
        let mut probe = Probe::open(self.descriptor.label, &spawn, Duration::from_secs(25)).map_err(|error| error.message)?;
        match probe.call("session/new", json!({"cwd":temp.path(),"mcpServers":[]})) {
            Ok(session) => Ok(crate::gemini::model_catalog(self.dialect, &session)),
            Err(error) if error.code == Some(-32000) => Ok(Catalog::default()),
            Err(error) => Err(format!("{} 无法列出模型：{}", self.descriptor.label, error.message)),
        }
    }

    fn command(&self, program: &Path, launch: &Launch) -> Spawn {
        self.spawn(program, launch.cwd.clone())
    }

    fn create_driver(&self, options: DriverOptions) -> Box<dyn ChatDriver> {
        Box::new(AcpDriver::new(self.dialect, options))
    }
}
