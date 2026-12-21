use std::{fs, io, path::{Path, PathBuf}, time::Duration};

use agent_core::{
    AgentAdapter, AgentDescriptor, Capabilities, Catalog, ChatDriver, DriverOptions, Launch, ModeEntry,
    NativeResume, PermissionMode, Spawn,
};
use serde_json::{Value, json};

use crate::dialect::AcpDialect;
use crate::driver::{AcpDriver, config_options, model_info};
use crate::probe::Probe;

pub const GEMINI_MIN_VERSION: &str = "0.72.0";
const HOME_ENV: &str = "GEMINI_CLI_HOME";
const AUTH_ENV: &[&str] = &[
    "GEMINI_API_KEY", "GOOGLE_API_KEY", "GOOGLE_GEMINI_BASE_URL", "GOOGLE_VERTEX_BASE_URL",
    "GOOGLE_GENAI_USE_VERTEXAI", "GOOGLE_CLOUD_PROJECT", "GOOGLE_CLOUD_LOCATION", "GOOGLE_APPLICATION_CREDENTIALS",
];

pub static GEMINI_DIALECT: AcpDialect = AcpDialect {
    id: "gemini",
    name: "Gemini CLI",
    modes: &[
        (PermissionMode::Ask, "default"),
        (PermissionMode::AcceptEdits, "autoEdit"),
        (PermissionMode::Bypass, "yolo"),
    ],
    auth_method: None,
    prefer_resume: false,
    native_read_only: false,
    session_lost: |message| {
        let message = message.to_ascii_lowercase();
        message.contains("session not found")
            || message.contains("no previous sessions found")
            || message.contains("invalid session identifier")
    },
    retry_meta: None,
    denial_stops_turn: false,
};

static DESCRIPTOR: AgentDescriptor = AgentDescriptor {
    id: "gemini",
    label: "Gemini CLI",
    cli: "gemini",
    modes: &[
        ModeEntry { mode: PermissionMode::Ask, label: "请求审批", description: "按 Gemini CLI 默认策略，需要权限时询问" },
        ModeEntry { mode: PermissionMode::AcceptEdits, label: "自动接受编辑", description: "自动批准编辑工具，其他操作仍按 Gemini CLI 策略" },
        ModeEntry { mode: PermissionMode::Bypass, label: "完全访问", description: "自动批准工具操作" },
    ],
    default_mode: PermissionMode::Ask,
    read_only_mode: None,
    capabilities: Capabilities {
        steer: false, follow_up: true, compact: false, auto_compaction: false, fork: false, export_html: false,
    },
};

pub struct GeminiAdapter;
pub static GEMINI: GeminiAdapter = GeminiAdapter;

impl GeminiAdapter {
    pub fn managed_home(root: &Path) -> PathBuf {
        root.join("gemini-managed")
    }
}

fn version_parts(version: &str) -> Option<((u64, u64, u64), bool)> {
    let version = version.trim().trim_start_matches('v').split('+').next()?;
    let (core, prerelease) = version.split_once('-').map_or((version, false), |(core, _)| (core, true));
    let mut parts = core.split('.');
    Some(((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?), prerelease))
}

pub fn gemini_version_too_old(version: &str) -> bool {
    version_parts(version).is_some_and(|(version, prerelease)| version < (0, 72, 0) || (version == (0, 72, 0) && prerelease))
}

fn gemini_dir() -> Option<PathBuf> {
    std::env::var_os(HOME_ENV).filter(|path| !path.is_empty()).map(PathBuf::from)
        .or_else(dirs::home_dir).map(|home| home.join(".gemini"))
}

fn auth_env(path: &Path) -> Vec<(String, String)> {
    let Ok(entries) = dotenvy::from_path_iter(path) else { return Vec::new() };
    let mut environment = std::collections::BTreeMap::new();
    for (key, value) in entries.filter_map(Result::ok) {
        if AUTH_ENV.contains(&key.as_str()) && std::env::var_os(&key).is_none() {
            environment.insert(key, value);
        }
    }
    environment.into_iter().collect()
}

