use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use agent_core::{
    AgentAdapter, AgentDescriptor, Capabilities, Catalog, ChatDriver, DriverOptions, Launch,
    ModeEntry, ModelInfo, NativeResume, Output, PermissionMode, Process, Spawn,
};
use serde_json::{Value, json};

use crate::driver::{CodexDriver, effort, initialize, request};
mod history;
pub use history::{managed_home, is_managed, show_in_codex};

pub struct CodexAdapter;
pub static CODEX: CodexAdapter = CodexAdapter;

static DESCRIPTOR: AgentDescriptor = AgentDescriptor {
    id: "codex",
    label: "Codex",
    cli: "codex",
    modes: &[
        ModeEntry {
            mode: PermissionMode::ReadOnly,
            label: "仅查看",
            description: "只能看文件，命令在不能写入的沙箱里跑",
        },
        ModeEntry {
            mode: PermissionMode::Ask,
            label: "请求审批",
            description: "可直接读取和搜索，改文件或执行其他命令前询问",
        },
        ModeEntry {
            mode: PermissionMode::AcceptEdits,
            label: "自动接受编辑",
            description: "工作区内可改文件、跑命令，越界时问你",
        },
        ModeEntry {
            mode: PermissionMode::Auto,
            label: "自动审批",
            description: "工作区内直接执行，越界请求交给 AI 审核",
        },
        ModeEntry {
            mode: PermissionMode::Bypass,
            label: "完全访问",
            description: "直接执行命令和编辑，不限制沙箱",
        },
    ],
    default_mode: PermissionMode::Ask,
    read_only_mode: Some(PermissionMode::ReadOnly),
    capabilities: Capabilities {
        steer: true,
        follow_up: false,
        compact: true,
        auto_compaction: false,
        fork: false,
        export_html: false,
    },
};

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(std::env::temp_dir)
}

fn spawn(program: &Path, cwd: PathBuf) -> Spawn {
    Spawn {
        program: program.into(),
        args: vec!["app-server".into()],
        env: vec![],
        cwd,
    }
}

