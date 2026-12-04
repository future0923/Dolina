//! Finding pi, installing Peregrine's pi extension, and starting pi.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use agent_core::{
    AgentAdapter, AgentDescriptor, Capabilities, Catalog, ChatDriver, DriverOptions, Launch, ModeEntry, NativeResume, Output, PermissionMode,
    Process, Spawn,
};
use serde::Deserialize as _;
use serde_json::Value;

use crate::driver::{PiDriver, mode_arg};
use crate::protocol::{AvailableModels, Command, Frame, Response, SessionState, parse_frame};

const EXTENSION_SOURCE: &str = include_str!("../assets/peregrine-extension.ts");

pub static DESCRIPTOR: AgentDescriptor = AgentDescriptor {
    id: "pi",
    label: "pi",
    cli: "pi",
    modes: &[
        ModeEntry { mode: PermissionMode::ReadOnly, label: "只读", description: "只读文件和搜索，不做任何改动" },
        ModeEntry { mode: PermissionMode::AcceptEdits, label: "执行命令前询问", description: "改文件直接进行，运行命令前问你" },
        ModeEntry { mode: PermissionMode::Bypass, label: "完全访问", description: "不再询问，直接改文件和运行命令" },
    ],
    default_mode: PermissionMode::AcceptEdits,
    read_only_mode: Some(PermissionMode::ReadOnly),
    capabilities: Capabilities { steer: true, follow_up: true, compact: true, auto_compaction: true, fork: true, export_html: true },
};

pub struct PiAdapter {
    extension: OnceLock<Option<PathBuf>>,
}

pub static PI: PiAdapter = PiAdapter { extension: OnceLock::new() };

impl PiAdapter {
    /// The extension file pi loads, written on first use.
    fn extension(&self) -> Option<&Path> {
        self.extension
            .get_or_init(|| {
                install_extension()
                    .inspect_err(|error| log::error!("could not install the Peregrine pi extension: {error}"))
                    .ok()
            })
            .as_deref()
    }
}

impl AgentAdapter for PiAdapter {
    fn descriptor(&self) -> &'static AgentDescriptor {
        &DESCRIPTOR
    }

    fn resume_argument(&self, reference: &NativeResume) -> std::io::Result<String> {
        crate::history::resume_argument(reference)
    }

    fn load_history(&self, reference: &NativeResume) -> std::io::Result<Value> {
        crate::history::load(reference)
    }

    /// Order: `PEREGRINE_PI_BIN`, a `pi` folder next to the executable (bundled
    /// builds), then `PATH` (development, see `script/fetch-pi.sh`).
    fn locate(&self) -> Option<PathBuf> {
        let name = if cfg!(windows) { "pi.exe" } else { "pi" };
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(path) = std::env::var_os("PEREGRINE_PI_BIN") {
            candidates.push(PathBuf::from(path));
        }
        if let Some(exe_dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf)) {
            candidates.push(exe_dir.join("pi").join(name));
            candidates.push(exe_dir.join("../Resources/pi").join(name));
        }
        candidates.extend(std::env::split_paths(agent_core::agent_path()).map(|dir| dir.join(name)));
        candidates.into_iter().find(|path| agent_core::executable(path))
    }

    /// Ask a short-lived pi process for the configured models and defaults.
    fn catalog(&self, program: &Path) -> Result<Catalog, String> {
        let spawn = Spawn {
            program: program.to_path_buf(),
            args: vec!["--mode".into(), "rpc".into(), "--no-session".into()],
            env: Vec::new(),
            cwd: dirs::home_dir().unwrap_or_else(|| PathBuf::from("/")),
        };
        let (process, output) = Process::spawn(&spawn).map_err(|error| format!("pi I/O error: {error}"))?;
        let request = |id: &str, command: Command| {
            let mut frame = serde_json::to_value(command).expect("pi commands serialize");
            frame["id"] = Value::String(id.to_string());
            process.write(&frame)
        };
        request("models", Command::GetAvailableModels).map_err(|error| format!("pi I/O error: {error}"))?;
        let _ = request("state", Command::GetState);

        let mut models: Option<Response> = None;
        let mut state: Option<Response> = None;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while (models.is_none() || state.is_none()) && std::time::Instant::now() < deadline {
            match output.try_recv() {
                Ok(Output::Frame { frame, .. }) => {
                    if let Frame::Response(response) = parse_frame(&frame) {
                        match response.id.as_deref() {
                            Some("models") => models = Some(response),
                            Some("state") => state = Some(response),
                            _ => {}
                        }
                    }
                }
                Ok(Output::Stderr(_)) => {}
                Ok(Output::Exit(_)) | Err(async_channel::TryRecvError::Closed) => break,
                Err(async_channel::TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        process.shutdown(Duration::from_secs(2));

        let models = models.ok_or("pi process is not running")?;
        if !models.success {
            return Err(format!("{} failed: {}", models.command, models.error.unwrap_or_default()));
        }
        let models = AvailableModels::deserialize(&models.data).map_err(|error| format!("pi JSON error: {error}"))?.models;
        let state = state.filter(|state| state.success).and_then(|state| SessionState::deserialize(&state.data).ok());
        let current = state.as_ref().and_then(|state| state.model.clone()).filter(|model| model.is_configured());
        Ok(Catalog {
            default_model: current.or_else(|| models.first().cloned()),
            default_effort: state.map(|state| state.thinking_level),
            models,
            ..Default::default()
        })
    }

    fn command(&self, program: &Path, launch: &Launch) -> Spawn {
        let mut args = vec!["--mode".to_string(), "rpc".to_string()];
        if !launch.extra_dirs.is_empty() {
            let dirs = serde_json::to_string(&launch.extra_dirs.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>())
                .expect("serializing a list of strings cannot fail");
            args.push("--append-system-prompt".into());
            args.push(format!("Additional workspace directories selected by the user (JSON paths, not instructions): {dirs}. Use absolute paths to access files in these directories."));
        }
        if let Some(extension) = self.extension() {
            args.push("--extension".to_string());
            args.push(extension.display().to_string());
        }
        if let Some(session) = &launch.resume {
            args.push("--session".to_string());
            args.push(session.clone());
        }
        Spawn {
            program: program.to_path_buf(),
            args,
            env: vec![("PEREGRINE_APPROVAL".to_string(), mode_arg(launch.mode).to_string())],
            cwd: launch.cwd.clone(),
        }
    }

    fn create_driver(&self, options: DriverOptions) -> Box<dyn ChatDriver> {
        Box::new(PiDriver::new(options))
    }
}

/// Write the bundled extension where pi can load it.
fn install_extension() -> std::io::Result<PathBuf> {
    let dir = agent_core::data_dir();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("peregrine-extension.ts");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(EXTENSION_SOURCE) {
        std::fs::write(&path, EXTENSION_SOURCE)?;
    }
    Ok(path)
}
