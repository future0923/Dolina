//! OpenCode over ACP. Its permission modes are its primary agents: Dolina
//! adds its own four for one process through `OPENCODE_CONFIG_CONTENT`,
//! merged over the user's configuration, which stays as it is.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agent_core::{
    AgentAdapter, AgentDescriptor, Capabilities, Catalog, ChatDriver, DriverOptions, Launch, ModeEntry, NativeResume,
    PermissionMode, Spawn,
};
use serde_json::{Value, json};

use crate::dialect::AcpDialect;
use crate::driver::{AcpDriver, available_commands, config_options, effort, model_info};
use crate::probe::Probe;

pub const READ_ONLY_AGENT: &str = "dolina-readonly";
pub const ASK_AGENT: &str = "dolina-ask";
pub const AUTO_AGENT: &str = "dolina-auto";
pub const BYPASS_AGENT: &str = "dolina-bypass";
/// OpenCode 2 reads agents and permission rules in the shape `opencode_config` writes.
pub const MIN_MAJOR: u64 = 2;
const CONFIG_ENV: &str = "OPENCODE_CONFIG_CONTENT";

fn session_lost(message: &str) -> bool {
    message.contains("session not found")
}

pub static OPENCODE_DIALECT: AcpDialect = AcpDialect {
    id: "opencode",
    name: "OpenCode",
    modes: &[
        (PermissionMode::ReadOnly, READ_ONLY_AGENT),
        (PermissionMode::Ask, ASK_AGENT),
        (PermissionMode::AcceptEdits, AUTO_AGENT),
        (PermissionMode::Bypass, BYPASS_AGENT),
    ],
    auth_method: Some("opencode-login"),
    prefer_resume: true,
    native_read_only: true,
    session_lost,
    retry_meta: Some("opencode/retry"),
    denial_stops_turn: true,
};

static DESCRIPTOR: AgentDescriptor = AgentDescriptor {
    id: "opencode",
    label: "OpenCode",
    cli: "opencode",
    modes: &[
        ModeEntry { mode: PermissionMode::ReadOnly, label: "仅查看", description: "只看文件和搜索，不改文件，运行命令前问你" },
        ModeEntry { mode: PermissionMode::Ask, label: "请求审批", description: "改文件和运行命令前问你" },
        ModeEntry { mode: PermissionMode::AcceptEdits, label: "自动接受编辑", description: "自动接受编辑，运行命令前问你" },
        ModeEntry { mode: PermissionMode::Bypass, label: "完全访问", description: "不再询问" },
    ],
    default_mode: PermissionMode::Ask,
    read_only_mode: Some(PermissionMode::ReadOnly),
    capabilities: Capabilities {
        steer: false,
        follow_up: true,
        compact: true,
        auto_compaction: false,
        fork: false,
        export_html: false,
    },
};

pub struct OpenCodeAdapter;
pub static OPENCODE: OpenCodeAdapter = OpenCodeAdapter;

const STREAM_DIR_ENV: &str = "DOLINA_OPENCODE_STREAM_DIR";

/// Private, per-process bridge. ACP owns submissions, permissions and tools.
#[derive(Clone)]
pub struct OpenCodeStream(Arc<tempfile::TempDir>, Option<Arc<Publications>>);

#[derive(Default)]
struct Publications {
    issued: std::sync::atomic::AtomicU64,
    commit: std::sync::Mutex<()>,
}

impl OpenCodeStream {
    pub fn install(spawn: &mut Spawn, version: &str) -> io::Result<Option<Self>> {
        Self::install_with_runtime(spawn, version, false)
    }

