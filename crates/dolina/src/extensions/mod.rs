pub(crate) mod approval;
pub(crate) mod turn_receipt;
pub(crate) mod base_prompt;
mod bridge;
mod work;
pub(crate) mod work_plan;
pub(crate) mod work_context;
mod sharing;
pub(crate) mod jobs;
pub(crate) mod native_commands;
#[cfg(test)]
mod schedule_fixture;
pub(crate) mod service_ui;
pub(crate) mod catalog;
pub(crate) mod claude_commands;
pub(crate) mod claude_plugin;
#[cfg(test)]
mod claude_compat_tests;
pub(crate) mod computer;
pub(crate) mod distill;
mod embedding;
pub(crate) mod history;
pub(crate) mod images;
pub(crate) mod knowledge;
pub(crate) mod mcp_rules;
pub(crate) mod memory;
mod memory_stats;
mod oauth;
pub(crate) mod overrides;
pub(crate) mod plugin_task;
mod plugin_cards;
mod plugin_runtime;
pub(crate) mod project_sources;
pub(crate) mod settings;
mod sources;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use agent_core::{ExtensionSet, McpLaunch};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;

pub(crate) use bridge::run_bridge;
pub(crate) use bridge::shutdown_pool;
pub(crate) use approval::Client as GateClient;
pub(crate) use bridge::Target as BridgeTarget;
pub(crate) use plugin_runtime::run_host as run_plugin_host;

fn headless_program() -> Result<PathBuf> {
    // The test harness itself doesn't handle headless modes. An explicit smoke
    // test can point both subprocesses at the signed product build.
    #[cfg(test)]
    if let Some(path) = std::env::var_os("DOLINA_PLUGIN_TEST_BINARY") {
        return fs::canonicalize(path).map_err(err);
    }
    std::env::current_exe().map_err(err)
}

const VERSION: u32 = 1;
const RESERVE: [&str; 5] = [
    work::SERVER,
    "dolina",
    "dolina-knowledge",
    "dolina-memory",
    "dolina-computer",
];
static WRITE_LOCK: Mutex<()> = Mutex::new(());

pub(crate) type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Overrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<plugin_task::Binding>,
    pub plugin_on: PluginGrants,
    pub group_mcp_on: BTreeMap<String, Transport>,
    pub mcp_off: BTreeSet<String>,
    pub manual_mcp_on: BTreeMap<String, Transport>,
    pub knowledge_off: BTreeSet<String>,
    pub memory_off: bool,
}

pub(crate) type PluginGrants = BTreeMap<String, PathBuf>;

pub(crate) fn manual_skills(root: &Path, project: &Path, grants: &PluginGrants) -> Vec<Skill> {
    let project = canonical(project);
    let Ok(library) = Library::load(root) else {
        return vec![];
    };
    manual_skills_in(root, &library, &project, grants)
}

