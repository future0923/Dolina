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
        ModeEntry { mode: PermissionMode::Ask, label: "默认询问", description: "按 Gemini CLI 默认策略，需要权限时询问" },
        ModeEntry { mode: PermissionMode::AcceptEdits, label: "自动接受编辑", description: "自动批准编辑工具，其他操作仍按 Gemini CLI 策略" },
        ModeEntry { mode: PermissionMode::Bypass, label: "YOLO", description: "自动批准工具操作" },
    ],
    default_mode: PermissionMode::Ask,
    read_only_mode: None,
    capabilities: Capabilities {
        steer: false, follow_up: true, compact: false, auto_compaction: false, fork: false, export_html: false,
    },
};

pub struct GeminiAdapter;
pub static GEMINI: GeminiAdapter = GeminiAdapter;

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

fn spawn(program: &Path, cwd: PathBuf) -> Spawn {
    let mut env = gemini_dir().map(|dir| auth_env(&dir.join(".env"))).unwrap_or_default();
    env.push(("NO_BROWSER".into(), "true".into()));
    Spawn { program: program.into(), cwd, args: vec!["--acp".into(), "--approval-mode".into(), "default".into()], env }
}

fn metadata_home(original: Option<&Path>, home: &Path) -> io::Result<()> {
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
    fs::write(target.join("settings.json"), settings.to_string())
}

fn model_catalog(session: &Value) -> Catalog {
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
    let models: Vec<_> = entries.into_iter().map(|(id, name)| model_info(&GEMINI_DIALECT, &id, &name, vec![], None)).collect();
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
        if let Some(path) = std::env::var_os("PEREGRINE_GEMINI_BIN") {
            let path = PathBuf::from(path);
            return agent_core::executable(&path).then_some(path);
        }
        agent_core::locate_command("gemini")
    }

    fn catalog(&self, program: &Path) -> Result<Catalog, String> {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let cwd = temp.path().join("project");
        fs::create_dir(&cwd).and_then(|_| metadata_home(gemini_dir().as_deref(), temp.path()))
            .map_err(|error| format!("无法准备 Gemini CLI 探测：{error}"))?;
        let mut spawn = spawn(program, cwd.clone());
        spawn.env.push((HOME_ENV.into(), temp.path().to_string_lossy().into_owned()));
        let mut probe = Probe::open(DESCRIPTOR.label, &spawn, Duration::from_secs(25)).map_err(|error| error.message)?;
        match probe.call("session/new", json!({"cwd":cwd,"mcpServers":[]})) {
            Ok(session) => {
                let catalog = model_catalog(&session);
                if catalog.models.is_empty() { Err("Gemini CLI 没有返回模型目录".into()) } else { Ok(catalog) }
            }
            Err(error) if error.code == Some(-32000) => Ok(Catalog::default()),
            Err(error) => Err(format!("Gemini CLI 无法列出模型：{}", error.message)),
        }
    }

    fn command(&self, program: &Path, launch: &Launch) -> Spawn {
        let mut spawn = spawn(program, launch.cwd.clone());
        for dir in &launch.extra_dirs {
            if let Some(dir) = dir.to_str().filter(|dir| !dir.contains(',')) {
                spawn.args.push(format!("--include-directories={dir}"));
            }
        }
        spawn
    }

    fn create_driver(&self, options: DriverOptions) -> Box<dyn ChatDriver> {
        Box::new(AcpDriver::new(&GEMINI_DIALECT, options))
    }
}