    pub fn install_with_runtime(spawn: &mut Spawn, version: &str, runtime: bool) -> io::Result<Option<Self>> {
        let mut numbers = version.trim_start_matches('v').split(['.', '-'])
            .take(3).map(|part| part.parse::<u64>().unwrap_or(0));
        let version = (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0), numbers.next().unwrap_or(0));
        if version.0 != 2 || version < (2, 4, 5) { return Ok(None); }
        let directory = tempfile::Builder::new().prefix("dolina-opencode-").tempdir()?;
        let config = spawn.env.iter_mut().find(|(key, _)| key == CONFIG_ENV)
            .ok_or_else(|| io::Error::other("missing OpenCode process config"))?;
        let mut value: Value = serde_json::from_str(&config.1)?;
        if value.get("plugins").is_none() { value["plugins"] = json!([]); }
        let plugins = value["plugins"].as_array_mut().ok_or_else(|| io::Error::other("invalid OpenCode plugin list"))?;
        std::fs::write(directory.path().join("index.ts"), include_str!("opencode_stream.mjs"))?;
        plugins.push(json!(directory.path()));
        config.1 = value.to_string();
        spawn.env.push((STREAM_DIR_ENV.into(), directory.path().to_string_lossy().into_owned()));
        spawn.env.push(("DOLINA_OPENCODE_RUNTIME".into(), if runtime { "1" } else { "0" }.into()));
        Ok(Some(Self(Arc::new(directory), runtime.then(Default::default))))
    }

    pub fn runtime_enabled(&self) -> bool { self.1.is_some() }

    /// Allocate a sequence before dispatch, then read metadata and atomically
    /// publish off the UI thread. A late writer cannot replace a newer snapshot.
    pub fn publication(&self, session: String, probe: agent_core::runtime::SearchProbe, mode: PermissionMode)
        -> Option<impl FnOnce() -> io::Result<()> + Send + 'static> {
        use std::sync::atomic::Ordering;
        let queue = self.1.clone()?;
        let generation = queue.issued.fetch_add(1, Ordering::Relaxed) + 1;
        let dir = self.0.clone();
        Some(move || {
            let (snapshot, valid) = probe.wait_for_snapshot(mode);
            let data = json!({"session": session, "generation":generation, "os":std::env::consts::OS,
                "expires":agent_core::now_ms() + valid.as_millis() as u64,"tools":snapshot,
                "bundled_rg":snapshot.advise_bundled_rg()});
            let mut file = tempfile::NamedTempFile::new_in(dir.path())?;
            serde_json::to_writer(&mut file, &data)?;
            let _writer = queue.commit.lock().unwrap();
            if queue.issued.load(Ordering::Relaxed) == generation {
                file.persist(dir.path().join("runtime.json")).map_err(|e| e.error)?;
            }
            Ok(())
        })
    }

    pub fn watch(&self, id: u64, session: &str, sent_at: u64) -> io::Result<()> {
        let dir = self.0.path();
        std::fs::write(dir.join("request.tmp"), json!({"call":id,"session":session,"sent_at":sent_at}).to_string())?;
        std::fs::rename(dir.join("request.tmp"), dir.join("request.json"))
    }

    pub fn snapshot(&self, id: u64, session: &str, sent_at: u64) -> Option<Value> {
        use std::io::Read as _;
        let mut bytes = Vec::new();
        std::fs::File::open(self.0.path().join("reply.json")).ok()?
            .take(1024 * 1024).read_to_end(&mut bytes).ok()?;
        let value: Value = serde_json::from_slice(&bytes).ok()?;
        if value["call"] != id || value["session"] != session
            || value["inbox_at"].as_u64().is_none_or(|at| at < sent_at)
            || value["started_at"].as_u64().is_none_or(|at| at < sent_at)
            || value["inbox"].as_str().is_none_or(str::is_empty)
        { return None; }
        Some(value)
    }
}

