//! OpenCode over ACP. Its permission modes are its primary agents: Peregrine
//! adds its own three for one process through `OPENCODE_CONFIG_CONTENT`,
//! merged over the user's configuration, which stays as it is.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_core::{
    AgentAdapter, AgentDescriptor, Capabilities, Catalog, ChatDriver, DriverOptions, Launch, ModeEntry, NativeResume,
    PermissionMode, Spawn,
};
use serde_json::{Value, json};

use crate::dialect::AcpDialect;
use crate::driver::{AcpDriver, available_commands, config_options, effort, model_info};
use crate::probe::Probe;

pub const READ_ONLY_AGENT: &str = "peregrine-readonly";
pub const AUTO_AGENT: &str = "peregrine-auto";
pub const BYPASS_AGENT: &str = "peregrine-bypass";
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
        (PermissionMode::AcceptEdits, AUTO_AGENT),
        (PermissionMode::Bypass, BYPASS_AGENT),
    ],
    auth_method: Some("opencode-login"),
    prefer_resume: true,
    native_read_only: true,
    session_lost,
    retry_meta: Some("opencode/retry"),
};

static DESCRIPTOR: AgentDescriptor = AgentDescriptor {
    id: "opencode",
    label: "OpenCode",
    cli: "opencode",
    modes: &[
        ModeEntry { mode: PermissionMode::ReadOnly, label: "只读", description: "只读文件和搜索，不改文件；运行命令前问你" },
        ModeEntry { mode: PermissionMode::AcceptEdits, label: "自动", description: "改文件直接进行，运行命令前问你" },
        ModeEntry { mode: PermissionMode::Bypass, label: "全部放行", description: "不再询问" },
    ],
    default_mode: PermissionMode::AcceptEdits,
    read_only_mode: Some(PermissionMode::ReadOnly),
    capabilities: Capabilities {
        steer: false,
        follow_up: true,
        compact: false,
        auto_compaction: false,
        fork: false,
        export_html: false,
    },
};

pub struct OpenCodeAdapter;
pub static OPENCODE: OpenCodeAdapter = OpenCodeAdapter;

/// The configuration for one process: the user's own `OPENCODE_CONFIG_CONTENT`, if any, with
/// Peregrine's agents added. An agent starts from allowing everything; its rules, last, decide.
pub fn opencode_config(base: Option<&str>) -> String {
    let mut config = base
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let rule = |action: &str, effect: &str| json!({"action":action,"resource":"*","effect":effect});
    if !config["agents"].is_object() {
        config["agents"] = json!({});
    }
    let agents = &mut config["agents"];
    agents[READ_ONLY_AGENT] = json!({
        "description":"Read-only: reads and searches, edits nothing; asks before commands (Peregrine)",
        "mode":"primary",
        "permissions":[rule("edit","deny"), rule("shell","ask"), rule("external_directory","ask"), rule("subagent","deny")]
    });
    agents[AUTO_AGENT] = json!({
        "description":"Automatic: edits files directly; asks before commands (Peregrine)",
        "mode":"primary",
        "permissions":[rule("edit","allow"), rule("shell","ask"), rule("external_directory","ask"), rule("subagent","ask")]
    });
    agents[BYPASS_AGENT] = json!({
        "description":"Allow everything: nothing is asked (Peregrine)",
        "mode":"primary",
        "permissions":[rule("*","allow")]
    });
    config.to_string()
}

fn environment() -> Vec<(String, String)> {
    let base = std::env::var(CONFIG_ENV).ok();
    if base.as_deref().is_some_and(|text| serde_json::from_str::<Value>(text).ok().is_none_or(|value| !value.is_object())) {
        log::warn!("{CONFIG_ENV} is not a JSON object; OpenCode gets Peregrine's agents only");
    }
    vec![(CONFIG_ENV.into(), opencode_config(base.as_deref())), ("OPENCODE_DISABLE_AUTOUPDATE".into(), "1".into())]
}

fn spawn(program: &Path, cwd: PathBuf) -> Spawn {
    Spawn { program: program.into(), args: vec!["acp".into()], env: environment(), cwd }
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
            "OpenCode {version} 版本过旧，Peregrine 需要 {MIN_MAJOR}.0 以上。在终端运行 npm install -g @opencode/cli 升级。"
        )),
    }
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
        if let Some(path) = std::env::var_os("PEREGRINE_OPENCODE_BIN") {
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
        spawn(program, launch.cwd.clone())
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
    fn the_users_config_content_is_kept_and_peregrines_agents_added() {
        let config: Value =
            serde_json::from_str(&opencode_config(Some(r#"{"model":"x/y","agents":{"mine":{"mode":"primary"}}}"#))).unwrap();
        assert_eq!(config["model"], "x/y");
        assert_eq!(config["agents"]["mine"]["mode"], "primary");
        let read_only = &config["agents"][READ_ONLY_AGENT]["permissions"];
        assert!(read_only.as_array().unwrap().iter().any(|rule| rule["action"] == "edit" && rule["effect"] == "deny"));
        assert_eq!(config["agents"][BYPASS_AGENT]["permissions"][0]["effect"], "allow");
        let plain: Value = serde_json::from_str(&opencode_config(Some("not json"))).unwrap();
        assert!(plain["agents"][AUTO_AGENT].is_object());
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
