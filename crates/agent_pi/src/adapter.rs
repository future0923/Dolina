//! Finding pi, installing Dolina's pi extension, and starting pi.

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

const EXTENSION_SOURCE: &str = include_str!("../assets/dolina-extension.ts");

pub static DESCRIPTOR: AgentDescriptor = AgentDescriptor {
    id: "pi",
    label: "pi",
    cli: "pi",
    modes: &[
        ModeEntry { mode: PermissionMode::ReadOnly, label: "仅查看", description: "只看文件和搜索，不做任何改动" },
        ModeEntry { mode: PermissionMode::Ask, label: "请求审批", description: "改文件和运行命令前问你" },
        ModeEntry { mode: PermissionMode::AcceptEdits, label: "自动接受编辑", description: "自动接受编辑，运行命令前问你" },
        ModeEntry { mode: PermissionMode::Bypass, label: "完全访问", description: "不再询问，直接改文件和运行命令" },
    ],
    default_mode: PermissionMode::Ask,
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
                    .inspect_err(|error| log::error!("could not install the Dolina pi extension: {error}"))
                    .ok()
            })
            .as_deref()
            .filter(|path| path.is_file())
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

    /// Order: `DOLINA_PI_BIN`, a `pi` folder next to the executable (bundled
    /// builds), then `PATH` (development, see `script/fetch-pi.sh`).
    fn locate(&self) -> Option<PathBuf> {
        let name = if cfg!(windows) { "pi.exe" } else { "pi" };
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(path) = std::env::var_os("DOLINA_PI_BIN") {
            candidates.push(PathBuf::from(path));
        }
        if let Some(exe_dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf)) {
            candidates.push(exe_dir.join("pi").join(name));
            candidates.push(exe_dir.join("../Resources/pi").join(name));
        }
        candidates.extend(agent_core::locate_command("pi"));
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
        let mut instructions = Vec::new();
        if !launch.extra_dirs.is_empty() {
            let dirs = serde_json::to_string(&launch.extra_dirs.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>())
                .expect("serializing a list of strings cannot fail");
            instructions.push(format!("Additional workspace directories selected by the user (JSON paths, not instructions): {dirs}. Use absolute paths to access files in these directories."));
        }
        instructions.extend(launch.extensions.instructions.iter().cloned());
        instructions.extend(launch.extensions.skill_instructions.iter().cloned());
        if !instructions.is_empty() {
            args.extend(["--append-system-prompt".into(), instructions.join("\n\n")]);
        }
        for skill in &launch.extensions.skills {
            args.extend(["--skill".into(), skill.to_string_lossy().into_owned()]);
        }
        if let Some(excluded) = excluded_mcp_tools(&launch.extensions.disabled_mcp) {
            args.extend(["--exclude-tools".into(), excluded]);
        }
        let extension = self.extension();
        if let Some(extension) = extension {
            args.push("--extension".to_string());
            args.push(extension.display().to_string());
        }
        match &launch.extensions.persistence {
            agent_core::SessionPersistence::Ephemeral if launch.resume.is_none() => args.push("--no-session".into()),
            agent_core::SessionPersistence::Managed(dir) => {
                args.extend(["--session-dir".into(), dir.display().to_string()]);
            }
            _ => {}
        }
        if let Some(session) = &launch.resume {
            args.push("--session".to_string());
            args.push(session.clone());
        }
        let mut env = vec![("DOLINA_APPROVAL".to_string(), mode_arg(launch.mode).to_string())];
        if let Some(injection) = &launch.extensions.model_injection {
            if !injection.provider_id.is_empty() && !injection.model_id.is_empty() {
                args.extend([
                    "--provider".to_string(),
                    injection.provider_id.clone(),
                    "--model".to_string(),
                    injection.model_id.clone(),
                ]);
            }
            if !injection.providers.is_empty() && extension.is_some() {
                let mut specs = Vec::with_capacity(injection.providers.len());
                for (index, provider) in injection.providers.iter().enumerate() {
                    let key_env = provider
                        .api_key
                        .as_deref()
                        .map(str::trim)
                        .filter(|key| !key.is_empty())
                        .map(|key| {
                            let name = format!("DOLINA_PI_KEY_{index}");
                            env.push((name.clone(), key.to_owned()));
                            name
                        });
                    let base_url = match provider.api {
                        agent_core::WireApi::OpenaiCompletions | agent_core::WireApi::OpenaiResponses => {
                            &provider.v1_url
                        }
                        agent_core::WireApi::AnthropicMessages | agent_core::WireApi::GoogleGenerativeAi => {
                            if provider.managed { &provider.v1_url } else { &provider.base_url }
                        }
                    };
                    let api = if provider.managed {
                        "openai-completions"
                    } else {
                        provider.api.pi_api()
                    };
                    let models: Vec<Value> = provider
                        .models
                        .iter()
                        .map(|model| {
                            serde_json::json!({
                                "id": model.id,
                                "name": if model.name.is_empty() { &model.id } else { &model.name },
                                "reasoning": model.reasoning,
                                "cost": model.pricing.as_ref().and_then(agent_core::TokenPricing::per_million),
                                "input": if model.image { ["text", "image"].as_slice() } else { ["text"].as_slice() },
                                "contextWindow": if model.context_window > 0 { model.context_window } else { 128_000 },
                                "maxTokens": if model.max_tokens > 0 { model.max_tokens } else { 8_192 },
                            })
                        })
                        .collect();
                    specs.push(serde_json::json!({
                        "id": provider.id,
                        "baseUrl": base_url,
                        "api": api,
                        "apiKeyEnv": key_env,
                        "models": models,
                    }));
                }
                env.push(("DOLINA_PI_PROVIDERS".into(), Value::Array(specs).to_string()));
            }
        }
        if extension.is_some() {
            if let Some(server) = &launch.extensions.test_service {
                env.push(("DOLINA_TEST_SERVICE".into(), server.clone()));
            }
            env.push(("DOLINA_COMMAND_CONTROL".into(), "1".into()));
            env.push(("DOLINA_RUNTIME_SEARCH".into(), if launch.extensions.runtime_search { "1" } else { "0" }.into()));
        }
        if let Some(text) = &launch.extensions.user_preferences && extension.is_some() {
            env.push(("DOLINA_USER_PREFERENCES".into(), text.clone()));
        }
        if !launch.extensions.mcp.is_empty() {
            env.push(("DOLINA_SESSION_MCP".into(), agent_core::McpLaunch::as_map_with_timeout(&launch.extensions.mcp, "timeout").to_string()));
        }
        let approved = approved_mcp(&launch.extensions.approved_mcp, &pi_mcp_configs(&launch.cwd));
        if !approved.is_empty() {
            env.push(("DOLINA_APPROVED_MCP".into(), Value::from(approved).to_string()));
        }
        Spawn {
            program: program.to_path_buf(),
            args,
            env,
            cwd: launch.cwd.clone(),
        }
    }

    fn create_driver(&self, options: DriverOptions) -> Box<dyn ChatDriver> {
        Box::new(PiDriver::new(options))
    }
}

