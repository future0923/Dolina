//! App-wide discovery, independent catalogs and persisted Agent preferences.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::Duration,
};

pub use agent_core::data_dir;
use agent_core::{AgentCommand, Effort, ModelInfo, StageLog};
use gpui_kit::Global;
use serde::{Deserialize, Serialize};

use crate::agents::{AgentKind, AgentSetup, CANDIDATES};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AgentStatus {
    #[default]
    Checking,
    Ready,
    NeedsLogin,
    Outdated,
    NeedsCheck,
    Missing,
}
impl AgentStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Checking => "正在检测",
            Self::Ready => "已就绪",
            Self::NeedsLogin => "需登录",
            Self::Outdated => "版本过旧",
            Self::NeedsCheck => "需检查",
            Self::Missing => "未安装",
        }
    }
}
#[derive(Default)]
pub struct AgentRuntime {
    pub commands: Vec<AgentCommand>,
    pub binary: Option<PathBuf>,
    pub version: Option<String>,
    pub models: Vec<ModelInfo>,
    pub default_model: Option<ModelInfo>,
    pub default_effort: Option<Effort>,
    pub status: AgentStatus,
    pub error: Option<String>,
}

impl AgentRuntime {
    pub fn probe(agent: AgentKind) -> Self {
        let adapter = agent.adapter();
        let Some(binary) = adapter.locate() else {
            return Self {
                status: AgentStatus::Missing,
                ..Default::default()
            };
        };
        let mut runtime = Self {
            binary: Some(binary.clone()),
            status: AgentStatus::NeedsCheck,
            ..Default::default()
        };
        match agent_core::version(&binary) {
            Ok(version) => runtime.version = Some(version),
            Err(_) if agent.is_plugin() => {}
            Err(error) => {
                runtime.error = Some(error);
                return runtime;
            }
        }
        let outdated = match agent {
            AgentKind::OpenCode => runtime.version.as_deref().is_some_and(agent_acp::version_too_old),
            AgentKind::Gemini => runtime.version.as_deref().is_some_and(agent_acp::gemini_version_too_old),
            _ => false,
        };
        if outdated {
            runtime.status = AgentStatus::Outdated;
            return runtime;
        }
        match (adapter.catalog(&binary), adapter.signed_in(&binary)) {
            (Ok(catalog), Ok(account)) => {
                runtime.models = catalog.models;
                runtime.commands = catalog.commands;
                runtime.default_model = catalog.default_model;
                runtime.default_effort = catalog.default_effort;
                runtime.status =
                    if account == Some(false) || (account.is_none() && runtime.models.is_empty()) {
                        AgentStatus::NeedsLogin
                    } else if runtime.models.is_empty() {
                        AgentStatus::NeedsCheck
                    } else {
                        AgentStatus::Ready
                    };
            }
            (_, Ok(Some(false))) => runtime.status = AgentStatus::NeedsLogin,
            (Err(error), _) | (_, Err(error)) => runtime.error = Some(error),
        }
        runtime
    }
}

pub struct AgentFix {
    pub title: &'static str,
    pub detail: String,
    pub command: &'static str,
    pub action: &'static str,
}

