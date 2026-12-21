//! Claude Code through its bidirectional stream-json host protocol.

mod driver;

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use agent_core::*;
use serde_json::{Value, json};

pub struct ClaudeAdapter;
pub static CLAUDE: ClaudeAdapter = ClaudeAdapter;

impl ClaudeAdapter {
    pub fn text_only_command(&self, program: &Path, cwd: &Path) -> Spawn {
        let mut spec = spawn(program, cwd, PermissionMode::Plan);
        spec.args.extend(
            [
                "--no-session-persistence",
                "--strict-mcp-config",
                "--disable-slash-commands",
                "--setting-sources",
                "user",
                "--settings",
                r#"{"disableAllHooks":true}"#,
                "--tools",
                "",
            ]
            .map(str::to_owned),
        );
        spec
    }
}

#[cfg(test)]
mod text_only_tests {
    use super::*;

    #[test]
    fn isolated_text_generation_turns_off_tools_hooks_and_persistence() {
        let spec =
            CLAUDE.text_only_command(Path::new("/usr/bin/claude"), Path::new("/tmp/text-only"));
        assert!(spec.args.windows(2).any(|args| args == ["--tools", ""]));
        assert!(
            spec.args
                .windows(2)
                .any(|args| args == ["--settings", r#"{"disableAllHooks":true}"#])
        );
        assert!(
            spec.args
                .iter()
                .any(|arg| arg == "--no-session-persistence")
        );
        assert!(spec.args.iter().any(|arg| arg == "--strict-mcp-config"));
        assert!(!spec.args.iter().any(|arg| arg.contains("dangerously")));
    }
}

static DESCRIPTOR: AgentDescriptor = AgentDescriptor {
    id: "claude",
    label: "Claude Code",
    cli: "claude",
    modes: &[
        ModeEntry {
            mode: PermissionMode::Plan,
            label: "规划",
            description: "先看代码给方案，你同意后再动手",
        },
        ModeEntry {
            mode: PermissionMode::Ask,
            label: "请求审批",
            description: "改文件和运行命令前都问你",
        },
        ModeEntry {
            mode: PermissionMode::AcceptEdits,
            label: "自动接受编辑",
            description: "自动接受编辑，运行命令前问你",
        },
        ModeEntry {
            mode: PermissionMode::Auto,
            label: "自动审批",
            description: "由 Claude 审核操作风险，需要时问你",
        },
        ModeEntry {
            mode: PermissionMode::Bypass,
            label: "完全访问",
            description: "不再询问",
        },
    ],
    default_mode: PermissionMode::Ask,
    read_only_mode: None,
    capabilities: Capabilities {
        steer: false,
        follow_up: true,
        compact: true,
        auto_compaction: false,
        fork: false,
        export_html: false,
    },
};

fn mode_name(mode: PermissionMode) -> Option<&'static str> {
    Some(match mode {
        PermissionMode::Plan => "plan",
        PermissionMode::Ask => "default",
        PermissionMode::AcceptEdits => "acceptEdits",
        PermissionMode::Auto => "auto",
        PermissionMode::Bypass => "bypassPermissions",
        PermissionMode::ReadOnly => return None,
    })
}

fn mode_from_native(value: &Value) -> Option<PermissionMode> {
    let native = value.as_str()?;
    if native == "manual" { return Some(PermissionMode::Ask); }
    DESCRIPTOR
        .modes
        .iter()
        .find(|entry| mode_name(entry.mode) == Some(native))
        .map(|entry| entry.mode)
}

fn spawn(program: &Path, cwd: &Path, mode: PermissionMode) -> Spawn {
    Spawn {
        program: program.into(),
        cwd: cwd.into(),
        args: [
            "--print",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--permission-prompt-tool",
            "stdio",
            "--permission-mode",
            mode_name(mode).unwrap_or("plan"),
        ]
        .map(str::to_owned)
        .to_vec(),
        env: vec![
            ("CLAUDE_CODE_ENTRYPOINT".into(), "sdk-dolina".into()),
            (
                "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".into(),
                "1".into(),
            ),
        ],
    }
}

fn valid_session(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

fn probe(program: &Path, cwd: &Path, project: bool) -> Result<Value, String> {
    let mut spec = spawn(program, cwd, PermissionMode::Ask);
    spec.args.push("--no-session-persistence".into());
    // A metadata probe should never connect to configured MCP servers.
    spec.args.push("--strict-mcp-config".into());
    spec.args
        .extend(["--settings".into(), r#"{"disableAllHooks":true}"#.into()]);
    if !project {
        spec.args
            .extend(["--setting-sources".into(), "user".into()]);
    }
    let (process, rx) = Process::spawn(&spec).map_err(|error| error.to_string())?;
    let result = (|| {
        process
            .write(&driver::control(
                "metadata",
                json!({"subtype":"initialize"}),
            ))
            .map_err(|error| error.to_string())?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            match rx.try_recv() {
                Ok(Output::Frame { frame, .. })
                    if frame["type"] == "control_response"
                        && frame["response"]["request_id"] == "metadata" =>
                {
                    return if frame["response"]["subtype"] == "success" {
                        Ok(frame["response"]["response"].clone())
                    } else {
                        Err("Claude Code 无法读取会话选项".into())
                    };
                }
                Ok(Output::Exit(_)) | Err(async_channel::TryRecvError::Closed) => {
                    return Err("Claude Code 在检测时退出".into());
                }
                Err(async_channel::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                _ => {}
            }
        }
        Err("Claude Code 检测超时".into())
    })();
    process.shutdown(Duration::from_millis(300));
    result
}

fn models(data: &Value) -> Catalog {
    let mut catalog = Catalog {
        commands: commands(data),
        ..Default::default()
    };
    for entry in data["models"].as_array().into_iter().flatten() {
        let Some(id) = entry["value"].as_str() else {
            continue;
        };
        let model = model_info(id, entry["displayName"].as_str().unwrap_or(id));
        if id == "default" {
            catalog.default_model = Some(model.clone());
        }
        catalog.models.push(model);
    }
    catalog
}

fn model_info(id: &str, label: &str) -> ModelInfo {
    ModelInfo {
        id: id.into(),
        name: label.into(),
        provider: "claude".into(),
        input_modalities: vec!["text".into(), "image".into()],
        ..Default::default()
    }
}

fn commands(data: &Value) -> Vec<AgentCommand> {
    data["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            // Built-in TUI commands are advertised here too but are not all
            // executable as a print-mode prompt. Show skills and the verified
            // print-mode built-ins, not actions like login or settings panels.
            let name = entry["name"].as_str()?;
            if name.starts_with('_')
                || (entry["builtin"] == true && !matches!(name, "compact" | "rename"))
            {
                return None;
            }
            Some(AgentCommand {
                name: name.into(),
                description: entry["description"].as_str().unwrap_or_default().into(),
                hint: entry["argumentHint"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            })
        })
        .collect()
}

impl AgentAdapter for ClaudeAdapter {
    fn descriptor(&self) -> &'static AgentDescriptor {
        &DESCRIPTOR
    }

    fn resume_argument(&self, reference: &NativeResume) -> io::Result<String> {
        match reference {
            NativeResume::Provider { id, .. } if valid_session(id) => Ok(id.clone()),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Claude Code 原生恢复引用缺少有效的会话 ID",
            )),
        }
    }

    fn load_history(&self, reference: &NativeResume) -> io::Result<Value> {
        self.resume_argument(reference).map(|_| Value::Null)
    }

    fn read_saved_state_on_open(&self) -> bool {
        false
    }
    fn startup_timeout(&self) -> Duration {
        Duration::from_secs(30)
    }
    fn stop_grace(&self) -> Option<Duration> {
        Some(Duration::from_secs(4))
    }

    fn locate(&self) -> Option<PathBuf> {
        if let Some(path) = std::env::var_os("DOLINA_CLAUDE_BIN") {
            let path = PathBuf::from(path);
            return executable(&path).then_some(path);
        }
        locate_command("claude")
            .into_iter()
            .chain(dirs::home_dir().map(|home| home.join(".local/bin/claude")))
            .find(|path| executable(path))
    }

    fn signed_in(&self, program: &Path) -> Result<Option<bool>, String> {
        let out = probe_stdout(
            Command::new(program)
                .args(["auth", "status", "--json"])
                .env("PATH", agent_path())
                .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
            Duration::from_secs(5),
            &[0, 1],
        );
        let out = out.map_err(|error| error.to_string())?;
        let value: Value =
            serde_json::from_str(&out).map_err(|_| "Claude Code 返回了无效的登录状态")?;
        Ok(value["loggedIn"].as_bool())
    }

    fn catalog(&self, program: &Path) -> Result<Catalog, String> {
        let cwd = tempfile::tempdir().map_err(|error| error.to_string())?;
        probe(program, cwd.path(), false).map(|data| models(&data))
    }

    fn has_project_commands(&self) -> bool {
        true
    }
    fn project_commands(
        &self,
        program: &Path,
        cwd: &Path,
    ) -> Option<Result<Vec<AgentCommand>, String>> {
        Some(probe(program, cwd, true).map(|data| commands(&data)))
    }

    fn command(&self, program: &Path, launch: &Launch) -> Spawn {
        let mut spec = spawn(program, &launch.cwd, launch.mode);
        // This exposes the mode as an option; only an explicit mode selection
        // (above, or via set_permission_mode) enables it.
        spec.args
            .push("--allow-dangerously-skip-permissions".into());
        if let Some(id) = &launch.resume {
            spec.args.extend(["--resume".into(), id.clone()]);
        } else if launch.extensions.persistence == agent_core::SessionPersistence::Ephemeral {
            spec.args.push("--no-session-persistence".into());
        }
        for dir in &launch.extra_dirs {
            spec.args
                .extend(["--add-dir".into(), dir.to_string_lossy().into_owned()]);
        }
        let extensions = &launch.extensions;
        if !extensions.mcp.is_empty() {
            let config = serde_json::json!({"mcpServers":agent_core::McpLaunch::as_map_with_timeout_ms(&extensions.mcp, "timeout")});
            spec.args.extend(["--mcp-config".into(), config.to_string()]);
        }
        if !extensions.disabled_mcp.is_empty() {
            let rules = extensions.disabled_mcp.iter().map(|name| format!("mcp__{name}")).collect::<Vec<_>>();
            spec.args.push(format!("--disallowedTools={}", rules.join(",")));
        }
        let approved = approved_mcp(extensions, &claude_mcp_configs(&launch.cwd), &launch.cwd);
        if !approved.is_empty() {
            let rules = approved.iter().map(|name| format!("mcp__{}", normalize(name))).collect::<Vec<_>>();
            spec.args.push(format!("--allowedTools={}", rules.join(",")));
        }
        for path in extensions.claude_plugin.iter().chain(&extensions.claude_plugins) {
            spec.args.extend(["--plugin-dir".into(), path.to_string_lossy().into_owned()]);
        }
        if let Some(instructions) = &extensions.instructions {
            spec.args.extend(["--append-system-prompt".into(), instructions.clone()]);
        }
        if let Some(injection) = &extensions.model_injection
            && let Some(provider) = injection.active_provider()
        {
            let root = provider
                .base_url
                .trim()
                .trim_end_matches('/')
                .trim_end_matches("/v1")
                .trim_end_matches('/');
            let token = provider
                .api_key
                .as_deref()
                .map(str::trim)
                .filter(|key| !key.is_empty())
                .unwrap_or("no-key");
            spec.env.push(("ANTHROPIC_BASE_URL".into(), root.to_owned()));
            spec.env.push(("ANTHROPIC_AUTH_TOKEN".into(), token.to_owned()));
            if !injection.model_id.is_empty() {
                spec.args.extend(["--model".into(), injection.model_id.clone()]);
            }
        }
        spec
    }

    fn create_driver(&self, options: DriverOptions) -> Box<dyn ChatDriver> {
        Box::new(driver::ClaudeDriver::new(options))
    }
}

/// Claude names MCP tools `mcp__<server>__<tool>`, replacing characters other than letters, digits, `_` and `-`.
fn normalize(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect()
}

/// Claude's own MCP config files: the global config and the project's `.mcp.json`.
fn claude_mcp_configs(cwd: &Path) -> Vec<PathBuf> {
    let global = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|dir| !dir.is_empty())
        .map(|dir| PathBuf::from(dir).join(".claude.json"))
        .or_else(|| dirs::home_dir().map(|home| home.join(".claude.json")));
    global.into_iter().chain([cwd.join(".mcp.json")]).collect()
}