/// The configuration for one process: the user's own `OPENCODE_CONFIG_CONTENT`, if any, with
/// Dolina's agents added. An agent starts from allowing everything; its rules, last, decide.
pub fn opencode_config(base: Option<&str>, disabled_mcp: &[String]) -> String {
    let mut config = base
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    if !disabled_mcp.is_empty() {
        // An inline entry replaces the user's server of the same name; it has to be a complete
        // local entry or OpenCode rejects the whole document.
        let off = json!({"type":"local","command":["/usr/bin/true"],"enabled":false});
        if !config["mcp"].is_object() {
            config["mcp"] = json!({});
        }
        let mcp = &mut config["mcp"];
        let legacy = mcp.as_object().is_some_and(|table| !table.is_empty() && !table.contains_key("servers"));
        if !legacy && !mcp["servers"].is_object() {
            mcp["servers"] = json!({});
        }
        let servers = if legacy { mcp } else { &mut mcp["servers"] };
        for name in disabled_mcp {
            servers[name.as_str()] = off.clone();
        }
    }
    let rule = |action: &str, effect: &str| json!({"action":action,"resource":"*","effect":effect});
    if !config["agents"].is_object() {
        config["agents"] = json!({});
    }
    let agents = &mut config["agents"];
    agents[READ_ONLY_AGENT] = json!({
        "description":"Read-only: reads and searches, edits nothing; asks before commands (Dolina)",
        "mode":"primary",
        "permissions":[rule("edit","deny"), rule("shell","ask"), rule("external_directory","ask"), rule("subagent","deny")]
    });
    agents[ASK_AGENT] = json!({
        "description":"Ask before edits, commands and external access (Dolina)",
        "mode":"primary",
        "permissions":[rule("edit","ask"), rule("shell","ask"), rule("external_directory","ask"), rule("subagent","ask")]
    });
    agents[AUTO_AGENT] = json!({
        "description":"Automatic: edits files directly; asks before commands (Dolina)",
        "mode":"primary",
        "permissions":[rule("edit","allow"), rule("shell","ask"), rule("external_directory","ask"), rule("subagent","ask")]
    });
    agents[BYPASS_AGENT] = json!({
        "description":"Allow everything: nothing is asked (Dolina)",
        "mode":"primary",
        "permissions":[rule("*","allow")]
    });
    config.to_string()
}

fn environment(disabled_mcp: &[String]) -> Vec<(String, String)> {
    let base = std::env::var(CONFIG_ENV).ok();
    if base.as_deref().is_some_and(|text| serde_json::from_str::<Value>(text).ok().is_none_or(|value| !value.is_object())) {
        log::warn!("{CONFIG_ENV} is not a JSON object; OpenCode gets Dolina's agents only");
    }
    vec![(CONFIG_ENV.into(), opencode_config(base.as_deref(), disabled_mcp)), ("OPENCODE_DISABLE_AUTOUPDATE".into(), "1".into())]
}

fn spawn(program: &Path, cwd: PathBuf) -> Spawn {
    spawn_without(program, cwd, &[])
}

fn spawn_without(program: &Path, cwd: PathBuf, disabled_mcp: &[String]) -> Spawn {
    Spawn { program: program.into(), args: vec!["acp".into()], env: environment(disabled_mcp), cwd }
}

/// The major version, from `2.4.4` or `v2.4.4`.
fn major(version: &str) -> Option<u64> {
    version.trim().trim_start_matches('v').split('.').next()?.parse().ok()
}

pub fn version_too_old(version: &str) -> bool {
    major(version).is_some_and(|major| major < MIN_MAJOR)
}

fn check_version(program: &Path) -> Result<(), String> {
    let version = agent_core::version(program)?;
    match major(&version) {
        Some(major) if major >= MIN_MAJOR => Ok(()),
        _ => Err(format!(
            "OpenCode {version} 版本过旧，Dolina 需要 {MIN_MAJOR}.0 以上。在终端运行 npm install -g @opencode/cli 升级。"
        )),
    }
}

/// Read-only fallback for ACP versions that acknowledge a command before its
/// turn. Native export is keyed to the exact session and never submits a prompt.
pub fn completed_command(program: &Path, cwd: &Path, session: &str, sent_at: u64) -> Option<Value> {
    parse_completed_command(&native_export(program, cwd, session)?, session, sent_at)
}

pub fn native_export(program: &Path, cwd: &Path, session: &str) -> Option<Value> {
    if !session.starts_with("ses_") || !session.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
        return None;
    }
    let output = agent_core::probe_stdout_bounded(
        std::process::Command::new(program).args(["session", "export", "--standalone", session])
            .current_dir(cwd).env("PATH", agent_core::agent_path())
            .env("OPENCODE_DISABLE_AUTOUPDATE", "1")
            .env("OPENCODE_DISABLE_PROJECT_CONFIG", "1")
            .env("OPENCODE_DISABLE_MODELS_FETCH", "1"),
        Duration::from_secs(3), &[0], 16 * 1024 * 1024,
    ).ok()?;
    let transcript: Value = serde_json::from_str(&output).ok()?;
    (transcript["info"]["id"] == session).then_some(transcript)
}

