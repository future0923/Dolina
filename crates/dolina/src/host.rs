//! App-wide discovery, independent catalogs and persisted Agent preferences.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::Duration,
};

use crate::model_config::UnifiedConfig;
#[cfg(not(test))]
pub use agent_core::data_dir;

// A fixture can commit a real conversation even without a stage log. Never
// let a default unit-test run fall through to the desktop profile.
#[cfg(test)]
pub fn data_dir() -> PathBuf {
    thread_local! {
        static PROFILE: tempfile::TempDir = tempfile::tempdir().expect("create isolated test profile");
    }
    std::env::var_os("DOLINA_DATA_DIR").map(PathBuf::from)
        .unwrap_or_else(|| PROFILE.with(|dir| dir.path().to_owned()))
}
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
    NativeUnavailable,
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
            Self::NativeUnavailable => "原生账号不可用",
            Self::Outdated => "版本过旧",
            Self::NeedsCheck => "检测失败",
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
    /// Short UI diagnostic. Raw CLI errors may include local paths or credentials.
    pub probe_issue: Option<&'static str>,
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
                runtime.probe_issue = Some("无法读取本机版本");
                runtime.error = Some(error);
                return runtime;
            }
        }
        let outdated = match agent {
            AgentKind::OpenCode => runtime.version.as_deref().is_some_and(agent_acp::version_too_old),
            AgentKind::Gemini => runtime
                .version
                .as_deref()
                .is_some_and(agent_acp::gemini_version_too_old),
            _ => false,
        };
        if outdated {
            runtime.status = AgentStatus::Outdated;
            return runtime;
        }
        runtime.with_native_probe(agent, adapter.catalog(&binary), adapter.signed_in(&binary))
    }

    /// Native discovery supplies optional models and commands. It cannot invalidate
    /// a verified built-in CLI when Dolina supplies the provider independently.
    fn with_native_probe(
        mut self,
        agent: AgentKind,
        catalog: Result<agent_core::Catalog, String>,
        account: Result<Option<bool>, String>,
    ) -> Self {
        match (catalog, account) {
            (Ok(catalog), Ok(account)) => {
                self.models = catalog.models;
                // A provider configured in another client is not a subscription.
                // Only offer native OAuth accounts here. Import is explicit.
                let paths = crate::model_config::Paths::detect();
                if matches!(agent, AgentKind::Pi | AgentKind::OpenCode | AgentKind::Codex) {
                    let accounts = paths.native_accounts(agent);
                    self.models.retain(|m| {
                        let id = if agent == AgentKind::OpenCode {
                            m.id.split('/').next().unwrap_or_default()
                        } else {
                            &m.provider
                        };
                        accounts.contains(id)
                    });
                }
                self.commands = catalog.commands;
                self.default_model = catalog
                    .default_model
                    .filter(|m| self.models.iter().any(|x| x.provider == m.provider && x.id == m.id));
                self.default_effort = catalog.default_effort;
                self.status = if account == Some(false) || self.models.is_empty() {
                    AgentStatus::NeedsLogin
                } else {
                    AgentStatus::Ready
                };
            }
            (_, Ok(Some(false))) => self.status = AgentStatus::NeedsLogin,
            (catalog, account) => {
                if AgentKind::BUILTIN.contains(&agent) {
                    self.status = AgentStatus::NativeUnavailable;
                }
                self.probe_issue = Some(if catalog.is_err() { "无法读取本机模型列表" } else { "无法读取账号状态" });
                self.error = catalog.err().or_else(|| account.err());
            }
        }
        self
    }

    pub fn requires_unified_model(&self) -> bool {
        matches!(self.status, AgentStatus::NeedsLogin | AgentStatus::NativeUnavailable)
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
            AgentKind::OpenCode => (
                "OpenCode 需要登录",
                "OpenCode 版本过旧",
                "opencode auth login",
                "2.0".to_owned(),
            ),
            AgentKind::Gemini => (
                "Gemini CLI 需要登录",
                "Gemini CLI 版本过旧",
                "gemini",
                agent_acp::GEMINI_MIN_VERSION.to_owned(),
            ),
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
                detail: format!(
                    "Dolina 需要 {} {minimum} 以上，本机是 {}。升级后点「重新检测」。",
                    agent.setup().name,
                    runtime.version.as_deref().unwrap_or("未知")
                ),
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
    fn default() -> Self {
        Self { total: 8, per_agent: 4 }
    }
}

impl Concurrency {
    pub fn can_start(self, running: usize, same_agent: usize) -> bool {
        running < self.total && same_agent < self.per_agent
    }

    fn normalized(mut self) -> Self {
        self.total = self.total.clamp(1, 16);
        self.per_agent = self.per_agent.clamp(1, self.total);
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
    pub catalog: UnifiedConfig,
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
        let paths = crate::model_config::Paths::detect();
        if let Err(e) = crate::model_config::install_bundle(&paths) {
            log::warn!("Magpie 插件准备失败 {e}");
        }
        Self {
            catalog: crate::model_config::read(&paths),
            file: Some(settings_file()),
            ..Self::with_preferences(preferences, preference_error)
        }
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
            catalog: Default::default(),
            agents: AgentKind::all()
                .into_iter()
                .map(|agent| (agent, AgentRuntime::default()))
                .collect(),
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
        self.agents
            .iter()
            .find(|(kind, _)| *kind == agent)
            .map_or(&*UNCHECKED, |(_, runtime)| runtime)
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
        !self.preferences.disabled_agents.contains(agent.descriptor().id)
    }
    /// Login belongs to the native account. A process that accepts a
    /// Dolina provider can still be selected without that account.
    pub fn status(&self, agent: AgentKind) -> AgentStatus {
        let runtime = self.get(agent);
        if AgentKind::BUILTIN.contains(&agent) && runtime.requires_unified_model() {
            AgentStatus::Ready
        } else {
            runtime.status
        }
    }

