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
            description: "只读，先给方案，你同意后再动手",
        },
        ModeEntry {
            mode: PermissionMode::Ask,
            label: "逐项确认",
            description: "改文件和运行命令前都问你",
        },
        ModeEntry {
            mode: PermissionMode::AcceptEdits,
            label: "自动接受编辑",
            description: "改文件直接进行，运行命令前问你",
        },
        ModeEntry {
            mode: PermissionMode::Bypass,
            label: "全部放行",
            description: "不再询问",
        },
    ],
    default_mode: PermissionMode::Ask,
    read_only_mode: None,
    capabilities: Capabilities {
        steer: false,
        follow_up: true,
        compact: false,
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
        PermissionMode::Bypass => "bypassPermissions",
        PermissionMode::ReadOnly => return None,
    })
}

fn mode_from_native(value: &Value) -> Option<PermissionMode> {
    let native = value.as_str()?;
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
            ("CLAUDE_CODE_ENTRYPOINT".into(), "sdk-peregrine".into()),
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
        if let Some(path) = std::env::var_os("PEREGRINE_CLAUDE_BIN") {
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
        }
        for dir in &launch.extra_dirs {
            spec.args
                .extend(["--add-dir".into(), dir.to_string_lossy().into_owned()]);
        }
        spec
    }

    fn create_driver(&self, options: DriverOptions) -> Box<dyn ChatDriver> {
        Box::new(driver::ClaudeDriver::new(options))
    }
}