pub fn completed_subagent(program: &Path, cwd: &Path, child: &str, parent: &str, sent_at: u64) -> Option<Value> {
    let export = native_export(program, cwd, child)?;
    if export["info"]["parentID"] != parent { return None; }
    let messages = export["messages"].as_array()?;
    let started = messages.iter().rev().find(|message| message["type"] == "user")?["time"]["created"].as_u64()?;
    let mut result = parse_completed_command(&export, child, sent_at)?;
    let ended = messages.last()?["time"]["created"].as_u64()?;
    result["duration_ms"] = json!(ended.checked_sub(started)?);
    Some(result)
}

fn parse_completed_command(export: &Value, session: &str, sent_at: u64) -> Option<Value> {
    if export["info"]["id"] != session { return None; }
    let messages = export["messages"].as_array()?;
    let mut new = messages.iter().enumerate().filter(|(_, message)| {
        message["type"] == "user" && message["time"]["created"].as_u64().is_some_and(|at| at >= sent_at)
    });
    let (first, _) = new.next()?;
    if new.next().is_some() { return None; }
    let turn = &messages[first + 1..];
    let terminal = turn.last()?;
    if terminal["type"] != "idle" { return None; }
    let outcome = terminal["outcome"].as_str()?;
    let text = turn.iter().filter(|message| message["type"] == "assistant" && message["time"]["completed"].is_u64())
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .filter(|part| part["type"] == "text").filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>().join("\n\n");
    Some(json!({"outcome":outcome,"text":text,"idle":terminal["id"]}))
}