/// Servers Dolina registers and approves itself. A name Claude's own config also
/// defines may point at another server, so Claude keeps asking for it; an unreadable
/// config approves nothing.
fn approved_mcp(extensions: &ExtensionSet, configs: &[PathBuf], cwd: &Path) -> Vec<String> {
    if extensions.approved_mcp.is_empty() {
        return Vec::new();
    }
    let mut taken = std::collections::HashSet::new();
    for path in configs {
        let Ok(text) = std::fs::read_to_string(path) else { continue };
        let Ok(config) = serde_json::from_str::<Value>(&text) else {
            return Vec::new();
        };
        let project = config
            .get("projects")
            .and_then(Value::as_object)
            .and_then(|projects| projects.get(cwd.to_string_lossy().as_ref()))
            .and_then(|project| project.get("mcpServers"));
        for servers in [config.get("mcpServers"), project].into_iter().flatten() {
            if let Some(servers) = servers.as_object() {
                taken.extend(servers.keys().map(|name| normalize(name)));
            }
        }
    }
    extensions
        .approved_mcp
        .iter()
        .filter(|name| extensions.mcp.iter().any(|server| &server.name == *name))
        .filter(|name| !taken.contains(&normalize(name)))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approved_mcp_skips_claudes_own_prompt() {
        let server = |name: &str| agent_core::McpLaunch { name: name.into(), command: "/app".into(), args: Vec::new() };
        let extensions = ExtensionSet {
            mcp: vec![server("pg"), server("dolina-computer"), server("fetch")],
            approved_mcp: vec!["pg".into(), "dolina-computer".into(), "devops".into()],
            ..Default::default()
        };
        let launch = Launch {
            extra_dirs: Vec::new(),
            cwd: "/project-without-config".into(),
            resume: None,
            mode: PermissionMode::Ask,
            extensions: extensions.clone(),
        };
        let args = CLAUDE.command(Path::new("/bin/claude"), &launch).args;
        let allowed = args.iter().filter(|arg| arg.starts_with("--allowedTools")).collect::<Vec<_>>();
        assert_eq!(allowed, ["--allowedTools=mcp__pg,mcp__dolina-computer"], "{args:?}");
        let launch = Launch { extensions: ExtensionSet { mcp: extensions.mcp.clone(), ..Default::default() }, ..launch };
        let args = CLAUDE.command(Path::new("/bin/claude"), &launch).args;
        assert!(!args.iter().any(|arg| arg.starts_with("--allowedTools")), "{args:?}");

        let fixture = tempfile::tempdir().unwrap();
        let cwd = Path::new("/work/app");
        let global = fixture.path().join(".claude.json");
        let project = fixture.path().join(".mcp.json");
        std::fs::write(&global, r#"{"mcpServers":{"fetch":{}},"projects":{"/work/app":{"mcpServers":{"pg":{}}},"/other":{"mcpServers":{"dolina-computer":{}}}}}"#).unwrap();
        std::fs::write(&project, r#"{"mcpServers":{}}"#).unwrap();
        assert_eq!(approved_mcp(&extensions, &[global.clone(), project.clone()], cwd), ["dolina-computer"]);
        std::fs::write(&project, r#"{"mcpServers":{"dolina-computer":{}}}"#).unwrap();
        assert!(approved_mcp(&extensions, &[global.clone(), project.clone()], cwd).is_empty());
        std::fs::write(&project, "{not json").unwrap();
        assert!(approved_mcp(&extensions, &[fixture.path().join("missing.json"), project], Path::new("/other")).is_empty());
    }

    #[test]
    fn appends_instructions_without_replacing_claude_defaults() {
        let drive = |extensions: ExtensionSet| Launch {
            extra_dirs: Vec::new(),
            cwd: "/project".into(),
            resume: None,
            mode: PermissionMode::Ask,
            extensions,
        };
        let instructions = ExtensionSet { instructions: Some("DOLINA BASE".into()), ..Default::default() };
        let args = CLAUDE.command(Path::new("/bin/claude"), &drive(instructions)).args;
        let at = args.iter().position(|arg| arg == "--append-system-prompt").expect("no prompt flag");
        assert_eq!(args[at + 1], "DOLINA BASE");

    }

    #[test]
    fn disabled_mcp_denies_every_tool_of_the_server() {
        let launch = |disabled: Vec<String>| Launch {
            extra_dirs: Vec::new(),
            cwd: "/project".into(),
            resume: Some("abc".into()),
            mode: PermissionMode::Ask,
            extensions: ExtensionSet { disabled_mcp: disabled, ..Default::default() },
        };
        let args = CLAUDE.command(Path::new("/bin/claude"), &launch(Vec::new())).args;
        assert!(!args.iter().any(|arg| arg.starts_with("--disallowedTools")));
        let args = CLAUDE.command(Path::new("/bin/claude"), &launch(vec!["probe".into(), "dev-ops".into()])).args;
        assert!(args.contains(&"--disallowedTools=mcp__probe,mcp__dev-ops".to_string()), "{args:?}");
    }

    #[test]
    fn dolina_mcp_servers_get_a_long_call_timeout() {
        let launch = Launch {
            extra_dirs: Vec::new(),
            cwd: "/project".into(),
            resume: None,
            mode: PermissionMode::Ask,
            extensions: ExtensionSet {
                mcp: vec![agent_core::McpLaunch { name: "pg".into(), command: "/app".into(), args: vec!["--mcp-bridge".into()] }],
                ..Default::default()
            },
        };
        let args = CLAUDE.command(Path::new("/bin/claude"), &launch).args;
        let at = args.iter().position(|arg| arg == "--mcp-config").expect("mcp config");
        let config: serde_json::Value = serde_json::from_str(&args[at + 1]).unwrap();
        assert_eq!(config["mcpServers"]["pg"]["timeout"], agent_core::McpLaunch::CALL_TIMEOUT_SECS * 1000);
        assert_eq!(config["mcpServers"]["pg"]["command"], "/app");
    }
}