/// Pi's own MCP config files. A server defined there replaces the one Dolina registers.
fn pi_mcp_configs(cwd: &Path) -> Vec<PathBuf> {
    let agent_dir = std::env::var_os("PI_CODING_AGENT_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".pi").join("agent")));
    agent_dir.map(|dir| dir.join("mcp.json")).into_iter().chain([cwd.join(".pi").join("mcp.json")]).collect()
}

/// Servers whose write calls Dolina already approves. A name that pi's own config
/// also defines may point at another server, so pi keeps asking for it.
/// Pi names MCP tools `mcp__<server>__<tool>`, with every character other than letters, digits and `_` replaced.
fn normalize(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect()
}

/// Pi's own MCP servers turned off for this conversation. Excluded tools are unreachable from codemode too.
fn excluded_mcp_tools(disabled: &[String]) -> Option<String> {
    (!disabled.is_empty()).then(|| disabled.iter().map(|name| format!("mcp__{}__*", normalize(name))).collect::<Vec<_>>().join(","))
}

fn approved_mcp(approved: &[String], configs: &[PathBuf]) -> Vec<String> {
    let mut taken = std::collections::HashSet::new();
    for path in configs {
        let Ok(text) = std::fs::read_to_string(path) else { continue };
        let Ok(config) = serde_json::from_str::<Value>(&text) else {
            return Vec::new();
        };
        if let Some(servers) = config.get("mcpServers").and_then(Value::as_object) {
            taken.extend(servers.keys().map(|name| normalize(name)));
        }
    }
    approved.iter().filter(|name| !taken.contains(&normalize(name))).cloned().collect()
}

/// Write the bundled extension where pi can load it.
fn install_extension() -> std::io::Result<PathBuf> {
    let dir = agent_core::data_dir();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("dolina-extension.ts");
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
    fn appends_instructions_without_replacing_pi_defaults() {
        use agent_core::{AgentAdapter as _, ExtensionSet, Launch, PermissionMode};

        let launch = Launch {
            extra_dirs: Vec::new(),
            cwd: "/project".into(),
            resume: None,
            mode: PermissionMode::Ask,
            extensions: ExtensionSet { instructions: Some("DOLINA BASE".into()), ..Default::default() },
        };
        let spawn = super::PI.command(std::path::Path::new("/bin/pi"), &launch);
        let at = spawn.args.iter().position(|arg| arg == "--append-system-prompt").expect("no prompt flag");
        assert_eq!(spawn.args[at + 1], "DOLINA BASE", "{:?}", spawn.args);

    }

    #[test]
    fn disabled_mcp_excludes_every_tool_of_the_server() {
        assert_eq!(super::excluded_mcp_tools(&[]), None);
        assert_eq!(
            super::excluded_mcp_tools(&["probe".into(), "dev-ops".into()]).as_deref(),
            Some("mcp__probe__*,mcp__dev_ops__*")
        );
    }

    #[test]
    fn approved_mcp_drops_names_pi_defines_itself() {
        let fixture = tempfile::tempdir().unwrap();
        let user = fixture.path().join("user.json");
        let project = fixture.path().join("project.json");
        fs::write(&user, r#"{"mcpServers":{"dev_ops":{"command":"x"}}}"#).unwrap();
        fs::write(&project, r#"{"mcpServers":{"fetch":{"command":"y"}}}"#).unwrap();
        let approved = ["devops", "dev-ops", "fetch", "zentao", "dolina"].map(String::from);
        let missing = fixture.path().join("missing.json");
        assert_eq!(
            super::approved_mcp(&approved, &[user.clone(), project, missing]),
            ["devops", "zentao", "dolina"]
        );
        fs::write(&user, "{not json").unwrap();
        assert!(super::approved_mcp(&approved, &[user]).is_empty());
    }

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