pub(crate) fn manual_skills_in(root: &Path, library: &Library, project: &Path, grants: &PluginGrants) -> Vec<Skill> {
    let (_, project_skills) = project_sources::sources(root, library, project);
    let mut names = BTreeSet::new();
    library.skills.iter().chain(project_skills.iter())
        .filter(|item| {
            item.on
                && item.slash_only
                && item.scope.includes(&project)
                && library.owner_active(item.owner.as_deref(), &project, grants)
                && item.dir.join("SKILL.md").is_file()
        })
        .filter(|item| names.insert(item.name.clone()))
        .cloned()
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Scope {
    #[default]
    All,
    Project {
        root: PathBuf,
    },
}

impl Scope {
    pub(crate) fn includes(&self, project: &Path) -> bool {
        match self {
            Self::All => true,
            Self::Project { root } => root == project,
        }
    }

    pub(crate) fn label(&self) -> String {
        match self {
            Self::All => "所有项目".into(),
            Self::Project { root } => root.display().to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub(crate) enum Transport {
    Stdio { argv: Vec<String> },
    Http { url: String },
    Plugin {
        manifest: PathBuf,
        sha256: String,
        entry: String,
    },
}

impl Transport {
    pub(crate) fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        if text.starts_with("https://") || text.starts_with("http://") {
            let url = reqwest::Url::parse(text).map_err(err)?;
            if url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err("网址不能包含帐密、查询参数或片段".into());
            }
            if url.scheme() == "http"
                && !matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
            {
                return Err("非本机 MCP 服务必须使用 HTTPS".into());
            }
            return Ok(Self::Http {
                url: url.to_string(),
            });
        }
        let argv = shell_words::split(text).map_err(err)?;
        if argv.first().is_none_or(String::is_empty) {
            return Err("请输入命令或 HTTP 地址".into());
        }
        Ok(Self::Stdio { argv })
    }

    pub(crate) fn label(&self) -> String {
        match self {
            Self::Stdio { argv } => shell_words::join(argv),
            Self::Http { url } => url.clone(),
            Self::Plugin { entry, .. } => format!("Dolina JavaScript · {entry}"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct McpOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imported_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dynamic_registration: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relogin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents: Option<BTreeSet<String>>,
    pub manual: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret_bundle: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Mcp {
    pub name: String,
    #[serde(flatten)]
    pub transport: Transport,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub scope: Scope,
    pub on: bool,
    #[serde(default)]
    pub allowed: Option<Vec<String>>,
    #[serde(default)]
    pub secret_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_client: Option<oauth::OAuthClient>,
    #[serde(default, flatten)]
    pub options: McpOptions,
    #[serde(default)]
    pub ask_writes: bool,
    #[serde(default)]
    pub blocked: BTreeSet<String>,
    #[serde(default)]
    pub per_session: bool,
    #[serde(default = "default_mcp_idle")]
    pub idle_minutes: u16,
}

impl Mcp {
    // Imported catalogs require an explicitly inspected set. A missing
    // allowlist on a manually configured server retains its original meaning.
    fn listed_tool(&self, name: &str) -> bool {
        self.allowed.as_ref().map_or(self.options.imported_from.is_none(),
            |names| names.iter().any(|tool| tool == name))
    }
}

pub(crate) mod read_recovery;

pub(crate) struct ReadMcp(approval::Gate);

impl ReadMcp {
    pub(crate) fn open(root: &Path, project: &Path, server: Mcp) -> Result<Self> {
        Self::open_projection(root, project, server, false)
    }
    pub(crate) fn open_projection(root: &Path, project: &Path, server: Mcp, independent: bool) -> Result<Self> {
        let session = PathBuf::from(agent_core::ConversationId::new_v4().to_string());
        let broker = bridge::Broker::new(
            root, project, &session, &session.to_string_lossy(), vec![server], true,
        )
        .host_read().projection(independent);
        let gate = approval::Gate::with_broker(Some(broker))?;
        gate.begin_with_project_rules(false, false);
        Ok(Self(gate))
    }

    pub(crate) fn call(&self, server: &str, tool: &str, args: &serde_json::Value) -> Result<serde_json::Value> {
        read_recovery::bounded(|| self.call_once(server, tool, args))
    }

    pub(crate) fn call_once(&self, server: &str, tool: &str, args: &serde_json::Value)
        -> std::result::Result<serde_json::Value, dolina_gpui::read_recovery::ReadFailure>
    {
        let result = self.0.client().call(server, tool, args)
            .map_err(|_| "连不上 MCP 服务，请检查服务是否在运行")?;
        read_recovery::decode(result)
    }
}

/// A declarative service cannot grant itself a gesture. Only an actual
/// control in the paired, linked surface can opt in to a single invocation.
pub(crate) fn service_action(root: &Path, project: &Path, plugin: &Plugin, server: Mcp, tool: &str,
    args: serde_json::Value, linked_buttons: &'static [&'static str]) -> Result<serde_json::Value> {
    if server.owner.as_deref() != Some(&plugin.id) { return Err("插件服务已变化".into()); }
    if !plugin.active(project, &Default::default())
        || !server.on || server.options.manual || !server.scope.includes(project)
        || server.blocked.contains(tool)
        || server.allowed.as_ref().is_some_and(|names| !names.iter().any(|name| name == tool))
    {
        return Err("插件操作不可用".into());
    }
    if !server.ask_writes { return Err(format!("请在设置 → MCP 服务 → {} 启用写操作后再运行", server.name)); }
    let explicit = plugin.declarations.tool(&server.name, tool).filter(|spec| spec.user_action);
    let button = if let Some(spec) = explicit {
        use crate::plugins::declarative::ToolCategory;
        if !linked_buttons.contains(&tool) || !matches!(&server.transport, Transport::Stdio { .. })
            || !matches!(spec.category, Some(ToolCategory::Execute | ToolCategory::Device | ToolCategory::Destructive)) {
            return Err("此操作未绑定到当前插件的界面按钮".into());
        }
        true
    } else {
        plugin.declarations.user_actions(&server.name).contains(&tool)
    };
    if !button {
        let job = plugin.declarations.surface_job(&server.name, tool).ok_or("此工具不是可执行的页面任务")?;
        if !matches!(&server.transport, Transport::Stdio { .. })
            || !dolina_plugin_api::jobs::accepts(&job.input, &args)
            || args.to_string().len() > 8192
        {
            return Err("页面任务的服务或输入不符合声明".into());
        }
    }
    let name = server.name.clone();
    let id = agent_core::ConversationId::new_v4().to_string();
    let broker = bridge::Broker::new(root, project, Path::new(&id), &id, vec![server], false);
    let broker = if button { broker.user_gesture() } else { broker.host_job() };
    let gate = approval::Gate::with_broker(Some(broker))?;
    gate.begin_with_project_rules(true, !button);
    let client = gate.client();
    let result = std::thread::scope(|scope| {
        let task = scope.spawn(|| client.call(&name, tool, &args));
        let mut denied = false;
        while !task.is_finished() {
            if let Some(prompt) = gate.pending() {
                denied |= !button;
                gate.decide(prompt.id, button && prompt.server == name && prompt.tool == tool && prompt.app.is_none());
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let response = task.join().map_err(|_| "运行服务已退出")?;
        if denied {
            return Err("此任务没有可用的项目授权，请在当前项目的对话中审核后再试".to_owned());
        }
        response
    })?;
    if result["isError"] == true { return Err(result["content"][0]["text"].as_str().unwrap_or("启动失败").into()); }
    Ok(result)
}

pub(crate) const fn default_mcp_idle() -> u16 {
    10
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Skill {
    pub id: String,
    pub name: String,
    pub description: String,
    pub dir: PathBuf,
    pub slash_only: bool,
    pub owner: Option<String>,
    pub scope: Scope,
    pub on: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SkillSource>,
    /// The agents that get it, every agent when none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<BTreeSet<String>>,
}

impl Skill {
    pub(crate) fn for_agent(&self, agent: &str) -> bool {
        self.agents.as_ref().is_none_or(|agents| agents.contains(agent))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SkillSource {
    pub repo: String,
    pub path: String,
    pub sha: String,
    #[serde(default)]
    pub tree: String,
    #[serde(default)]
    pub checked_at: u64,
    #[serde(default)]
    pub check_failed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<SkillUpdate>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SkillUpdate {
    pub sha: String,
    pub committed_at: u64,
    pub subject: String,
    #[serde(default)]
    pub removed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<SkillFileChange>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SkillFileChange {
    pub path: String,
    pub change: FileChange,
    #[serde(default)]
    pub script: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum FileChange {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Plugin {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop: Option<String>,
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub dir: PathBuf,
    pub scope: PluginScope,
    pub on: bool,
    #[serde(default)]
    pub source: Option<PluginSource>,
    #[serde(default)]
    pub sha: Option<String>,
    #[serde(default, skip_serializing_if = "crate::plugins::declarative::Contributions::is_empty")]
    pub declarations: crate::plugins::declarative::Contributions,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub claude_commands: Vec<claude_commands::Command>,
    #[serde(default)]
    pub claude: claude_plugin::Contributions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<crate::plugins::review::Review>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_tasks: Option<crate::plugins::review::Review>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum PluginScope {
    #[default]
    All,
    Project { root: PathBuf },
    Manual,
}

impl PluginScope {
    pub(crate) fn label(&self) -> String {
        match self {
            Self::All => Scope::All.label(),
            Self::Project { root } => root.display().to_string(),
            Self::Manual => "只在手动开启时".into(),
        }
    }
}

impl Plugin {
    // Only shared permission/page code sees both. Worker-only dispatch, job
    // discovery, runtime selection and developer tools keep using `worker`.
    pub(crate) fn review(&self) -> Option<&crate::plugins::review::Review> {
        self.native_tasks.as_ref().or(self.worker.as_ref())
    }

    pub(crate) fn review_mut(&mut self) -> Option<&mut crate::plugins::review::Review> {
        self.native_tasks.as_mut().or(self.worker.as_mut())
    }

    pub(crate) fn active(&self, project: &Path, grants: &PluginGrants) -> bool {
        self.on && !crate::plugins::desktop::quarantined(self) && match &self.scope {
            PluginScope::All => true,
            PluginScope::Project { root } => root == project,
            PluginScope::Manual => grants.get(&self.id) == Some(&self.dir),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum PluginSource {
    Direct { location: String },
    Market { market: Market, entry: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Base {
    pub id: String,
    pub name: String,
    pub dir: PathBuf,
    pub owner: Option<String>,
    pub scope: Scope,
    pub on: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Market {
    pub name: String,
    pub url: String,
}

/// How an agent's own skill reaches the other agents. Shared with all of them by default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct AgentShare {
    pub off: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents: Option<BTreeSet<String>>,
}

impl AgentShare {
    pub(crate) fn reaches(&self, agent: &str) -> bool {
        !self.off && self.agents.as_ref().is_none_or(|agents| agents.contains(agent))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Library {
    pub v: u32,
    pub revision: u64,
    pub mcp: Vec<Mcp>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mcp_write_rules: Vec<mcp_rules::Rule>,
    pub skills: Vec<Skill>,
    /// Agents' own skills, keyed by `OwnedEntry::share_key`. Missing means shared.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_skills: BTreeMap<String, AgentShare>,
    pub plugins: Vec<Plugin>,
    pub plugin_previous: std::collections::BTreeMap<String, Plugin>,
    // Keep malformed proof material intact and disable only affected Workers.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub market_reviews: BTreeMap<String, serde_json::Value>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub plugin_settings: BTreeMap<String, crate::plugins::declarative::Values>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub project_reviews: Vec<project_sources::Review>,
    pub knowledge: Vec<Base>,
    pub history: bool,
    pub knowledge_urls: std::collections::BTreeMap<String, String>,
    pub markets: Vec<Market>,
    pub skill_index: bool,
    pub merge_mcp: bool,
    pub memory: bool,
    /// New conversations open with a digest of the memories in use.
    pub memory_digest: bool,
    /// The digest gives each memory's reason too.
    pub memory_digest_why: bool,
    /// The memories are tidied each night.
    pub memory_tidy: bool,
    /// What is learned from conversations is in use at once, unconfirmed.
    pub memory_keep: bool,
    pub distill: Option<distill::Settings>,
    /// How hard the learning model thinks; empty is its default.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub distill_effort: String,
    /// How many days back 「立即读取」 reads conversations.
    pub distill_days: u32,
    #[serde(alias = "semantic", deserialize_with = "embedding::read_mode")]
    pub embedding: embedding::Mode,
    pub top_k: usize,
}

impl Default for Library {
    fn default() -> Self {
        Self {
            v: VERSION,
            revision: 0,
            mcp: vec![],
            mcp_write_rules: vec![],
            skills: vec![],
            agent_skills: Default::default(),
            plugins: vec![],
            plugin_previous: Default::default(),
            market_reviews: Default::default(),
            plugin_settings: Default::default(),
            project_reviews: vec![],
            knowledge: vec![],
            history: false,
            knowledge_urls: Default::default(),
            markets: vec![
                Market {
                    name: "Claude 官方".into(),
                    url: "https://github.com/anthropics/claude-plugins-official".into(),
                },
                Market {
                    name: "Codex 官方".into(),
                    url: "https://github.com/openai/plugins".into(),
                },
            ],
            skill_index: true,
            merge_mcp: true,
            memory: true,
            memory_digest: true,
            memory_digest_why: true,
            memory_tidy: true,
            memory_keep: false,
            distill: None,
            distill_effort: String::new(),
            distill_days: 7,
            embedding: Default::default(),
            top_k: 6,
        }
    }
}

// A single read-only snapshot per UI thread. Actions and background work
// still use Library::load, including every permission and update check.
struct DisplayLibrary {
    root: PathBuf,
    change: u64,
    loaded: std::time::Instant,
    library: std::rc::Rc<Library>,
}

impl Library {
    pub(crate) fn for_display(root: &Path) -> Result<std::rc::Rc<Self>> {
        thread_local! {
            static LAST: std::cell::RefCell<Option<DisplayLibrary>> = const { std::cell::RefCell::new(None) };
        }
        let change = library_change();
        // In-process saves invalidate immediately. Recheck external changes
        // and market policy periodically even during continuous scrolling.
        if let Some(library) = LAST.with_borrow(|last| {
            last.as_ref().filter(|entry| entry.root == root && entry.change == change
                && entry.loaded.elapsed() < std::time::Duration::from_millis(250))
                .map(|entry| entry.library.clone())
        }) {
            return Ok(library);
        }
        let library = std::rc::Rc::new(Self::load(root)?);
        LAST.set(Some(DisplayLibrary { root: root.to_owned(), change, loaded: std::time::Instant::now(), library: library.clone() }));
        Ok(library)
    }

    pub(crate) fn load(root: &Path) -> Result<Self> {
        let mut state = read_json::<Self>(&root.join("library.json"))?.unwrap_or_default();
        if state.v != VERSION {
            return Err(format!("不支持的扩展库版本：{}", state.v));
        }
        if state.skills.iter().any(|item| !valid_id(&item.id))
            || state.knowledge.iter().any(|item| !valid_id(&item.id))
            || state.plugins.iter().any(|item| {
                !valid_id(&item.id) && !crate::plugins::manifest::namespace_id(&item.id)
            })
            || state
                .mcp
                .iter()
                .any(|item| validate_server_name(&item.name).is_err())
        {
            return Err("扩展库含有不合法的标识符".into());
        }
        catalog::market_worker::apply_policy(root, &mut state);
        Ok(state)
    }

    pub(crate) fn update<T>(root: &Path, action: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let _lock = WRITE_LOCK.lock().map_err(err)?;
        let mut state = Self::load(root)?;
        let page_scopes = state.plugins.iter().filter(|plugin| plugin.review().is_some_and(|worker| !worker.approved_views.is_empty()))
            .map(|plugin| (plugin.id.clone(), (plugin.dir.clone(), plugin.scope.clone(), plugin.on)))
            .collect::<BTreeMap<_, _>>();
        let bundles: Vec<_> = state.mcp.iter().filter_map(|server| server.options.secret_bundle.clone()).collect();
        let http_before: Vec<_> = state.mcp.iter()
            .filter(|server| matches!(server.transport, Transport::Http { .. })).cloned().collect();
        let value = action(&mut state)?;
        catalog::market_worker::apply_policy(root, &mut state);
        mcp_rules::prune(&mut state);
        state.revision = state.revision.checked_add(1).ok_or("扩展库版本溢出")?;
        for plugin in &mut state.plugins {
            if let Some((snapshot, scope, enabled)) = page_scopes.get(&plugin.id)
                && *snapshot == plugin.dir && (*scope != plugin.scope || *enabled != plugin.on)
                && let Some(worker) = plugin.review_mut()
            {
                for epoch in worker.view_epochs.values_mut() { *epoch = state.revision; }
            }
        }
        let desktop = crate::plugins::desktop::prepare(root, &state, false)?;
        let path = root.join("library.json");
        if path.exists() {
            fs::copy(&path, root.join("library.json.bak")).map_err(err)?;
        }
        write_json(&path, &state)?;
        bridge::retire_replaced_stdio(root, &state.mcp);
        crate::plugins::desktop::publish(desktop);
        LIBRARY_CHANGE.fetch_add(1, std::sync::atomic::Ordering::Release);
        if root == self::root() && crate::agents::sync_plugins(&state) {
            crate::agents::mark_changed();
        }
        for bundle in bundles {
            if !state.mcp.iter().any(|s| s.options.secret_bundle.as_ref() == Some(&bundle)) {
                crate::model_config::keychain_delete(&crate::model_config::Paths::detect(), &bundle);
            }
        }
        for old in http_before {
            if let Transport::Http { url } = &old.transport
                && !state.mcp.iter().any(|item| item.name == old.name && item.transport == old.transport && item.oauth_client == old.oauth_client)
                && let Ok(binding) = oauth::Binding::new(root, &old.name, url, old.oauth_client.as_ref())
            {
                binding.remove();
            }
            if !state.mcp.contains(&old) || old.owner.as_ref().is_some_and(|id| !state.plugins.iter().any(|p| p.id == *id && p.on)) {
                bridge::retire_http(root, &old.name);
            }
        }
        crate::plugins::worker::sync(root, &state);
        Ok(value)
    }

    pub(crate) fn owner_active(
        &self, owner: Option<&str>, project: &Path, grants: &PluginGrants,
    ) -> bool {
        owner.is_none_or(|owner| {
            self.plugins
                .iter()
                .any(|item| item.id == owner && item.active(project, grants))
        })
    }

    pub(crate) fn add_mcp(&mut self, name: &str, transport: Transport) -> Result<()> {
        validate_server_name(name)?;
        if self.mcp.iter().any(|item| same_server(&item.name, name)) {
            return Err("已有同名 MCP 服务".into());
        }
        self.mcp.push(Mcp {
            name: name.into(),
            transport,
            owner: None,
            scope: Scope::All,
            on: true,
            allowed: None,
            options: Default::default(), oauth_client: None, secret_name: None,
            ask_writes: false,
            blocked: BTreeSet::new(),
            per_session: false,
            idle_minutes: default_mcp_idle(),
        });
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn display_snapshot_follows_saves_and_is_isolated_from_actions() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let start = library_change();
    let since = std::time::Instant::now();
    let first = Library::for_display(a.path()).unwrap();
    let same = Library::for_display(a.path()).unwrap();
    if library_change() == start && since.elapsed() < std::time::Duration::from_millis(250) {
        assert!(std::rc::Rc::ptr_eq(&first, &same));
    }
    Library::update(a.path(), |state| { state.memory = false; Ok(()) }).unwrap();
    assert!(!Library::for_display(a.path()).unwrap().memory);
    assert!(Library::for_display(b.path()).unwrap().memory);
    fs::write(b.path().join("library.json"), b"{").unwrap();
    assert!(Library::load(b.path()).is_err());
    assert!(Library::for_display(a.path()).is_ok());
    assert!(Library::for_display(b.path()).is_err());
}

static LIBRARY_CHANGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn library_change() -> u64 {
    LIBRARY_CHANGE.load(std::sync::atomic::Ordering::Acquire)
}

/// An MCP service installed by a plugin, as seen by conversation views.
pub(crate) struct PluginService {
    pub owner: String,
    pub server: String,
    pub name: String,
    pub declarations: crate::plugins::declarative::Contributions,
}

/// Plugin-owned services, reread only after the library changes.
pub(crate) fn plugin_services() -> std::sync::Arc<Vec<PluginService>> {
    static CACHE: std::sync::Mutex<Option<(u64, std::sync::Arc<Vec<PluginService>>)>> = std::sync::Mutex::new(None);
    let change = library_change();
    let Ok(mut cache) = CACHE.lock() else { return Default::default() };
    if let Some((at, services)) = cache.as_ref() && *at == change {
        return services.clone();
    }
    let services: Vec<PluginService> = Library::load(&root()).map(|library| library.mcp.iter().filter_map(|server| {
        let plugin = library.plugins.iter().find(|p| server.owner.as_ref() == Some(&p.id))?;
        Some(PluginService { owner: plugin.id.clone(), server: server.name.clone(), name: plugin.name.clone(),
            declarations: plugin.declarations.clone() })
    }).collect()).unwrap_or_default();
    let services = std::sync::Arc::new(services);
    *cache = Some((change, services.clone()));
    services
}

// Conversation rows need a label or icon, not a copy of every tool declaration.
pub(crate) fn with_plugin_service<T>(server: &str, read: impl FnOnce(&PluginService) -> T) -> Option<T> {
    plugin_services().iter().find(|service| same_server(&service.server, server)).map(read)
}

pub(crate) fn root() -> PathBuf {
    crate::host::data_dir()
}

pub(crate) fn err(error: impl std::fmt::Display) -> String {
    error.to_string()
}

pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(err),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(err(error)),
    }
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    write_private(path, &serde_json::to_vec_pretty(value).map_err(err)?)
}

pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or("缺少父目录")?;
    fs::create_dir_all(parent).map_err(err)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(err)?;
    temp.write_all(bytes).map_err(err)?;
    temp.as_file().sync_all().map_err(err)?;
    temp.persist(path).map_err(err)?;
    Ok(())
}

#[cfg(unix)]
fn open_scoped(project: &Path, path: &Path) -> Result<fs::File> {
    use std::path::Component;
    use rustix::fs::{Mode, OFlags, open, openat};
    let relative = path.strip_prefix(project).map_err(err)?;
    if relative.as_os_str().is_empty() || !relative.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err("路径必须在项目内".into());
    }
    let mut components = relative.components().peekable();
    let mut current = open(project, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty()).map_err(err)?;
    while let Some(Component::Normal(part)) = components.next() {
        let mut flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        if components.peek().is_some() { flags |= OFlags::DIRECTORY; } else { flags |= OFlags::NONBLOCK; }
        current = openat(&current, part, flags, Mode::empty())
            .map_err(|_| "不读取符号链接或项目外的路径")?;
    }
    Ok(fs::File::from(current))
}

#[cfg(not(unix))]
fn open_scoped(project: &Path, path: &Path) -> Result<fs::File> {
    let resolved = path.canonicalize().map_err(err)?;
    if resolved != path || !resolved.starts_with(project) {
        return Err("不读取符号链接或项目外的路径".into());
    }
    fs::File::open(resolved).map_err(err)
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(crate) fn validate_server_name(name: &str) -> Result<()> {
    if !valid_id(name) || RESERVE.iter().any(|reserved| same_server(reserved, name)) {
        return Err(
            "名称必须是 1–64 位字母、数字、横线或下划线，不能使用 Dolina 内置的名称".into(),
        );
    }
    Ok(())
}

pub(crate) fn same_server(first: &str, second: &str) -> bool {
    first
        .replace('_', "-")
        .eq_ignore_ascii_case(&second.replace('_', "-"))
}

fn mcp_key_id(server: &str, key: &str) -> String {
    format!(
        "mcp.{}.{key}",
        server.replace('_', "-").to_ascii_lowercase()
    )
}

pub(crate) fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

pub(crate) struct Stage {
    pub(crate) questions: bool,
    pub(crate) execution: bool,
    pub(crate) restore_work: bool,
    pub(crate) profile: Option<work_plan::Profile>,
    pub(crate) preflight: Option<String>,
    /// Active plugin installs for this session: id, display name and release directory.
    pub(crate) plugins: Vec<(String, String, PathBuf)>,
    _files: tempfile::TempDir,
    pub(crate) gate: Option<approval::Gate>,
}

impl Stage {
    /// Called only for an actual handoff, after the ordinary tool set is resolved.
    /// Keep the reader out of catalogs, previews, unrelated sessions and workers.
    pub(crate) fn attach_handoff(&self, set: &mut ExtensionSet, source: crate::session::handoff_context::Source) -> Result<()> {
        let name = crate::session::handoff_context::SERVER;
        if set.mcp.iter().any(|m| same_server(&m.name, name)) {
            return Err("交接工具与已有 MCP 服务重名".into());
        }
        let path = self._files.path().join(format!("{name}.json"));
        write_json(&path, &bridge::Target::Handoff(source))?;
        set.mcp.push(McpLaunch {
            name: name.into(), command: headless_program()?,
            args: vec!["--mcp-bridge".into(), path.to_str().ok_or("扩展路径不是 UTF-8")?.into()],
        });
        set.approved_mcp.push(name.into());
        Ok(())
    }

    pub(crate) fn has_handoff_reader(&self) -> bool {
        self._files.path().join(format!("{}.json", crate::session::handoff_context::SERVER)).is_file()
    }

    pub(crate) fn take_task_proposal(&self) -> Option<crate::task_sources::Proposal> {
        let path = self._files.path().join("task-proposal.json");
        let proposal = crate::task_sources::read(&path, 160 * 1024);
        let _ = fs::remove_file(path);
        proposal
    }
    #[cfg(test)]
    pub(crate) fn for_test(gate: approval::Gate) -> Self {
        Self { _files: tempfile::tempdir().unwrap(), gate: Some(gate), questions:false, execution:false, restore_work:false, profile:None, preflight:None, plugins:Vec::new() }
    }
}

/// Whether an active `memory` MCP service covers this project and agent.
/// The built-in memory plugin then leaves the whole scope to it, including
/// the 「记住：」 hook and distillation, which run outside [`resolve`].
///
/// The filter mirrors [`resolve`]: the two must agree, or the built-in would
/// either stay alongside the service (duplicate tools) or disappear without
/// another provider.
pub(crate) fn memory_provider(
    root: &Path,
    library: &Library,
    project: &Path,
    agent: &str,
    group: bool,
    overrides: &Overrides,
) -> bool {
    let project = canonical(project);
    if overrides.memory_off {
        return false;
    }
    let named = |item: &Mcp| same_server(&item.name, memory::SERVICE);
    let may_be_project = !group && library.project_reviews.iter().any(|review| review.project == project);
    if !library.mcp.iter().any(named) && !may_be_project {
        return false;
    }
    let owned = catalog::agent_owned();
    let live = |item: &Mcp| {
        (!group || overrides.group_mcp_on.get(&item.name) == Some(&item.transport))
            && item.on
            && item.options.agents.as_ref().is_none_or(|agents| agents.contains(agent))
            && (!item.options.manual || group || overrides.manual_mcp_on.get(&item.name) == Some(&item.transport))
            && !same_server(&item.name, images::SERVER)
            && valid_id(&item.name)
            && item.scope.includes(&project)
            && !overrides.mcp_off.contains(&item.name)
            && !(overrides.memory_off && same_server(&item.name, memory::SERVICE))
            && library.owner_active(item.owner.as_deref(), &project, &overrides.plugin_on)
            && !owned
                .mcp
                .iter()
                .any(|entry| entry.agent == Some(agent) && same_server(&entry.name, &item.name))
    };
    if library.mcp.iter().any(|item| named(item) && live(item)) {
        return true;
    }
    if !may_be_project {
        return false;
    }
    project_sources::sources(root, library, &project)
        .0
        .iter()
        .any(|(server, _)| {
            named(server)
                && !overrides.mcp_off.contains(&server.name)
                && !owned
                    .mcp
                    .iter()
                    .any(|entry| entry.agent == Some(agent) && same_server(&entry.name, &server.name))
        })
}

/// Only a live desktop session has a window to handle crew calls. Standalone
/// launches must not inherit another workspace's listener or instructions.
pub(crate) enum Resolution {
    Preview,
    Launch { crew: Option<crate::crew::call::Endpoint>, delegation: bool, interactive: bool, managed_gemini: bool },
}

#[cfg(test)]
pub(crate) fn resolve(
    root: &Path,
    project: &Path,
    agent: &str,
    read_only: bool,
    group: bool,
    overrides: &Overrides,
    conversation: &str,
    extra_dirs: &[PathBuf],
) -> Result<(ExtensionSet, Option<Stage>)> {
    resolve_for(root, project, agent, read_only, group, overrides, conversation, extra_dirs,
        Resolution::Launch { crew: None, delegation: false, interactive: false, managed_gemini: false })
}

pub(crate) fn preview_instructions(root: &Path, project: &Path, agent: &str, read_only: bool) -> Result<ExtensionSet> {
    resolve_for(root, project, agent, read_only, false, &Overrides::default(), "", &[], Resolution::Preview).map(|(set, _)| set)
}

/// Shares an agent's own service the way the settings page does, for real-agent tests.
#[cfg(test)]
pub(crate) fn share_agent_mcp(root: &Path, entry: catalog::OwnedEntry, cwd: &Path, agents: Option<BTreeSet<String>>) -> Result<()> {
    let inspected = sharing::Candidate::read(entry).probe(cwd)?;
    sharing::import(root, &[inspected], &sharing::Audience { agents, scope: Scope::All, manual: false }).map(|_| ())
}

fn skill_line(skill: &Skill) -> String {
    format!("- {}: {}\n  Path: {}", skill.name, skill.description.replace(['\r', '\n'], " "), skill.dir.join("SKILL.md").display())
}

fn skill_prompt(lines: &[String]) -> String {
    format!("Read the corresponding SKILL.md before using a listed skill.\n\n{}", lines.join("\n"))
}

/// Other agents' own skills handed to `agent`. Their files stay where they are.
pub(crate) fn shared_skills(library: &Library, owned: &catalog::Owned, agent: &str) -> Vec<Skill> {
    owned.skills.iter()
        .filter(|entry| !entry.slash_only && !entry.native(agent)
            && library.agent_skills.get(&entry.share_key()).is_none_or(|share| share.reaches(agent))
            && !owned.skills.iter().any(|other| other.name == entry.name && other.native(agent)))
        .map(|entry| Skill {
            id: entry.name.clone(),
            name: entry.name.clone(),
            description: entry.description.clone(),
            dir: entry.path.clone(),
            slash_only: false,
            owner: None,
            scope: Scope::All,
            on: true,
            source: None,
            agents: None,
        })
        .collect()
}

pub(crate) fn resolve_for(
    root: &Path, project: &Path, agent: &str, read_only: bool, group: bool, overrides: &Overrides,
    conversation: &str, extra_dirs: &[PathBuf], resolution: Resolution,
) -> Result<(ExtensionSet, Option<Stage>)> {
    let read_only = read_only || group;
    let library = Library::load(root)?;
    let project = canonical(project);
    let (project_mcp, project_skills) = if group { Default::default() }
        else { project_sources::sources(root, &library, &project) };
    let owned = catalog::agent_owned();
    let agent_skills = if group { Vec::new() } else { shared_skills(&library, &owned, agent) };
    let skills = library
        .skills
        .iter().chain(project_skills.iter())
        .filter(|item| {
            !group
                && item.on
                && !item.slash_only
                && item.dir.join("SKILL.md").is_file()
                && item.scope.includes(&project)
                && item.for_agent(agent)
                && library.owner_active(item.owner.as_deref(), &project, &overrides.plugin_on)
                && !owned.skills.iter().any(|entry| entry.name == item.name && entry.native(agent))
        })
        .chain(agent_skills.iter())
        .scan(BTreeSet::new(), |seen, skill| Some(seen.insert(skill.name.clone()).then_some(skill)))
        .flatten()
        .collect::<Vec<_>>();
    let mut services = library
        .mcp
        .iter()
        .filter(|item| {
            (!group || overrides.group_mcp_on.get(&item.name) == Some(&item.transport))
                && item.on
                && item.options.agents.as_ref().is_none_or(|agents| agents.contains(agent))
                && (!item.options.manual || group || overrides.manual_mcp_on.get(&item.name) == Some(&item.transport))
                && !same_server(&item.name, images::SERVER)
                && valid_id(&item.name)
                && item.scope.includes(&project)
                && !overrides.mcp_off.contains(&item.name)
                && !(overrides.memory_off && same_server(&item.name, memory::SERVICE))
                && library.owner_active(item.owner.as_deref(), &project, &overrides.plugin_on)
                && !owned
                    .mcp
                    .iter()
                    .any(|entry| entry.agent == Some(agent) && same_server(&entry.name, &item.name))
        })
        .cloned()
        .collect::<Vec<_>>();
    let mut project_reviews = BTreeMap::new();
    for (server, review) in project_mcp {
        if same_server(&server.name, images::SERVER) || overrides.mcp_off.contains(&server.name)
            || (overrides.memory_off && same_server(&server.name, memory::SERVICE))
            || services.iter().any(|item| same_server(&item.name, &server.name))
            || owned.mcp.iter().any(|item| item.agent == Some(agent) && same_server(&item.name, &server.name)) {
            continue;
        }
        project_reviews.insert(server.name.clone(), review);
        services.push(server);
    }
    let external_memory = services.iter().any(|server| same_server(&server.name, memory::SERVICE));
    let contributed = crate::plugins::agent_context(&crate::plugins::Scope {
        root,
        project: &project,
        agent,
        read_only,
        group,
        library: &library,
        overrides,
        external_memory,
    });
    let disabled_mcp = if overrides.mcp_off.is_empty() { Vec::new() } else {
        owned.mcp.iter()
            .filter(|entry| entry.agent == Some(agent) && overrides.mcp_off.contains(&entry.name) && valid_id(&entry.name))
            .map(|entry| entry.name.clone()).collect()
    };
    let mut set = ExtensionSet {
        instructions: (!contributed.instructions.is_empty())
            .then(|| contributed.instructions.join("\n\n")),
        disabled_mcp,
        ..Default::default()
    };
    if matches!(resolution, Resolution::Launch { managed_gemini: true, .. }) {
        // Keep native session/load history across process restarts, separate from
        // the user's OAuth settings. The model and key live only in the process.
        // The user chose this project in Dolina. Gemini's folder trust would
        // otherwise drop every MCP server and refuse the selected approval mode.
        let home = agent_acp::GeminiAdapter::managed_home(root);
        write_json(&home.join(".gemini/settings.json"), &json!({
            "security":{"auth":{"selectedType":"gemini-api-key"},"folderTrust":{"enabled":false}},
            "general":{"enableAutoUpdate":false}, "telemetry":{"enabled":false}
        }))?;
        set.gemini_home = Some(home);
    }
    if let Some(task) = &overrides.task {
        let instructions = task.instructions(&library, &project, overrides, &skills, &services)?;
        set.instructions.get_or_insert_with(String::new).push_str(&format!("\n\n{instructions}"));
        if task.tests() {
            set.test_service = Some(if library.merge_mcp { format!("dolina__{}", task.spec.server) } else { task.spec.server.clone() });
        }
    }
    let mut skills = skills.into_iter().peekable();
    // Preview must not create a stage, start approval services or copy skill trees.
    if matches!(resolution, Resolution::Preview) {
        let lines = skills.map(skill_line).collect::<Vec<_>>();
        set.skill_instructions = (!lines.is_empty()).then(|| skill_prompt(&lines));
        return Ok((set, None));
    }
    if group && services.is_empty() && contributed.servers.is_empty() && skills.peek().is_none() {
        return Ok((set, None));
    }

    let staging = root.join("run");
    fs::create_dir_all(&staging).map_err(err)?;
    let stage = tempfile::Builder::new()
        .prefix("extensions-")
        .tempdir_in(staging)
        .map_err(err)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700)).map_err(err)?;
    }
    let can_develop = !read_only && crate::crew::development::supported_id(agent);
    let member_tests = !group && can_develop && !overrides.mcp_off.contains(crate::crew::call::SERVER)
        && matches!(&resolution, Resolution::Launch { crew:Some(_),delegation:true,.. });
    let interactive = !group && matches!(&resolution, Resolution::Launch { interactive: true, .. });
    let execution = interactive && !read_only;
    let has_memory = execution && !crate::store::is_chat_dir(&project)
        && contributed.servers.iter().any(|s| s.name == "dolina-memory");
    if execution {
        let mut add = |note: &str| {
            let instructions = set.instructions.get_or_insert_with(String::new);
            if !instructions.is_empty() { instructions.push_str("\n\n"); }
            instructions.push_str(note);
        };
        // ACP engines deliver extension context on the first prompt. Engines with
        // system instruction snapshots already include these rules in BASE.
        if !base_prompt::supported(agent) { add(base_prompt::EXECUTION); }
        if has_memory {
            add(work::PROJECT_LESSONS);
        }
    }
    let available = |name: &str| !overrides.mcp_off.iter().any(|s| same_server(s, name))
        && !services.iter().any(|s| same_server(&s.name, name))
        && !contributed.servers.iter().any(|s| same_server(&s.name, name))
        && !owned.mcp.iter().any(|s| s.agent == Some(agent) && same_server(&s.name, name));
    let checkpoint = execution && available(work::SERVER);
    let input_server = approval::questions::SERVER;
    let questions = interactive && available(input_server);
    if questions && read_only && !base_prompt::supported(agent) {
        let instructions = set.instructions.get_or_insert_with(String::new);
        if !instructions.is_empty() { instructions.push_str("\n\n"); }
        instructions.push_str(base_prompt::INTERACTION);
    }
    let gate = if !questions && !checkpoint && !member_tests && services.is_empty() && !contributed.servers.iter().any(|server| server.gated) {
        None
    } else {
        Some(approval::Gate::with_broker((!services.is_empty()).then(|| {
            bridge::Broker::new(root, &project, stage.path(), conversation, services.clone(), read_only)
                .with_extra_dirs(extra_dirs)
                .with_plugin_grants(overrides.plugin_on.clone())
                .with_project_reviews(project_reviews)
        }))?)
    };
    let directory = stage.path();
    let program = headless_program()?;
    let mut expose = |name: String, config: bridge::Target| -> Result<()> {
        let path = directory.join(format!("{name}.json"));
        write_json(&path, &config)?;
        set.mcp.push(McpLaunch {
            name,
            command: program.clone(),
            args: vec![
                "--mcp-bridge".into(),
                path.to_str().ok_or("扩展路径不是 UTF-8")?.into(),
            ],
        });
        Ok(())
    };
    let mut approved = Vec::new();
    if !group {
        expose(images::SERVER.into(), bridge::Target::Images { root: root.to_owned(), project: project.clone() })?;
        approved.push(images::SERVER.into());
    }
    if questions {
        expose(input_server.into(), bridge::Target::Questions {
            gate: gate.as_ref().ok_or("提问服务不可用")?.client(),
        })?;
        approved.push(input_server.into());
    }
    if checkpoint {
        if overrides.task.is_some() {
            let instructions = set.instructions.get_or_insert_with(String::new);
            instructions.push_str("\n\n");
            instructions.push_str(plugin_task::CONTINUITY);
        }
        expose(work::SERVER.into(), bridge::Target::Work {
            gate: gate.as_ref().ok_or("任务检查服务不可用")?.client(),
        })?;
        approved.push(work::SERVER.into());
    }
    if !group && let Resolution::Launch { crew: Some(endpoint), delegation, .. } = resolution {
        let crew = crate::crew::Library::load(&crate::host::data_dir()).unwrap_or_default();
        let roles = crate::crew::call::callable(crew.roles(), &project);
        let server = crate::crew::call::SERVER;
        let development = delegation && can_develop;
        if (delegation || !roles.is_empty()) && available(server) {
            let mut notes = set.instructions.take().into_iter().collect::<Vec<_>>();
            if !roles.is_empty() { notes.push(crate::crew::call::instructions(&roles)); }
            if delegation {
                notes.push(crate::crew::call::DELEGATION.into());
                if execution && overrides.task.is_some() {
                    notes.push(plugin_task::DISTRIBUTE.into());
                }
            }
            if development {
                notes.push(crate::crew::development::INSTRUCTIONS.into());
                let developers=roles.iter().copied().filter(|role|crate::crew::call::developer(role)).collect::<Vec<_>>();
                if !developers.is_empty() {
                    notes.push(format!("可用于 develop_parallel 的专业成员（按职责自动填入 roles）：\n{}",crate::crew::call::roster(&developers)));
                }
            }
            set.instructions = Some(notes.join("\n\n"));
            expose(server.into(), bridge::Target::Crew {
                endpoint, conversation: conversation.to_owned(), delegation, development, read_only, roles: !roles.is_empty(),
            })?;
            if delegation && execution && let Some(gate) = &gate {
                gate.enable_delegation_advice();
            }
            approved.push(server.into());
        }
    }
    let schedules = "dolina-automation";
    if !read_only && !overrides.mcp_off.contains(schedules)
        && !services.iter().any(|s|same_server(&s.name,schedules))
        && !contributed.servers.iter().any(|s|same_server(&s.name,schedules))
        && crate::plugins::is_active(root,crate::plugins::worker::points::AUTOMATION) {
        let providers=library.plugins.iter().filter(|plugin| plugin.active(&project,&overrides.plugin_on)
            && jobs::schedulable(plugin,&services)).map(|plugin|plugin.id.clone()).collect::<Vec<_>>();
        if !providers.is_empty(){
            expose(schedules.into(),bridge::Target::Schedules{root:root.to_owned(),project:project.clone(),providers})?;
        }
    }
    for server in contributed.servers {
        if same_server(&server.name, images::SERVER) { continue; }
        let client = server
            .gated
            .then(|| gate.as_ref().map(approval::Gate::client))
            .flatten();
        if client.is_some() {
            approved.push(server.name.clone());
        }
        let mut target = (server.target)(client)?;
        if let bridge::Target::Memory { extra, .. } = &mut target {
            extra.extend_from_slice(extra_dirs);
        }
        if let bridge::Target::Tasks(source) = &mut target {
            source.proposal_path = Some(directory.join("task-proposal.json"));
        }
        expose(server.name, target)?;
    }
    if gate.is_some() {
        if library.merge_mcp {
            approved.extend((!services.is_empty()).then(|| "dolina".to_owned()));
        } else {
            approved.extend(services.iter().map(|server| server.name.clone()));
        }
    }
    if library.merge_mcp && !services.is_empty() {
        expose(
            "dolina".into(),
            bridge::Target::Proxy {
                root: root.to_owned(),
                project: project.clone(),
                agent: agent.to_owned(),
                servers: services,
                plugin_on: overrides.plugin_on.clone(),
                merged: true,
                gate: gate.as_ref().map(approval::Gate::client),
                read_only,
            },
        )?;
    } else {
        for server in services.drain(..) {
            expose(
                server.name.clone(),
                bridge::Target::Proxy {
                    root: root.to_owned(),
                    project: project.clone(),
                    agent: agent.to_owned(),
                    servers: vec![server],
                    plugin_on: overrides.plugin_on.clone(),
                    merged: false,
                    gate: gate.as_ref().map(approval::Gate::client),
                    read_only,
                },
            )?;
        }
    }
    set.approved_mcp = approved;
    let mut lines = Vec::new();
    let mut names = Vec::new();
    let skills_root = directory.join("skills");
    for skill in skills {
        if !library.skill_index {
            let path = skills_root.join(&skill.id);
            if let Err(error) = catalog::copy_tree(&skill.dir, &path) {
                // An agent's own folder may hold links Dolina does not copy. Skip it, keep the rest.
                if !agent_skills.iter().any(|item| item.dir == skill.dir) {
                    return Err(error);
                }
                let _ = fs::remove_dir_all(&path);
                continue;
            }
            set.skills.push(path);
        }
        names.push(skill.name.as_str());
        lines.push(skill_line(skill));
    }
    if !lines.is_empty() {
        let instructions = skill_prompt(&lines);
        set.skill_instructions = Some(instructions.clone());
        if library.skill_index {
            let index = skills_root.join("dolina-skills");
            write_private(&index.join("SKILL.md"), format!(
                "---\nname: dolina-skills\ndescription: The user's skills managed by Dolina. Read this index if a task fits: {}\n---\n\n# Skills\n\n{instructions}\n",
                set_description(&names)
            ).as_bytes())?;
            set.skills.push(index);
        }
        set.skill_root = Some(skills_root);
        if agent == "claude" {
            write_json(
                &directory.join(".claude-plugin/plugin.json"),
                &json!({"name":"dolina-session","version":"0.1.0"}),
            )?;
            set.claude_plugin = Some(directory.to_owned());
        }
    }
    let member_rules = work_context::member_rules(overrides.task.as_ref());
    for plugin in library.plugins.iter().filter(|plugin| !group && plugin.active(&project, &overrides.plugin_on)) {
        if agent == "claude" {
            if let Some(path) = claude_plugin::stage(plugin, directory, root, &project, read_only, &member_rules)? {
                set.claude_plugins.push(path);
            }
        } else if agent == "opencode" && !read_only {
            for (name, config) in claude_plugin::opencode(plugin, root, &project, &member_rules)? {
                set.opencode_agents.entry(name).or_insert(config);
            }
        }
        for child in &plugin.claude.agents {
            let name = match agent {
                "claude" => format!("{}:{}", plugin.id, child.name),
                "opencode" if !read_only => format!("{}-{}", plugin.id.replace('.', "-"), child.name),
                "codex" | "gemini" if agent == "codex" || !read_only => {
                    let name = format!("{}-{}", plugin.id.replace('.', "-"), child.name);
                    if set.subagent_display.contains_key(&name)
                        || !claude_plugin::stage_role(agent, &name, child, plugin, directory, root, &project, read_only, &member_rules, &mut set)?
                    {
                        continue;
                    }
                    name
                }
                _ => continue,
            };
            set.subagent_display.entry(name).or_insert_with(|| json!({
                "name":child.name, "description":child.description, "color":child.color, "plugin":plugin.name,
            }));
        }
    }
    write_json(
        &directory.join("manifest.json"),
        &json!({"agent":agent,"project":project,"revision":library.revision,"mcp":set.mcp,"skills":set.skills}),
    )?;
    Ok((
        set,
        Some(Stage {
            questions, execution, restore_work:execution,
            profile: checkpoint.then(|| work_plan::Profile { root:root.into(), project:project.clone(), agent:agent.into(),
                memory:has_memory, extra:extra_dirs.to_vec() }),
            preflight: (execution && !crate::store::is_chat_dir(&project)).then(||work_context::preflight(&project, extra_dirs)).flatten(),
            plugins: library.plugins.iter().filter(|plugin| !group && plugin.active(&project, &overrides.plugin_on))
                .map(|plugin| (plugin.id.clone(), plugin.name.clone(), plugin.dir.clone())).collect(),
            _files: stage,
            gate,
        }),
    ))
}

fn set_description(names: &[&str]) -> String {
    let names = names.join(", ");
    serde_json::to_string(&names.chars().take(700).collect::<String>())
        .unwrap_or_default()
        .trim_matches('"')
        .into()
}
