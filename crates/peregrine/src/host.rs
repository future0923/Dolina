//! Locating the pi binary, installing Peregrine's pi extension, and the
//! app-wide facts every session shares (available models, defaults).

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::Global;
use pi_rpc::{AvailableModels, Command, Model, PiClient, PiConfig, SessionState, ThinkingLevel};

const EXTENSION_SOURCE: &str = include_str!("../assets/peregrine-extension.ts");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalMode {
    /// Read and search only. Every other tool is blocked.
    Read,
    /// Edit files freely, ask before commands and other tools.
    Ask,
    /// Never ask.
    Full,
}

impl ApprovalMode {
    pub const ALL: [ApprovalMode; 3] = [ApprovalMode::Read, ApprovalMode::Ask, ApprovalMode::Full];

    /// The value the extension understands.
    pub fn as_arg(self) -> &'static str {
        match self {
            ApprovalMode::Read => "read",
            ApprovalMode::Ask => "ask",
            ApprovalMode::Full => "full",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ApprovalMode::Read => "只读",
            ApprovalMode::Ask => "执行命令前询问",
            ApprovalMode::Full => "完全访问",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            ApprovalMode::Read => "只读文件和搜索，不做任何改动",
            ApprovalMode::Ask => "改文件直接进行，运行命令前问你",
            ApprovalMode::Full => "不再询问，直接改文件和运行命令",
        }
    }
}

pub struct PiHost {
    pub binary: Option<PathBuf>,
    extension: Option<PathBuf>,
    pub models: Vec<Model>,
    pub default_model: Option<Model>,
    pub default_thinking: ThinkingLevel,
    pub probed: bool,
}

impl Global for PiHost {}

impl PiHost {
    pub fn new() -> Self {
        let extension = install_extension()
            .inspect_err(|error| log::error!("could not install the Peregrine pi extension: {error}"))
            .ok();
        PiHost {
            binary: find_binary(),
            extension,
            models: Vec::new(),
            default_model: None,
            default_thinking: ThinkingLevel::Medium,
            probed: false,
        }
    }

    /// Process settings for one session. `session_file` resumes an existing session.
    pub fn config(&self, cwd: &Path, session_file: Option<&Path>, approval: ApprovalMode) -> Option<PiConfig> {
        let mut args = Vec::new();
        if let Some(extension) = &self.extension {
            args.push("--extension".to_string());
            args.push(extension.display().to_string());
        }
        if let Some(file) = session_file {
            args.push("--session".to_string());
            args.push(file.display().to_string());
        }
        Some(PiConfig {
            binary: self.binary.clone()?,
            cwd: cwd.to_path_buf(),
            args,
            env: vec![("PEREGRINE_APPROVAL".to_string(), approval.as_arg().to_string())],
        })
    }
}

pub struct Probe {
    pub models: Vec<Model>,
    pub state: Option<SessionState>,
}

/// Ask a short-lived pi process for the configured models and defaults.
/// Run it on the background executor: shutting pi down blocks briefly.
pub async fn probe(binary: PathBuf) -> Result<Probe, pi_rpc::PiError> {
    let config = PiConfig {
        binary,
        cwd: crate::store::home_dir(),
        args: vec!["--no-session".to_string()],
        env: Vec::new(),
    };
    let (client, _incoming) = PiClient::spawn(&config)?;
    let models: Result<AvailableModels, _> = client.request_as(Command::GetAvailableModels).await;
    let state: Option<SessionState> = client.request_as(Command::GetState).await.ok();
    client.shutdown(Duration::from_secs(2));
    Ok(Probe { models: models?.models, state })
}

/// Order: `PEREGRINE_PI_BIN`, a `pi` folder next to the executable (bundled
/// builds), the repository's `vendor/pi` (development), then `PATH`.
fn find_binary() -> Option<PathBuf> {
    let name = if cfg!(windows) { "pi.exe" } else { "pi" };
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path) = std::env::var_os("PEREGRINE_PI_BIN") {
        candidates.push(PathBuf::from(path));
    }
    if let Some(exe_dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf)) {
        candidates.push(exe_dir.join("pi").join(name));
        candidates.push(exe_dir.join("../Resources/pi").join(name));
    }
    candidates.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/pi").join(name));
    if let Some(paths) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&paths).map(|dir| dir.join(name)));
    }
    candidates.into_iter().find(|path| path.is_file())
}

/// Write the bundled extension where pi can load it.
fn install_extension() -> std::io::Result<PathBuf> {
    let dir = dirs::data_dir().unwrap_or_else(std::env::temp_dir).join("Peregrine");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("peregrine-extension.ts");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(EXTENSION_SOURCE) {
        std::fs::write(&path, EXTENSION_SOURCE)?;
    }
    Ok(path)
}