impl AgentAdapter for OpenCodeAdapter {
    fn descriptor(&self) -> &'static AgentDescriptor {
        &DESCRIPTOR
    }

    fn resume_argument(&self, reference: &NativeResume) -> io::Result<String> {
        match reference {
            NativeResume::Provider { id, .. }
                if id.starts_with("ses_") && id.len() > 4 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') =>
            {
                Ok(id.clone())
            }
            _ => Err(io::Error::new(io::ErrorKind::InvalidData, "OpenCode 原生恢复引用缺少有效的会话 ID")),
        }
    }

    /// The conversation lives in the local stage logs; OpenCode's own history is not read.
    fn load_history(&self, reference: &NativeResume) -> io::Result<Value> {
        self.resume_argument(reference).map(|_| Value::Null)
    }

    fn read_saved_state_on_open(&self) -> bool {
        false
    }

    /// OpenCode starts its own service and loads its providers' models before it answers.
    fn startup_timeout(&self) -> Duration {
        Duration::from_secs(60)
    }

    fn stop_grace(&self) -> Option<Duration> {
        Some(Duration::from_secs(3))
    }

    fn locate(&self) -> Option<PathBuf> {
        if let Some(path) = std::env::var_os("DOLINA_OPENCODE_BIN") {
            let path = PathBuf::from(path);
            return agent_core::executable(&path).then_some(path);
        }
        let installed = dirs::home_dir().map(|home| home.join(".opencode/bin/opencode"));
        agent_core::locate_command("opencode").into_iter().chain(installed).find(|path| agent_core::executable(path))
    }

    /// Models come from a session's config options, read from a process with an
    /// in-memory database so no session is left in OpenCode's history.
    fn catalog(&self, program: &Path) -> Result<Catalog, String> {
        check_version(program)?;
        self.catalog_at(program, std::env::temp_dir())
    }

    fn has_project_commands(&self) -> bool { true }

    fn project_commands(&self, program: &Path, cwd: &Path) -> Option<Result<Vec<agent_core::AgentCommand>, String>> {
        Some(self.catalog_at(program, cwd.to_owned()).map(|catalog| catalog.commands))
    }

    fn command(&self, program: &Path, launch: &Launch) -> Spawn {
        let mut spawn = spawn_without(program, launch.cwd.clone(), &launch.extensions.disabled_mcp);
        if launch.resume.is_none() && launch.extensions.persistence == agent_core::SessionPersistence::Ephemeral {
            spawn.env.push(("OPENCODE_DB".into(), ":memory:".into()));
        }
        let has_agents = !launch.extensions.opencode_agents.is_empty();
        let has_models = launch.extensions.model_injection.is_some();
        if (has_agents || has_models)
            && let Some((_, config)) = spawn.env.iter_mut().find(|(key, _)| key == CONFIG_ENV)
            && let Ok(mut value) = serde_json::from_str::<Value>(config)
        {
            if has_agents && let Some(agents) = value["agents"].as_object_mut() {
                for (name, agent_cfg) in &launch.extensions.opencode_agents {
                    agents.entry(name.clone()).or_insert_with(|| agent_cfg.clone());
                }
            }
            if let Some(injection) = &launch.extensions.model_injection {
                if !value["provider"].is_object() {
                    value["provider"] = json!({});
                }
                if let Some(providers) = value["provider"].as_object_mut() {
                    for provider in &injection.providers {
                        let (npm, base_url) = if provider.managed {
                            ("@ai-sdk/openai-compatible", provider.v1_url.as_str())
                        } else {
                            match provider.api {
                                agent_core::WireApi::OpenaiCompletions => {
                                    ("@ai-sdk/openai-compatible", provider.v1_url.as_str())
                                }
                                agent_core::WireApi::OpenaiResponses => {
                                    ("@ai-sdk/openai", provider.v1_url.as_str())
                                }
                                agent_core::WireApi::AnthropicMessages => {
                                    ("@ai-sdk/anthropic", provider.v1_url.as_str())
                                }
                                agent_core::WireApi::GoogleGenerativeAi => continue,
                            }
                        };
                        let mut models = serde_json::Map::new();
                        for model in &provider.models {
                            let mut limit = serde_json::Map::new();
                            if model.context_window > 0 {
                                limit.insert("context".into(), json!(model.context_window));
                            }
                            if model.max_tokens > 0 {
                                limit.insert("output".into(), json!(model.max_tokens));
                            }
                            let mut entry = serde_json::Map::new();
                            entry.insert(
                                "name".into(),
                                json!(if model.name.is_empty() { &model.id } else { &model.name }),
                            );
                            if let Some(cost) = model.pricing.as_ref().and_then(agent_core::TokenPricing::per_million) {
                                entry.insert("cost".into(), json!({
                                    "input": cost.input, "output": cost.output,
                                    "cache_read": cost.cache_read, "cache_write": cost.cache_write,
                                }));
                            }
                            if limit.len()==2 {
                                entry.insert("limit".into(), Value::Object(limit));
                            }
                            models.insert(model.id.clone(), Value::Object(entry));
                        }
                        let mut options = serde_json::Map::new();
                        options.insert("baseURL".into(), json!(base_url));
                        if let Some(key) = provider.api_key.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
                            options.insert("apiKey".into(), json!(key));
                        } else {
                            options.insert("apiKey".into(), json!("no-key"));
                        }
                        providers.insert(
                            provider.id.clone(),
                            json!({
                                "npm": npm,
                                "name": provider.name,
                                "options": options,
                                "models": models,
                            }),
                        );
                    }
                }
                if !injection.provider_id.is_empty() && !injection.model_id.is_empty() {
                    value["model"] = json!(format!("{}/{}", injection.provider_id, injection.model_id));
                }
            }
            *config = value.to_string();
        }
        spawn
    }

    fn create_driver(&self, options: DriverOptions) -> Box<dyn ChatDriver> {
        Box::new(AcpDriver::new(&OPENCODE_DIALECT, options))
    }
}