/// Whether the user's own Gemini trust list explicitly distrusts `cwd`.
/// Mirrors Gemini CLI: the longest matching rule wins, and TRUST_PARENT covers its parent folder.
fn distrusted(rules: &Value, cwd: &Path) -> bool {
    let real = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let cwd = real(cwd);
    let mut best: Option<(usize, &str)> = None;
    for (rule, level) in rules.as_object().into_iter().flatten() {
        let Some(level) = level.as_str() else { continue };
        let path = Path::new(rule);
        let effective = if level == "TRUST_PARENT" { path.parent().unwrap_or(path) } else { path };
        if cwd.starts_with(real(effective)) && best.is_none_or(|(len, _)| rule.len() > len) {
            best = Some((rule.len(), level));
        }
    }
    best.is_some_and(|(_, level)| level == "DO_NOT_TRUST")
}

fn user_distrusts(cwd: &Path) -> bool {
    let file = std::env::var_os("GEMINI_CLI_TRUSTED_FOLDERS_PATH").filter(|path| !path.is_empty()).map(PathBuf::from)
        .or_else(|| gemini_dir().map(|dir| dir.join("trustedFolders.json")));
    file.and_then(|file| fs::read(file).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .is_some_and(|rules| distrusted(&rules, cwd))
}

fn spawn(program: &Path, cwd: PathBuf, native: bool) -> Spawn {
    let mut env = if native {
        gemini_dir().map(|dir| auth_env(&dir.join(".env"))).unwrap_or_default()
    } else {
        Vec::new()
    };
    env.push(("NO_BROWSER".into(), "true".into()));
    Spawn { program: program.into(), cwd, args: vec!["--acp".into(), "--approval-mode".into(), "default".into()], env }
}

/// A policy file denying every tool of the user's own MCP servers turned off for one conversation.
/// System settings files must be root-owned, so `mcp.excluded` can't be added per process; a deny
/// rule from `--policy` keeps the server's tools from being called. Named by content, so it's reused.
fn disabled_mcp_policy(dir: &Path, names: &[String]) -> io::Result<PathBuf> {
    let mut names = names.to_vec();
    names.sort();
    names.dedup();
    let rules = names.iter().map(|name| format!(
        "[[rule]]\ntoolName = \"*\"\nmcpName = {}\ndecision = \"deny\"\npriority = 999\ndenyMessage = \"Turned off for this conversation in Dolina.\"\n",
        Value::from(name.as_str()),
    )).collect::<Vec<_>>().join("\n");
    let digest = rules.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3));
    let path = dir.join(format!("mcp-off-{digest:016x}.toml"));
    if fs::read_to_string(&path).is_ok_and(|existing| existing == rules) {
        return Ok(path);
    }
    fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    io::Write::write_all(&mut file, rules.as_bytes())?;
    file.persist(&path).map_err(|error| error.error)?;
    Ok(path)
}