pub(crate) fn model(value: &Value) -> Option<ModelInfo> {
    let id = value["model"]
        .as_str()
        .or_else(|| value["id"].as_str())?
        .to_owned();
    Some(ModelInfo {
        name: value["displayName"].as_str().unwrap_or(&id).to_owned(),
        id,
        provider: "codex".into(),
        input_modalities: value["inputModalities"].as_array().into_iter().flatten()
            .filter_map(Value::as_str).map(str::to_owned).collect(),
        reasoning: value["supportedReasoningEfforts"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        supported_efforts: value["supportedReasoningEfforts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| effort(&entry["reasoningEffort"]))
            .collect(),
        default_effort: effort(&value["defaultReasoningEffort"]),
        ..Default::default()
    })
}

fn apply_configured_default(catalog: &mut Catalog, config: &Value) {
    let Some(id) = config["model"].as_str().filter(|id| !id.is_empty()) else { return; };
    let mut selected = catalog.models.iter().find(|model| model.id == id).cloned()
        .unwrap_or_else(|| ModelInfo { id: id.into(), name: id.into(), provider: "codex".into(), ..Default::default() });
    selected.default_effort = effort(&config["model_reasoning_effort"]).or(selected.default_effort);
    catalog.default_effort = selected.default_effort;
    if !catalog.models.iter().any(|model| model.id == id) {
        catalog.models.push(selected.clone());
    }
    catalog.default_model = Some(selected);
}

#[cfg(test)]
mod catalog_tests {
    use super::*;
    use agent_core::Effort;

    #[test]
    fn configured_model_beats_server_recommendation() {
        let suggested = model(&json!({"model":"recommended","defaultReasoningEffort":"medium"})).unwrap();
        let custom = model(&json!({"model":"gateway/custom","displayName":"Custom"})).unwrap();
        let mut catalog = Catalog { models: vec![suggested.clone(), custom], default_model: Some(suggested),
            default_effort: Some(Effort::Medium), ..Default::default() };
        apply_configured_default(&mut catalog, &json!({"model":"gateway/custom","model_reasoning_effort":"high"}));
        assert_eq!(catalog.default_model.as_ref().unwrap().id, "gateway/custom");
        assert_eq!(catalog.default_model.as_ref().unwrap().name, "Custom");
        assert_eq!(catalog.default_model.unwrap().default_effort, Some(Effort::High));
        assert_eq!(catalog.default_effort, Some(Effort::High));
    }
}

/// Short-lived stdio connection for metadata-only requests. Never starts a
/// conversation or refreshes account credentials.
struct Probe {
    process: Process,
    output: async_channel::Receiver<Output>,
    until: Instant,
    next: u64,
}

impl Probe {
    fn open(program: &Path) -> Result<Self, String> {
        Self::with_capabilities(program, false)
    }

    fn with_capabilities(program: &Path, experimental_api: bool) -> Result<Self, String> {
        Self::connect(program, experimental_api, None)
    }

    fn connect(program: &Path, experimental_api: bool, directory: Option<&Path>) -> Result<Self, String> {
        let mut spec = spawn(program, home());
        if let Some(directory) = directory {
            history::isolate(&mut spec, directory);
        }
        let (process, output) = Process::spawn(&spec).map_err(|e| e.to_string())?;
        let mut probe = Self {
            process,
            output,
            until: Instant::now() + Duration::from_secs(10),
            next: 1,
        };
        let id = probe.next;
        probe.next += 1;
        let mut handshake = initialize(id);
        handshake["params"]["capabilities"]["experimentalApi"] = json!(experimental_api);
        probe.process.write(&handshake).map_err(|e| e.to_string())?;
        probe.receive(id)?;
        probe
            .process
            .write(&json!({"method":"initialized"}))
            .map_err(|e| e.to_string())?;
        Ok(probe)
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next;
        self.next += 1;
        self.process
            .write(&request(id, method, params))
            .map_err(|e| e.to_string())?;
        self.receive(id)
    }

    fn receive(&mut self, id: u64) -> Result<Value, String> {
        while Instant::now() < self.until {
            match self.output.try_recv() {
                Ok(Output::Frame { frame, .. })
                    if frame["id"] == id && frame.get("method").is_none() =>
                {
                    if let Some(result) = frame.get("result") {
                        return Ok(result.clone());
                    }
                    return Err(frame["error"]["message"]
                        .as_str()
                        .unwrap_or("无效的 Codex 响应")
                        .to_owned());
                }
                Ok(Output::Exit(code)) => {
                    return Err(format!("Codex app-server 已退出（{code:?}）"));
                }
                Err(async_channel::TryRecvError::Closed) => {
                    return Err("Codex app-server 已断开".into());
                }
                Err(async_channel::TryRecvError::Empty) => thread::sleep(Duration::from_millis(10)),
                Ok(_) => {}
            }
        }
        Err("Codex app-server 响应超时".into())
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        self.process.shutdown(Duration::from_millis(150));
    }
}

pub fn fork_before(program: &Path, reference: &NativeResume, turn: &str, mode: PermissionMode) -> io::Result<NativeResume> {
    fork_before_with_history(program, reference, turn, mode).map(|(reference, _)| reference)
}

pub fn fork_before_with_history(program: &Path, reference: &NativeResume, turn: &str, mode: PermissionMode) -> io::Result<(NativeResume, Value)> {
    let thread = CODEX.resume_argument(reference)?;
    let mut probe = history::probe_for(program, reference).map_err(io::Error::other)?;
    let source = probe.call("thread/read", json!({"threadId":thread,"includeTurns":true})).map_err(io::Error::other)?;
    let prefix = source["thread"]["turns"].as_array()
        .filter(|_| source["thread"]["id"] == thread)
        .and_then(|turns| turns.iter().position(|item| item["id"] == turn))
        .ok_or_else(|| io::Error::other("无法确认原线程和选中的原生轮次"))?;
    let mut params = json!({
        "threadId":thread,"beforeTurnId":turn,"deferGoalContinuation":true,"ephemeral":false,
        "sandbox":crate::driver::sandbox_mode(mode)
    });
    crate::driver::apply_approval(&mut params, mode);
    let fork = probe.call("thread/fork", params).map_err(io::Error::other)?;
    let new = &fork["thread"];
    let id = new["id"].as_str().filter(|id| *id != thread && uuid::Uuid::parse_str(id).is_ok())
        .ok_or_else(|| io::Error::other("Codex 没有返回独立的分支线程"))?;
    if !new["turns"].as_array().is_some_and(|turns| turns.len() == prefix) {
        return Err(io::Error::other("分支保留的轮次不符，未将它加入会话列表"));
    }
    let path = new["path"].as_str().map(PathBuf::from);
    Ok((NativeResume::Provider { id: id.to_owned(), path }, new.clone()))
}

impl AgentAdapter for CodexAdapter {
    fn descriptor(&self) -> &'static AgentDescriptor {
        &DESCRIPTOR
    }

    fn locate(&self) -> Option<PathBuf> {
        if let Some(override_path) = std::env::var_os("DOLINA_CODEX_BIN") {
            let path = PathBuf::from(override_path);
            return agent_core::executable(&path).then_some(path);
        }
        let mut candidates: Vec<_> = agent_core::locate_command("codex").into_iter().collect();
        if cfg!(target_os = "macos") {
            for dir in [PathBuf::from("/Applications"), home().join("Applications")] {
                let app = dir.join("ChatGPT.app/Contents/Resources");
                candidates.push(app.join("codex-cli/CodexCLI.app/Contents/MacOS/codex"));
                candidates.push(app.join("codex"));
            }
        }
        candidates.into_iter().find(|path| agent_core::executable(path))
    }

    fn catalog(&self, program: &Path) -> Result<Catalog, String> {
        let mut probe = Probe::open(program)?;
        let mut cursor = Value::Null;
        let mut catalog = Catalog::default();
        for _ in 0..32 {
            let page = probe.call("model/list", json!({"cursor":cursor,"limit":100}))?;
            if let Some(values) = page["data"].as_array() {
                for value in values.iter().filter(|v| v["hidden"] != true) {
                    if let Some(model) = model(value) {
                        if value["isDefault"] == true {
                            catalog.default_model = Some(model.clone());
                            catalog.default_effort = effort(&value["defaultReasoningEffort"]);
                        }
                        if !catalog.models.iter().any(|m| m.id == model.id) {
                            catalog.models.push(model);
                        }
                    }
                }
            }
            if page["nextCursor"].is_null() {
                if let Ok(config) = probe.call("config/read", json!({"includeLayers":false})) {
                    apply_configured_default(&mut catalog, &config["config"]);
                }
                return Ok(catalog);
            }
            if page["nextCursor"] == cursor {
                return Err("Codex 模型目录分页未前进".into());
            }
            cursor = page["nextCursor"].clone();
        }
        Err("Codex 模型目录超出探测页数".into())
    }

    fn signed_in(&self, program: &Path) -> Result<Option<bool>, String> {
        let response = Probe::open(program)?.call("account/read", json!({"refreshToken":false}))?;
        Ok(response["requiresOpenaiAuth"]
            .as_bool()
            .map(|required| !required || response["account"].is_object()))
    }

    fn resume_argument(&self, reference: &NativeResume) -> io::Result<String> {
        match reference {
            NativeResume::Provider { id, .. } if uuid::Uuid::parse_str(id).is_ok() => {
                Ok(id.clone())
            }
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Codex 原生恢复引用缺少有效的 thread ID",
            )),
        }
    }

    fn load_history(&self, reference: &NativeResume) -> io::Result<Value> {
        let id = self.resume_argument(reference)?;
        let binary = self
            .locate()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "未找到 Codex"))?;
        let response = history::probe_for(&binary, reference)
            .and_then(|mut probe| {
                probe.call("thread/read", json!({"threadId":id,"includeTurns":true}))
            })
            .map_err(io::Error::other)?;
        if response["thread"]["id"] != id {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Codex 返回了不同的原生 thread",
            ));
        }
        Ok(response["thread"].clone())
    }

    fn read_saved_state_on_open(&self) -> bool {
        false
    }

    fn command(&self, program: &Path, launch: &Launch) -> Spawn {
        let mut spec = spawn(program, launch.cwd.clone());
        if let agent_core::SessionPersistence::Managed(dir) = &launch.extensions.persistence {
            history::isolate(&mut spec, dir);
        }
        if let Some(injection) = &launch.extensions.model_injection
            && let Some(provider) = injection.active_provider()
        {
            let key = provider
                .api_key
                .as_deref()
                .map(str::trim)
                .filter(|key| !key.is_empty())
                .unwrap_or("no-key");
            spec.env.push(("DOLINA_CODEX_API_KEY".into(), key.to_owned()));
        }
        spec
    }

    fn create_driver(&self, options: DriverOptions) -> Box<dyn ChatDriver> {
        Box::new(CodexDriver::new(options))
    }
}