impl OpenCodeAdapter {
    fn catalog_at(&self, program: &Path, cwd: PathBuf) -> Result<Catalog, String> {
        let mut spawn = spawn(program, cwd.clone());
        spawn.env.push(("OPENCODE_DB".into(), ":memory:".into()));
        let mut probe = Probe::open("OpenCode", &spawn, Duration::from_secs(60)).map_err(|error| error.message)?;
        let advertised = probe.init["authMethods"].as_array().into_iter().flatten().any(|method| method["id"] == "opencode-login");
        if advertised && let Err(error) = probe.call("authenticate", json!({"methodId":"opencode-login"})) {
            log::info!("OpenCode authenticate: {}", error.message);
            return Ok(Catalog::default());
        }
        let session = match probe.call("session/new", json!({"cwd":cwd,"mcpServers":[]})) {
            Ok(session) => session,
            // Authentication required: no models until the user signs in.
            Err(error) if error.code == Some(-32000) => return Ok(Catalog::default()),
            Err(error) => return Err(format!("OpenCode 无法列出模型：{}", error.message)),
        };
        let config = config_options(&session["configOptions"]).unwrap_or_default();
        let (efforts, default_effort): (Vec<agent_core::Effort>, _) = config
            .iter()
            .find(|option| option.category == "thought_level")
            .map(|option| (option.options.iter().filter_map(|(value, _)| effort(value)).collect(), effort(&option.current)))
            .unwrap_or_default();
        let commands = probe.commands(&session["sessionId"]).map_or_else(Vec::new, |update| available_commands(&update));
        let mut catalog = Catalog { default_effort, commands, ..Default::default() };
        if let Some(models) = config.iter().find(|option| option.category == "model") {
            for (value, name) in &models.options {
                // Effort levels are reported for the current model only; others learn theirs in a session.
                let mut model = if *value == models.current {
                    model_info(&OPENCODE_DIALECT, value, name, efforts.clone(), default_effort)
                } else {
                    model_info(&OPENCODE_DIALECT, value, name, vec![], None)
                };
                if let Some(images) = probe.init["agentCapabilities"]["promptCapabilities"]["image"].as_bool() {
                    model.input_modalities = if images { vec!["text".into(), "image".into()] } else { vec!["text".into()] };
                }
                if *value == models.current {
                    catalog.default_model = Some(model.clone());
                }
                catalog.models.push(model);
            }
        }
        Ok(catalog)
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_publications_are_opt_in_and_late_writers_cannot_replace_new_data() {
        let mut spec = Spawn { program: "opencode".into(), cwd: "/tmp".into(), args: vec![],
            env: vec![(CONFIG_ENV.into(), "{}".into())] };
        let legacy = OpenCodeStream::install(&mut spec.clone(), "2.4.5").unwrap().unwrap();
        assert!(!legacy.runtime_enabled());
        let feed = OpenCodeStream::install_with_runtime(&mut spec, "2.4.5", true).unwrap().unwrap();
        let probe = agent_core::runtime::SearchProbe::new(&std::process::Command::new("unused"));
        let first = feed.publication("first".into(), probe.clone(), PermissionMode::Ask).unwrap();
        let second = feed.publication("second".into(), probe, PermissionMode::ReadOnly).unwrap();
        second().unwrap();
        first().unwrap();
        let path = feed.0.path().join("runtime.json");
        let value: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(value["session"], "second");
        assert_eq!(value["generation"], 2);
        assert!(value.get("fingerprint").is_none());
    }

    #[test]
    fn private_stream_preserves_user_plugins_and_rejects_stale_snapshots() {
        let mut spec = Spawn { program: "opencode".into(), cwd: "/tmp".into(), args: vec!["acp".into()],
            env: vec![(CONFIG_ENV.into(), r#"{"plugins":["user-plugin"]}"#.into())] };
        assert!(OpenCodeStream::install(&mut spec, "v2.3.0").unwrap().is_none());
        let feed = OpenCodeStream::install(&mut spec, "v2.4.5").unwrap().unwrap();
        let value: Value = serde_json::from_str(&spec.env[0].1).unwrap();
        assert_eq!(value["plugins"][0], "user-plugin");
        assert!(feed.0.path().join("index.ts").is_file());
        feed.watch(7, "ses_test", 100).unwrap();
        std::fs::write(feed.0.path().join("reply.json"), json!({"call":7,"session":"ses_test",
            "started_at":105,"inbox_at":102,"inbox":"inbox-1","text":"visible"}).to_string()).unwrap();
        assert!(feed.snapshot(6, "ses_test", 100).is_none());
        assert!(feed.snapshot(7, "ses_other", 100).is_none());
        assert!(feed.snapshot(7, "ses_test", 103).is_none());
        assert_eq!(feed.snapshot(7, "ses_test", 100).unwrap()["text"], "visible");
    }

    #[test]
    fn detached_result_is_only_read_after_the_matching_native_turn_finishes() {
        let mut transcript = json!({"info":{"id":"ses_test"},"messages":[
            {"type":"user","time":{"created":30}},
            {"type":"assistant","time":{"completed":31},"content":[{"type":"text","text":"old turn"}]},
            {"type":"idle","outcome":"succeeded"},
            {"type":"user","time":{"created":51}},
            {"type":"assistant","time":{"completed":90},"content":[{"type":"reasoning","text":"private thought"},{"type":"text","text":"current reply"}]}
        ]});
        assert!(parse_completed_command(&transcript, "ses_test", 50).is_none());
        transcript["messages"].as_array_mut().unwrap().push(json!({"type":"idle","id":"idle-new","outcome":"succeeded"}));
        assert_eq!(parse_completed_command(&transcript, "ses_test", 50).unwrap()["text"], "current reply");
        assert!(parse_completed_command(&transcript, "ses_other", 50).is_none());
        assert!(parse_completed_command(&transcript, "ses_test", 20).is_none());
    }

    #[test]
    fn the_users_config_content_is_kept_and_dolinas_agents_added() {
        let config: Value =
            serde_json::from_str(&opencode_config(Some(r#"{"model":"x/y","agents":{"mine":{"mode":"primary"}}}"#), &[])).unwrap();
        assert_eq!(config["model"], "x/y");
        assert_eq!(config["agents"]["mine"]["mode"], "primary");
        let read_only = &config["agents"][READ_ONLY_AGENT]["permissions"];
        assert!(read_only.as_array().unwrap().iter().any(|rule| rule["action"] == "edit" && rule["effect"] == "deny"));
        assert_eq!(config["agents"][BYPASS_AGENT]["permissions"][0]["effect"], "allow");
        let plain: Value = serde_json::from_str(&opencode_config(Some("not json"), &[])).unwrap();
        assert!(plain["agents"][AUTO_AGENT].is_object());
        assert_eq!(plain["agents"][ASK_AGENT]["permissions"][0]["effect"], "ask");
        assert_eq!(OPENCODE_DIALECT.mode_of(ASK_AGENT), Some(PermissionMode::Ask));
        assert!(plain.get("mcp").is_none());
    }

    #[test]
    fn disabled_mcp_replaces_the_users_server_for_this_process() {
        let names = ["probe".to_string()];
        let fresh: Value = serde_json::from_str(&opencode_config(None, &names)).unwrap();
        assert_eq!(fresh["mcp"]["servers"]["probe"]["enabled"], false);
        assert_eq!(fresh["mcp"]["servers"]["probe"]["type"], "local");
        let current: Value = serde_json::from_str(&opencode_config(
            Some(r#"{"mcp":{"servers":{"mine":{"type":"remote","url":"https://x"}}}}"#), &names)).unwrap();
        assert_eq!(current["mcp"]["servers"]["mine"]["url"], "https://x");
        assert_eq!(current["mcp"]["servers"]["probe"]["enabled"], false);
        let legacy: Value = serde_json::from_str(&opencode_config(
            Some(r#"{"mcp":{"mine":{"type":"remote","url":"https://x"}}}"#), &names)).unwrap();
        assert_eq!(legacy["mcp"]["probe"]["enabled"], false);
        assert!(legacy["mcp"].get("servers").is_none());
    }

    #[test]
    fn versions_before_2_are_refused() {
        assert_eq!(major("2.4.4"), Some(2));
        assert_eq!(major("v1.14.0"), Some(1));
        assert_eq!(major("garbage"), None);
    }

    #[test]
    fn only_opencode_session_ids_resume() {
        let resume = |id: &str| OPENCODE.resume_argument(&NativeResume::Provider { id: id.into(), path: None });
        assert_eq!(resume("ses_0a1B2c").unwrap(), "ses_0a1B2c");
        assert!(resume("3a5fd58a-1e5a-41de-9c32-e1a73072c961").is_err());
        assert!(resume("ses_").is_err());
        assert!(resume("ses_../x").is_err());
    }
}