    pub fn usable(&self, agent: AgentKind) -> bool {
        agent.provided() && self.enabled(agent) && self.status(agent) == AgentStatus::Ready
    }

    pub fn choices(&self, agent: AgentKind, current: Option<&crate::model_config::Route>) -> Vec<ModelInfo> {
        let mut models: Vec<_> = self
            .catalog
            .providers
            .iter()
            .flat_map(|p| p.models.iter().map(|m| p.info(m)))
            .filter(|m| {
                let r = crate::pane::model_key(m);
                current == Some(&r) || !self.catalog.hidden.contains(&r)
            })
            .collect();
        if !self.catalog.hide_native {
            for a in AgentKind::all() {
                if !self.enabled(a) || self.get(a).status != AgentStatus::Ready {
                    continue;
                }
                for m in &self.get(a).models {
                    if m.provider.starts_with("pg-") {
                        continue;
                    }
                    let mut native = m.clone();
                    native.provider = format!("native:{}:{}", a.descriptor().id, m.provider);
                    models.push(native);
                }
            }
        }
        models.sort_by_key(|m| {
            m.provider.starts_with("native:") && !m.provider.starts_with(&format!("native:{}:", agent.descriptor().id))
        });
        models
    }
    pub fn default_choice(&self, agent: AgentKind) -> Option<ModelInfo> {
        let r = self.catalog.default_model.as_ref()?;
        self.choices(agent, Some(r))
            .into_iter()
            .find(|m| crate::pane::model_key(m) == *r)
    }
    pub fn remember(&mut self, agent: AgentKind, m: &ModelInfo) {
        if self.file.is_none() {
            return;
        }
        let id = agent.descriptor().id.to_owned();
        let route = crate::pane::model_key(m);
        if self.catalog.last.get(&id) == Some(&route) {
            return;
        }
        if let Ok(c) = crate::model_config::change(&crate::model_config::Paths::detect(), |c| {
            c.last.insert(id, route);
            Ok(())
        }) {
            self.catalog.last = c.last;
        }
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
        self.preferences.concurrency.normalized()
    }

    /// Model ids hidden from every chat's picker in Settings → 模型.
    pub fn hidden_models(&self) -> &BTreeSet<String> {
        &self.preferences.hidden_models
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
    let isolated = !cfg!(test) || std::env::var_os("DOLINA_DATA_DIR").is_some();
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
    fn native_probe_errors_do_not_disable_unified_routes_or_authorize_native_fallback() {
        let mut host = AgentHost::with_preferences(Preferences::default(), None);
        for agent in AgentKind::BUILTIN {
            for (catalog, account) in [
                (Err("catalog offline".to_owned()), Ok(None)),
                (Ok(agent_core::Catalog::default()), Err("account offline".to_owned())),
            ] {
                let runtime = AgentRuntime {
                    status: AgentStatus::NeedsCheck,
                    version: Some("3.0.0".into()),
                    ..Default::default()
                }.with_native_probe(agent, catalog, account);
                assert_eq!(runtime.status, AgentStatus::NativeUnavailable);
                assert!(runtime.requires_unified_model());
                assert!(runtime.models.is_empty());
                assert!(AgentFix::for_runtime(agent, &runtime).is_none());
                host.replace(agent, runtime);
                assert!(host.usable(agent));
            }
            for status in [AgentStatus::NeedsCheck, AgentStatus::Outdated, AgentStatus::Missing] {
                host.replace(agent, AgentRuntime { status, ..Default::default() });
                assert!(!host.usable(agent));
            }
        }
    }

    #[test]
    fn defaults_only_to_a_ready_and_enabled_agent() {
        let mut host = AgentHost {
            catalog: Default::default(),
            agents: AgentKind::all()
                .into_iter()
                .map(|agent| (agent, AgentRuntime::default()))
                .collect(),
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
    fn limits_apply_independently_and_saved_values_stay_in_range() {
        let limits = Concurrency { total: 4, per_agent: 2 };
        assert!(limits.can_start(3, 1));
        assert!(!limits.can_start(4, 0));
        assert!(!limits.can_start(2, 2));
        let one = Concurrency { total: 0, per_agent: 3 }.normalized();
        assert_eq!((one.total, one.per_agent), (1, 1));
        let four = Concurrency {
            total: 4,
            per_agent: 10,
        }
        .normalized();
        assert_eq!((four.total, four.per_agent), (4, 4));
    }
}

#[cfg(test)]
#[test]
fn unit_tests_do_not_default_to_the_desktop_profile() {
    if std::env::var_os("DOLINA_DATA_DIR").is_none() {
        assert_ne!(data_dir(), agent_core::data_dir());
        assert_eq!(data_dir(), crate::extensions::root());
        assert_eq!(crate::store::chats_root(), data_dir().join("chats"));
    }
}