fn metadata_home(original: Option<&Path>, home: &Path) -> io::Result<Value> {
    let target = home.join(".gemini");
    fs::create_dir(&target)?;
    let mut settings = json!({"general":{"enableAutoUpdate":false},"telemetry":{"enabled":false},"security":{"folderTrust":{"enabled":false}}});
    if let Some(original) = original {
        let config = match fs::read(original.join("settings.json")) {
            Ok(bytes) => serde_json::from_slice::<Value>(&bytes).map_err(io::Error::other)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Value::Null,
            Err(error) => return Err(error),
        };
        for key in ["model", "modelConfigs"] {
            if let Some(value) = config.get(key) { settings[key] = value.clone(); }
        }
        if let Some(auth) = config["security"].get("auth") {
            settings["security"]["auth"] = auth.clone();
        }
        for name in ["oauth_creds.json", "google_accounts.json"] {
            match fs::copy(original.join(name), target.join(name)) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    fs::write(target.join("settings.json"), settings.to_string())?;
    Ok(settings)
}

pub(crate) fn model_catalog(dialect: &AcpDialect, session: &Value) -> Catalog {
    let models = &session["models"];
    let config = config_options(&session["configOptions"]).unwrap_or_default();
    let (current, mut entries) = if let Some(model) = config.into_iter().find(|option| option.category == "model") {
        (model.current, model.options)
    } else {
        let entries = models["availableModels"].as_array().into_iter().flatten().filter_map(|model| {
            let id = model["modelId"].as_str()?;
            Some((id.to_owned(), model["name"].as_str().unwrap_or(id).to_owned()))
        }).collect();
        (models["currentModelId"].as_str().unwrap_or_default().to_owned(), entries)
    };
    if !current.is_empty() && !entries.iter().any(|(id, _)| *id == current) {
        entries.insert(0, (current.clone(), current.clone()));
    }
    let models: Vec<_> = entries.into_iter().map(|(id, name)| model_info(dialect, &id, &name, vec![], None)).collect();
    let default_model = models.iter().find(|model| model.id == current).cloned();
    Catalog { models, default_model, ..Default::default() }
}

impl AgentAdapter for GeminiAdapter {
    fn descriptor(&self) -> &'static AgentDescriptor { &DESCRIPTOR }

    fn resume_argument(&self, reference: &NativeResume) -> io::Result<String> {
        match reference {
            NativeResume::Provider { id, .. } if id.len() == 36 && id.bytes().enumerate().all(|(index, byte)| {
                if matches!(index, 8 | 13 | 18 | 23) { byte == b'-' } else { byte.is_ascii_hexdigit() }
            }) => Ok(id.clone()),
            _ => Err(io::Error::new(io::ErrorKind::InvalidData, "Gemini CLI 原生恢复引用缺少有效的会话 ID")),
        }
    }

    fn load_history(&self, reference: &NativeResume) -> io::Result<Value> {
        self.resume_argument(reference).map(|_| Value::Null)
    }

    fn read_saved_state_on_open(&self) -> bool { false }
    fn startup_timeout(&self) -> Duration { Duration::from_secs(45) }
    fn stop_grace(&self) -> Option<Duration> { Some(Duration::from_secs(3)) }

    fn locate(&self) -> Option<PathBuf> {
        if let Some(path) = std::env::var_os("DOLINA_GEMINI_BIN") {
            let path = PathBuf::from(path);
            return agent_core::executable(&path).then_some(path);
        }
        agent_core::locate_command("gemini")
    }

    fn catalog(&self, program: &Path) -> Result<Catalog, String> {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let cwd = temp.path().join("project");
        let settings = fs::create_dir(&cwd).and_then(|_| metadata_home(gemini_dir().as_deref(), temp.path()))
            .map_err(|error| format!("无法准备 Gemini CLI 探测：{error}"))?;
        let mut spawn = spawn(program, cwd.clone(), true);
        // A stale OAuth preference alone can start an interactive flow even
        // with NO_BROWSER. Never request interactive auth during discovery.
        let dir = temp.path().join(".gemini");
        let auth = settings["security"]["auth"]["selectedType"].as_str();
        let has_env = AUTH_ENV.iter().any(|key| {
            std::env::var_os(key).is_some() || spawn.env.iter().any(|(name, _)| name == key)
        });
        if !dir.join("oauth_creds.json").is_file() && !dir.join("google_accounts.json").is_file()
            && (auth == Some("oauth-personal") || (auth.is_none() && !has_env))
        {
            return Ok(Catalog::default());
        }
        spawn.env.push((HOME_ENV.into(), temp.path().to_string_lossy().into_owned()));
        let mut probe = Probe::open(DESCRIPTOR.label, &spawn, Duration::from_secs(25)).map_err(|error| error.message)?;
        match probe.call("session/new", json!({"cwd":cwd,"mcpServers":[]})) {
            Ok(session) => {
                let catalog = model_catalog(&GEMINI_DIALECT, &session);
                if catalog.models.is_empty() { Err("Gemini CLI 没有返回模型目录".into()) } else { Ok(catalog) }
            }
            Err(error) if error.code == Some(-32000) => Ok(Catalog::default()),
            Err(error) => Err(format!("Gemini CLI 无法列出模型：{}", error.message)),
        }
    }

    fn command(&self, program: &Path, launch: &Launch) -> Spawn {
        let injection = launch.extensions.model_injection.as_ref();
        let mut spawn = spawn(program, launch.cwd.clone(), injection.is_none());
        if let Some(selection) = injection {
            let provider = selection.active_provider().expect("validated model injection");
            // Suppress inherited Google/Vertex defaults, even for a keyless local
            // gateway. Gemini requires a nonempty key in API-key mode.
            spawn.env.extend([
                ("GOOGLE_GENAI_USE_VERTEXAI".into(), "false".into()),
                ("GOOGLE_GENAI_USE_GCA".into(), "false".into()),
                ("GOOGLE_API_KEY".into(), String::new()),
                ("GEMINI_CLI_AUTH_OVERRIDE".into(), "gemini-api-key".into()),
                ("GOOGLE_GEMINI_BASE_URL".into(), provider.base_url.clone()),
                ("GEMINI_API_KEY".into(), provider.api_key.clone().unwrap_or_else(|| "dolina-local".into())),
            ]);
            spawn.args.extend(["-m".into(), selection.model_id.clone()]);
        }
        let home = launch.extensions.gemini_home.clone()
            .or_else(|| injection.map(|_| Self::managed_home(&agent_core::data_dir())));
        if let Some(home) = home {
            spawn.env.push((HOME_ENV.into(), home.to_string_lossy().into_owned()));
        }
        // The user opened this project in Dolina. An untrusted folder would drop every
        // MCP server and refuse the selected approval mode. An explicit distrust stays.
        let trust = if user_distrusts(&launch.cwd) { "false" } else { "true" };
        spawn.env.push(("GEMINI_CLI_TRUST_WORKSPACE".into(), trust.into()));
        for dir in &launch.extra_dirs {
            if let Some(dir) = dir.to_str().filter(|dir| !dir.contains(',')) {
                spawn.args.push(format!("--include-directories={dir}"));
            }
        }
        if !launch.extensions.disabled_mcp.is_empty() {
            match disabled_mcp_policy(&agent_core::data_dir().join("gemini-policies"), &launch.extensions.disabled_mcp) {
                Ok(path) => spawn.args.push(format!("--policy={}", path.display())),
                Err(error) => log::error!("could not turn off Gemini CLI MCP servers for this conversation: {error}"),
            }
        }
        spawn
    }

    fn create_driver(&self, options: DriverOptions) -> Box<dyn ChatDriver> {
        Box::new(AcpDriver::new(&GEMINI_DIALECT, options))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_mcp_becomes_a_reused_deny_policy() {
        let dir = tempfile::tempdir().unwrap();
        let first = disabled_mcp_policy(dir.path(), &["probe".into(), "dev-ops".into(), "probe".into()]).unwrap();
        let again = disabled_mcp_policy(dir.path(), &["dev-ops".into(), "probe".into()]).unwrap();
        assert_eq!(first, again);
        let text = fs::read_to_string(&first).unwrap();
        assert_eq!(text.matches("[[rule]]").count(), 2);
        assert!(text.contains("mcpName = \"dev-ops\"") && text.contains("mcpName = \"probe\""));
        assert!(text.contains("toolName = \"*\"") && text.contains("decision = \"deny\""));
        assert_ne!(disabled_mcp_policy(dir.path(), &["probe".into()]).unwrap(), first);
    }

    #[test]
    fn only_a_conversation_with_disabled_mcp_gets_a_policy() {
        let launch = |disabled: Vec<String>| Launch {
            extra_dirs: Vec::new(), cwd: "/project".into(), resume: None, mode: PermissionMode::Ask,
            extensions: agent_core::ExtensionSet { disabled_mcp: disabled, ..Default::default() },
        };
        assert!(!GEMINI.command(Path::new("/bin/gemini"), &launch(Vec::new())).args.iter().any(|arg| arg.starts_with("--policy")));
    }

    #[test]
    fn an_opened_project_is_trusted_unless_the_user_distrusts_it() {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        let app = work.join("app");
        fs::create_dir_all(&app).unwrap();
        let rules = |pairs: &[(&Path, &str)]| Value::Object(pairs.iter()
            .map(|(path, level)| (path.display().to_string(), Value::from(*level))).collect());
        assert!(!distrusted(&json!({}), &app));
        assert!(distrusted(&rules(&[(&work, "DO_NOT_TRUST")]), &app));
        assert!(!distrusted(&rules(&[(&work, "DO_NOT_TRUST"), (&app, "TRUST_FOLDER")]), &app), "the longer rule wins");
        assert!(distrusted(&rules(&[(&work, "TRUST_FOLDER"), (&app, "DO_NOT_TRUST")]), &app));
        assert!(!distrusted(&rules(&[(&app.join("child"), "TRUST_PARENT"), (&work, "DO_NOT_TRUST")]), &app));
        assert!(!distrusted(&rules(&[(&root.path().join("other"), "DO_NOT_TRUST")]), &app));

        let launch = Launch {
            extra_dirs: Vec::new(), cwd: app.clone(), resume: None, mode: PermissionMode::Ask,
            extensions: agent_core::ExtensionSet::default(),
        };
        let spawn = GEMINI.command(Path::new("/bin/gemini"), &launch);
        assert!(spawn.env.iter().any(|(key, value)| key == "GEMINI_CLI_TRUST_WORKSPACE" && (value == "true" || value == "false")));
    }
}