impl AgentFix {
    pub fn for_runtime(agent: AgentKind, runtime: &AgentRuntime) -> Option<Self> {
        let (login, outdated, command, minimum) = match agent {
            AgentKind::OpenCode => ("OpenCode 需要登录", "OpenCode 版本过旧", "opencode auth login", "2.0".to_owned()),
            AgentKind::Gemini => ("Gemini CLI 需要登录", "Gemini CLI 版本过旧", "gemini", agent_acp::GEMINI_MIN_VERSION.to_owned()),
            _ => return None,
        };
        match runtime.status {
            AgentStatus::NeedsLogin => Some(Self {
                title: login,
                detail: "登录后才能列出模型和开始对话。在终端里登录，回来点「重新检测」。".into(),
                command,
                action: "在终端里登录",
            }),
            AgentStatus::Outdated => Some(Self {
                title: outdated,
                detail: format!("Peregrine 需要 {} {minimum} 以上，本机是 {}。升级后点「重新检测」。", agent.setup().name, runtime.version.as_deref().unwrap_or("未知")),
                command: agent.setup().install?,
                action: "在终端里升级",
            }),
            _ => None,
        }
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
struct Preferences {
    preferred_agent: Option<String>,
    disabled_agents: BTreeSet<String>,
    concurrency: Concurrency,
    hidden_models: BTreeSet<String>,
    #[serde(flatten)]
    other: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct Concurrency {
    pub total: usize,
    pub per_agent: usize,
}

impl Default for Concurrency {
    fn default() -> Self { Self { total: 8, per_agent: 4 } }
}

impl Concurrency {
    pub fn can_start(self, running: usize, same_agent: usize) -> bool {
        running < self.total && same_agent < self.per_agent
    }

    pub fn adjust(mut self, total: bool, change: isize) -> Self {
        if total {
            self.total = self.total.saturating_add_signed(change).clamp(1, 16);
            self.per_agent = self.per_agent.min(self.total);
        } else {
            self.per_agent = self.per_agent.saturating_add_signed(change).clamp(1, 16);
            self.total = self.total.max(self.per_agent);
        }
        self
    }
}

fn settings_file() -> PathBuf {
    data_dir().join("settings.json")
}

fn load(path: &Path) -> std::io::Result<Preferences> {
    match std::fs::File::open(path) {
        Ok(file) => serde_json::from_reader(file).map_err(std::io::Error::other),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Preferences::default()),
        Err(error) => Err(error),
    }
}

fn save(path: &Path, preferences: &Preferences) -> std::io::Result<()> {
    let parent = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(temp.as_file_mut(), preferences)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

pub struct AgentHost {
    agents: Vec<(AgentKind, AgentRuntime)>,
    preferences: Preferences,
    preference_error: Option<String>,
    /// Where preferences are saved. Test fixtures keep them in memory only.
    file: Option<PathBuf>,
    pub candidates: Vec<(AgentSetup, Option<PathBuf>)>,
    pub checking: bool,
    pub checked_at: Option<std::time::SystemTime>,
}

impl Global for AgentHost {}

impl AgentHost {
    pub fn new() -> Self {
        let (preferences, preference_error) = match load(&settings_file()) {
            Ok(prefs) => (prefs, None),
            Err(error) => {
                log::warn!("agent preferences unreadable: {error}");
                (Preferences::default(), Some(error.to_string()))
            }
        };
        Self { file: Some(settings_file()), ..Self::with_preferences(preferences, preference_error) }
    }

    #[cfg(all(test, feature = "ui-test"))]
    pub fn fixture() -> Self {
        Self::with_preferences(Preferences::default(), None)
    }

    #[cfg(all(test, feature = "ui-test"))]
    pub fn set_fixture_default(&mut self, agent: AgentKind) {
        self.preferences.preferred_agent = Some(agent.descriptor().id.into());
    }

    #[cfg(all(test, feature = "ui-test"))]
    pub fn set_fixture_concurrency(&mut self, total: usize, per_agent: usize) {
        self.preferences.concurrency = Concurrency { total, per_agent };
    }

    fn with_preferences(preferences: Preferences, preference_error: Option<String>) -> Self {
        Self {
            agents: AgentKind::all().into_iter().map(|agent| (agent, AgentRuntime::default())).collect(),
            preferences,
            preference_error,
            file: None,
            candidates: CANDIDATES.iter().map(|setup| (*setup, None)).collect(),
            checking: false,
            checked_at: None,
        }
    }

    /// A plugin agent not checked yet reads as still checking.
    pub fn get(&self, agent: AgentKind) -> &AgentRuntime {
        static UNCHECKED: std::sync::LazyLock<AgentRuntime> = std::sync::LazyLock::new(AgentRuntime::default);
        self.agents.iter().find(|(kind, _)| *kind == agent).map_or(&*UNCHECKED, |(_, runtime)| runtime)
    }
    pub fn replace(&mut self, agent: AgentKind, value: AgentRuntime) {
        match self.agents.iter_mut().find(|(kind, _)| *kind == agent) {
            Some(entry) => *entry = (agent, value),
            None => self.agents.push((agent, value)),
        }
    }
    /// Drops what was learned about agents whose plugin went away.
    pub fn retain_provided(&mut self) {
        self.agents.retain(|(agent, _)| agent.provided());
    }
    pub fn mark_login_needed(&mut self, agent: AgentKind) {
        if let Some((_, runtime)) = self.agents.iter_mut().find(|(kind, _)| *kind == agent) {
            runtime.status = AgentStatus::NeedsLogin;
        }
    }
    pub fn enabled(&self, agent: AgentKind) -> bool {
        !self
            .preferences
            .disabled_agents
            .contains(agent.descriptor().id)
    }
    pub fn usable(&self, agent: AgentKind) -> bool {
        agent.provided() && self.enabled(agent) && self.get(agent).status == AgentStatus::Ready
    }
    pub fn preferred(&self) -> AgentKind {
        self.preferences
            .preferred_agent
            .as_deref()
            .and_then(AgentKind::from_id)
            .unwrap_or(AgentKind::Pi)
    }
    pub fn default_agent(&self) -> Option<AgentKind> {
        let preferred = self.preferred();
        if self.usable(preferred) {
            Some(preferred)
        } else {
            AgentKind::all().into_iter().find(|agent| self.usable(*agent))
        }
    }
    pub fn draft_agent(&self) -> AgentKind {
        self.default_agent().unwrap_or_else(|| self.preferred())
    }
    pub fn concurrency(&self) -> Concurrency {
        let mut limits = self.preferences.concurrency;
        limits.total = limits.total.clamp(1, 16);
        limits.per_agent = limits.per_agent.clamp(1, limits.total);
        limits
    }

    pub fn adjust_concurrency(&mut self, total: bool, delta: isize) -> Result<(), String> {
        let mut prefs = self.preferences.clone();
        prefs.concurrency = self.concurrency().adjust(total, delta);
        self.persist(prefs)
    }
    /// Model ids hidden from every chat's picker in Settings → 模型.
    pub fn hidden_models(&self) -> &BTreeSet<String> {
        &self.preferences.hidden_models
    }
    pub fn set_hidden<'a>(&mut self, ids: impl IntoIterator<Item = &'a str>, hidden: bool) -> Result<(), String> {
        let mut prefs = self.preferences.clone();
        for id in ids {
            if hidden {
                prefs.hidden_models.insert(id.to_owned());
            } else {
                prefs.hidden_models.remove(id);
            }
        }
        self.persist(prefs)
    }
    fn persist(&mut self, prefs: Preferences) -> Result<(), String> {
        if let Some(error) = &self.preference_error {
            return Err(format!("无法读取原设置，未覆盖文件：{error}"));
        }
        if let Some(file) = &self.file {
            save(file, &prefs).map_err(|error| format!("保存设置失败：{error}"))?;
        }
        self.preferences = prefs;
        Ok(())
    }
    pub fn set_default(&mut self, agent: AgentKind) -> Result<(), String> {
        if !self.usable(agent) {
            return Err("只能将已就绪且启用的智能体设为默认".into());
        }
        let mut prefs = self.preferences.clone();
        prefs.preferred_agent = Some(agent.descriptor().id.into());
        self.persist(prefs)
    }
    pub fn set_enabled(&mut self, agent: AgentKind, enabled: bool) -> Result<(), String> {
        let mut prefs = self.preferences.clone();
        let id = agent.descriptor().id;
        if enabled {
            prefs.disabled_agents.remove(id);
        } else {
            prefs.disabled_agents.insert(id.into());
            if self.preferred() == agent {
                prefs.preferred_agent = AgentKind::all()
                    .into_iter()
                    .find(|a| *a != agent && self.usable(*a))
                    .map(|a| a.descriptor().id.to_owned());
            }
        }
        self.persist(prefs)
    }
}

pub fn stage_dir() -> Option<PathBuf> {
    let isolated = !cfg!(test) || std::env::var_os("PEREGRINE_DATA_DIR").is_some();
    isolated.then(|| data_dir().join("stages"))
}

pub fn prune_stage_logs() {
    if let Some(dir) = stage_dir() {
        StageLog::prune(&dir, Duration::from_secs(7 * 24 * 3600), 200);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_only_to_a_ready_and_enabled_agent() {
        let mut host = AgentHost {
            agents: AgentKind::all().into_iter().map(|agent| (agent, AgentRuntime::default())).collect(),
            preferences: Preferences {
                preferred_agent: Some("codex".into()),
                ..Default::default()
            },
            preference_error: None,
            file: None,
            candidates: Vec::new(),
            checking: false,
            checked_at: None,
        };
        assert_eq!(host.default_agent(), None);
        host.replace(
            AgentKind::Pi,
            AgentRuntime {
                status: AgentStatus::Ready,
                ..Default::default()
            },
        );
        host.replace(
            AgentKind::Codex,
            AgentRuntime {
                status: AgentStatus::Missing,
                ..Default::default()
            },
        );
        assert_eq!(host.default_agent(), Some(AgentKind::Pi));
        assert!(!host.usable(AgentKind::Codex));
        host.replace(
            AgentKind::Codex,
            AgentRuntime {
                status: AgentStatus::Ready,
                ..Default::default()
            },
        );
        assert_eq!(host.default_agent(), Some(AgentKind::Codex));
        host.preferences.disabled_agents.insert("codex".into());
        assert_eq!(host.default_agent(), Some(AgentKind::Pi));
    }

    #[test]
    fn persists_agent_settings_without_discarding_unrelated_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("settings.json");
        std::fs::write(&path, r#"{"concurrency":{"total":5},"unrelated":true}"#).unwrap();
        let mut prefs = load(&path).unwrap();
        prefs.preferred_agent = Some("codex".into());
        prefs.disabled_agents.insert("pi".into());
        save(&path, &prefs).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.preferred_agent.as_deref(), Some("codex"));
        assert!(loaded.disabled_agents.contains("pi"));
        assert_eq!(loaded.concurrency.total, 5);
        assert_eq!(loaded.other["unrelated"], true);
    }

    #[test]
    fn limits_apply_independently_and_steppers_keep_the_range_valid() {
        let limits = Concurrency { total: 4, per_agent: 2 };
        assert!(limits.can_start(3, 1));
        assert!(!limits.can_start(4, 0));
        assert!(!limits.can_start(2, 2));
        let one = limits.adjust(true, -10);
        assert_eq!((one.total, one.per_agent), (1, 1));
        let four = one.adjust(false, 3);
        assert_eq!((four.total, four.per_agent), (4, 4));
    }
}
