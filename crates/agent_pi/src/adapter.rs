//! Finding pi, installing Peregrine's pi extension, and starting pi.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use agent_core::{
    AgentAdapter, AgentCommand, AgentDescriptor, Capabilities, Catalog, ChatDriver, DriverOptions, Launch, ModeEntry, NativeResume, Output, PermissionMode,
    Process, Spawn,
};
use serde::Deserialize as _;
use serde_json::Value;

use crate::driver::{PiDriver, mode_arg};
use crate::protocol::{AvailableModels, Command, Frame, Response, SessionState, available_commands, parse_frame};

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

    pub fn commands_at(&self, program: &Path, cwd: &Path) -> Result<Vec<AgentCommand>, String> {
        let mut responses = probe(program, cwd, &[("commands", Command::GetCommands)])?;
        let response = successful(responses.remove("commands"), "get_commands")?;
        available_commands(&response.data, true).ok_or_else(|| "pi returned an invalid command list".into())
    }
}

fn probe(program: &Path, cwd: &Path, requests: &[(&str, Command)]) -> Result<HashMap<String, Response>, String> {
    let spawn = Spawn {
        program: program.to_path_buf(),
        args: vec!["--mode".into(), "rpc".into(), "--no-session".into()],
        env: Vec::new(),
        cwd: cwd.to_path_buf(),
    };
    let (process, output) = Process::spawn(&spawn).map_err(|error| format!("pi I/O error: {error}"))?;
    for (id, command) in requests {
        let mut frame = serde_json::to_value(command).expect("pi commands serialize");
        frame["id"] = Value::String((*id).to_owned());
        process.write(&frame).map_err(|error| format!("pi I/O error: {error}"))?;
    }

    let mut responses = HashMap::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while responses.len() < requests.len() && std::time::Instant::now() < deadline {
        match output.try_recv() {
            Ok(Output::Frame { frame, .. }) => {
                if let Frame::Response(response) = parse_frame(&frame)
                    && let Some(id) = &response.id
                    && requests.iter().any(|(expected, _)| *expected == id)
                {
                    responses.insert(id.clone(), response);
                }
            }
            Ok(Output::Stderr(_)) => {}
            Ok(Output::Exit(_)) | Err(async_channel::TryRecvError::Closed) => break,
            Err(async_channel::TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    process.shutdown(Duration::from_secs(2));
    Ok(responses)
}

fn successful(response: Option<Response>, command: &str) -> Result<Response, String> {
    let response = response.ok_or_else(|| format!("pi did not answer {command}"))?;
    if !response.success {
        return Err(format!("{} failed: {}", response.command, response.error.unwrap_or_default()));
    }
    Ok(response)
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

    /// Ask a short-lived pi process for the configured models, defaults and commands.
    fn catalog(&self, program: &Path) -> Result<Catalog, String> {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let mut responses = probe(program, &home, &[
            ("models", Command::GetAvailableModels),
            ("state", Command::GetState),
            ("commands", Command::GetCommands),
        ])?;
        let models = successful(responses.remove("models"), "get_available_models")?;
        let models = AvailableModels::deserialize(&models.data).map_err(|error| format!("pi JSON error: {error}"))?.models;
        let state = responses.remove("state").filter(|state| state.success)
            .and_then(|state| SessionState::deserialize(&state.data).ok());
        let current = state.as_ref().and_then(|state| state.model.clone()).filter(|model| model.is_configured());
        Ok(Catalog {
            default_model: current.or_else(|| models.first().cloned()),
            default_effort: state.map(|state| state.thinking_level),
            models,
            commands: responses.remove("commands").filter(|response| response.success)
                .and_then(|response| available_commands(&response.data, false)).unwrap_or_default(),
            ..Default::default()
        })
    }

    fn has_project_commands(&self) -> bool { true }
    fn project_commands(&self, program: &Path, cwd: &Path) -> Option<Result<Vec<AgentCommand>, String>> {
        Some(self.commands_at(program, cwd))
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

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use super::PI;

    #[test]
    fn commands_at_asks_pi_in_the_project_without_overriding_trust() {
        let fixture = tempfile::tempdir().unwrap();
        let program = fixture.path().join("pi");
        fs::write(&program, r#"#!/bin/sh
test "$#" -eq 3 && test "$1:$2:$3" = "--mode:rpc:--no-session" || exit 1
IFS= read -r request
case "$request" in
  '{"id":"commands","type":"get_commands"}'|'{"type":"get_commands","id":"commands"}') ;;
  *) exit 1 ;;
esac
cat commands.json
"#).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();

        let project = fixture.path().join("project with spaces");
        fs::create_dir(&project).unwrap();
        let response = project.join("commands.json");
        fs::write(&response, r#"{"id":"commands","type":"response","command":"get_commands","success":true,"data":{"commands":[{"name":"skill:project-check","sourceInfo":{"scope":"project"}}]}}"#).unwrap();
        let commands = PI.commands_at(&program, &project).unwrap();
        assert_eq!(commands.iter().map(|command| command.name.as_str()).collect::<Vec<_>>(), ["skill:project-check"]);

        fs::write(response, r#"{"id":"commands","type":"response","command":"get_commands","success":true,"data":{"commands":[]}}"#).unwrap();
        assert!(PI.commands_at(&program, &project).unwrap().is_empty());
    }
}
