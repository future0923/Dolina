//! The agent registry: the one place that names agents. Everything else asks
//! an agent's descriptor or adapter. Built-in agents are variants; agents a
//! plugin declares are interned once per declaration and live for the process.

use std::path::PathBuf;
use std::sync::RwLock;

use agent_core::{AgentAdapter, AgentDescriptor, PermissionMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentKind {
    Pi,
    Codex,
    OpenCode,
    Claude,
    Gemini,
    Plugin(&'static PluginAgent),
}

/// One agent a plugin declares, as the host runs it.
pub struct PluginAgent {
    pub plugin: String,
    pub plugin_name: String,
    pub snapshot: PathBuf,
    pub agent: String,
    pub adapter: &'static agent_acp::GenericAdapter,
    pub setup: AgentSetup,
    pub missing: &'static str,
    pub no_models: &'static str,
}

impl PartialEq for PluginAgent {
    fn eq(&self, other: &Self) -> bool { self.adapter.descriptor().id == other.adapter.descriptor().id }
}
impl Eq for PluginAgent {}
impl std::fmt::Debug for PluginAgent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.adapter.descriptor().id)
    }
}

#[derive(Default)]
struct Registry {
    interned: Vec<&'static PluginAgent>,
    /// Every installed plugin's agents, so old conversations still name them.
    known: Vec<&'static PluginAgent>,
    /// Agents of enabled plugins: the ones that can start.
    enabled: Vec<&'static PluginAgent>,
}

static REGISTRY: RwLock<Registry> = RwLock::new(Registry { interned: Vec::new(), known: Vec::new(), enabled: Vec::new() });

pub const PLUGIN_PREFIX: &str = "plugin:";
pub const PLUGIN_OFF: &str = "提供它的插件已停用，重新启用后可以继续";

pub fn plugin_agent_id(plugin: &str, agent: &str) -> String {
    format!("{PLUGIN_PREFIX}{plugin}/{agent}")
}

fn bin_env(agent: &str) -> String {
    let upper: String = agent.chars().map(|ch| if ch.is_ascii_alphanumeric() { ch.to_ascii_uppercase() } else { '_' }).collect();
    format!("DOLINA_AGENT_{upper}_BIN")
}

fn leak(text: String) -> &'static str { Box::leak(text.into_boxed_str()) }

fn intern(registry: &mut Registry, plugin: &crate::extensions::Plugin, agent: &crate::plugins::declarative::PluginAgent) -> &'static PluginAgent {
    use crate::plugins::declarative::AgentModeKind;
    if let Some(found) = registry.interned.iter().find(|entry| entry.plugin == plugin.id && entry.snapshot == plugin.dir && entry.agent == agent.id) {
        return found;
    }
    let spec = agent_acp::GenericSpec {
        id: plugin_agent_id(&plugin.id, &agent.id),
        name: agent.name.clone(),
        command: agent.command.clone(),
        args: agent.args.clone(),
        bin_env: bin_env(&agent.id),
        modes: agent.modes.iter().map(|mode| (match mode.mode {
            AgentModeKind::Ask => PermissionMode::Ask,
            AgentModeKind::AcceptEdits => PermissionMode::AcceptEdits,
            AgentModeKind::Bypass => PermissionMode::Bypass,
        }, mode.value.clone())).collect(),
    };
    let adapter = agent_acp::GenericAdapter::leak(&spec);
    let entry: &'static PluginAgent = Box::leak(Box::new(PluginAgent {
        plugin: plugin.id.clone(),
        plugin_name: plugin.name.clone(),
        snapshot: plugin.dir.clone(),
        agent: agent.id.clone(),
        adapter,
        setup: AgentSetup {
            name: adapter.descriptor().label,
            cli: adapter.descriptor().cli,
            mark: leak(agent.mark()),
            bg: 0x38383d,
            fg: 0xd6d6da,
            about: leak(format!("来自 {}", plugin.name)),
            install: None,
        },
        missing: leak(format!("找不到 {}，请先安装，或设置 {}。", agent.command, spec.bin_env)),
        no_models: leak(format!("{} 还没有可用的模型。请在终端里按它自己的方式登录或配置模型。", agent.name)),
    }));
    registry.interned.push(entry);
    entry
}

/// Brings the registry in line with the installed plugins. Returns whether the
/// set of startable agents changed.
pub fn sync_plugins(library: &crate::extensions::Library) -> bool {
    let Ok(mut registry) = REGISTRY.write() else { return false };
    let mut known = Vec::new();
    let mut enabled = Vec::new();
    for plugin in &library.plugins {
        for agent in &plugin.declarations.agents {
            let entry = intern(&mut registry, plugin, agent);
            if known.iter().any(|seen: &&PluginAgent| *seen == entry) { continue; }
            known.push(entry);
            if plugin.on { enabled.push(entry); }
        }
    }
    let changed = registry.enabled.len() != enabled.len()
        || registry.enabled.iter().zip(&enabled).any(|(before, after)| !std::ptr::eq(*before, *after));
    registry.known = known;
    registry.enabled = enabled;
    changed
}

static CHANGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The startable plugin agents changed; the workspace checks them again.
pub fn mark_changed() { CHANGED.store(true, std::sync::atomic::Ordering::Release); }
pub fn take_changed() -> bool { CHANGED.swap(false, std::sync::atomic::Ordering::AcqRel) }

/// Reads the user's plugin library and syncs the registry from it.
pub fn reload_plugins() -> bool {
    match crate::extensions::Library::load(&crate::extensions::root()) {
        Ok(library) => sync_plugins(&library),
        Err(error) => {
            log::warn!("plugin agents unavailable: {error}");
            false
        }
    }
}

impl AgentKind {
    pub const BUILTIN: [Self; 5] = [Self::Pi, Self::Codex, Self::OpenCode, Self::Claude, Self::Gemini];

    /// Built-in agents, then the agents of enabled plugins.
    pub fn all() -> Vec<Self> {
        let mut all = Self::BUILTIN.to_vec();
        if let Ok(registry) = REGISTRY.read() {
            all.extend(registry.enabled.iter().map(|entry| Self::Plugin(entry)));
        }
        all
    }

    pub fn from_id(id: &str) -> Option<Self> {
        if let Some(agent) = Self::BUILTIN.into_iter().find(|agent| agent.descriptor().id == id) {
            return Some(agent);
        }
        if !id.starts_with(PLUGIN_PREFIX) { return None; }
        let find = || REGISTRY.read().ok()?.known.iter().find(|entry| entry.adapter.descriptor().id == id).map(|entry| Self::Plugin(entry));
        find().or_else(|| { reload_plugins(); find() })
    }

    pub fn plugin(self) -> Option<&'static PluginAgent> {
        match self { Self::Plugin(entry) => Some(entry), _ => None }
    }

    pub fn is_plugin(self) -> bool { self.plugin().is_some() }

    /// A number for element ids: the built-in position, or a hash of a plugin agent's id.
    pub fn index(self) -> usize {
        match self {
            Self::Plugin(entry) => entry.adapter.descriptor().id.bytes()
                .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)) as usize | 1 << 16,
            builtin => Self::BUILTIN.iter().position(|agent| *agent == builtin).unwrap_or_default(),
        }
    }

    /// A plugin agent whose plugin is now off or gone can't start; built-in agents always can.
    pub fn provided(self) -> bool {
        match self {
            Self::Plugin(entry) => REGISTRY.read().is_ok_and(|registry| registry.enabled.iter().any(|enabled| *enabled == entry)),
            _ => true,
        }
    }

    /// Conversations keep a stable id after an upgrade. A running parent's
    /// delegates must use the very same declaration, including mode mappings.
    pub(crate) fn delegation_available(self) -> bool {
        match self {
            Self::Plugin(entry) => REGISTRY.read().is_ok_and(|registry|
                registry.enabled.iter().any(|enabled| std::ptr::eq(*enabled, entry))),
            _ => true,
        }
    }

    /// Both the plugin agent id and its native provider may contain colons.
    pub(crate) fn native_provider(self, route: &str) -> Option<&str> {
        route.strip_prefix("native:")?.strip_prefix(self.descriptor().id)?.strip_prefix(':')
    }

    pub fn adapter(self) -> &'static dyn AgentAdapter {
        match self {
            AgentKind::Pi => &agent_pi::PI,
            AgentKind::Codex => &agent_codex::CODEX,
            AgentKind::OpenCode => &agent_acp::OPENCODE,
            AgentKind::Claude => &agent_claude::CLAUDE,
            AgentKind::Gemini => &agent_acp::GEMINI,
            AgentKind::Plugin(entry) => entry.adapter,
        }
    }

    pub fn descriptor(self) -> &'static AgentDescriptor {
        self.adapter().descriptor()
    }

    /// What to do when the agent is not installed.
    pub fn missing_hint(self) -> &'static str {
        match self {
            AgentKind::Pi => "找不到 pi。运行 script/fetch-pi.sh 下载，或设置 DOLINA_PI_BIN。",
            AgentKind::Codex => "找不到 Codex。安装 Codex CLI 或设置 DOLINA_CODEX_BIN。",
            AgentKind::OpenCode => {
                "找不到 OpenCode。安装 OpenCode CLI 或设置 DOLINA_OPENCODE_BIN。"
            }
            AgentKind::Claude => "找不到 Claude Code。安装 Claude CLI 或设置 DOLINA_CLAUDE_BIN。",
            AgentKind::Gemini => "找不到 Gemini CLI。安装 Gemini CLI 或设置 DOLINA_GEMINI_BIN。",
            AgentKind::Plugin(entry) => entry.missing,
        }
    }

    /// What to do when the agent has no model to use.
    pub fn no_models_hint(self) -> &'static str {
        match self {
            AgentKind::Pi => {
                "pi 还没有可用的模型。在终端运行 pi 并执行 /login，或配置 models.json。"
            }
            AgentKind::Codex => "Codex 还没有可用的模型。请检查 Codex CLI 的登录或服务商配置。",
            AgentKind::OpenCode => {
                "OpenCode 还没有可用的模型。在终端运行 opencode auth login 登录，或配置服务商。"
            }
            AgentKind::Claude => "Claude Code 还没有可用的模型。请运行 claude auth login 或检查原生服务商配置。",
            AgentKind::Gemini => "请选择可用模型",
            AgentKind::Plugin(entry) => entry.no_models,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentSetup {
    pub name: &'static str,
    pub cli: &'static str,
    pub mark: &'static str,
    pub bg: u32,
    pub fg: u32,
    pub about: &'static str,
    pub install: Option<&'static str>,
}

impl AgentKind {
    pub fn setup(self) -> AgentSetup {
        match self {
            Self::Plugin(entry) => entry.setup,
            Self::Pi => AgentSetup {
                name: "pi",
                cli: "pi",
                mark: "π",
                bg: 0x2b3340,
                fg: 0xa9bcd8,
                about: "模型和密钥用 pi 自己的配置",
                install: Some("npm install -g --ignore-scripts @earendil-works/pi-coding-agent"),
            },
            Self::Codex => AgentSetup {
                name: "Codex",
                cli: "codex",
                mark: "C",
                bg: 0x31433b,
                fg: 0xbbd8c8,
                about: "登录和模型用 Codex 自己的配置",
                install: Some("npm install -g @openai/codex"),
            },
            Self::OpenCode => AgentSetup {
                name: "OpenCode",
                cli: "opencode",
                mark: "O",
                bg: 0x38383d,
                fg: 0xd6d6da,
                about: "开源编码 Agent，模型和密钥用它自己的配置",
                install: Some("npm install -g @opencode/cli"),
            },
            Self::Claude => AgentSetup {
                name: "Claude Code",
                cli: "claude",
                mark: "✳",
                bg: 0x48382d,
                fg: 0xe3bd9b,
                about: "Anthropic 的编码 Agent，用 Claude 订阅或 API Key 登录",
                install: Some("npm install -g @anthropic-ai/claude-code"),
            },
            Self::Gemini => AgentSetup {
                name: "Gemini CLI",
                cli: "gemini",
                mark: "G",
                bg: 0x2d3450,
                fg: 0xb3c3f5,
                about: "可使用统一模型或原生账号",
                install: Some("npm install -g @google/gemini-cli"),
            },
        }
    }
}

/// Catalog entries intentionally have no adapter; discovery cannot make them runnable.
pub const CANDIDATES: &[AgentSetup] = &[
    AgentSetup {
        name: "Cursor Agent",
        cli: "cursor-agent",
        mark: "C",
        bg: 0x38383d,
        fg: 0xd6d6da,
        about: "Dolina 暂时无法驱动这个 Agent",
        install: None,
    },
    AgentSetup {
        name: "Goose",
        cli: "goose",
        mark: "G",
        bg: 0x38383d,
        fg: 0xd6d6da,
        about: "Dolina 暂时无法驱动这个 Agent",
        install: None,
    },
];

pub fn mark(setup: AgentSetup, size: f32) -> gpui_kit::Div {
    use gpui_kit::{FontWeight, ParentElement as _, Styled as _, div, px};
    let (bg, fg) = if crate::theme::is_dark() {
        (setup.bg, setup.fg)
    } else {
        (setup.fg, setup.bg)
    };
    let (round, text) = if size >= 32. {
        (9., 15.)
    } else if size >= 22. {
        (6., 12.)
    } else {
        (5., 10.5)
    };
    div()
        .size(px(size))
        .flex_none()
        .rounded(px(round))
        .bg(crate::theme::color(bg))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(text))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(crate::theme::color(fg))
        .child(setup.mark)
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_REGISTRY: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn library(on: bool, snapshot: &str) -> crate::extensions::Library {
        let plugin = serde_json::json!({
            "id": "test.registry-agents", "name": "注册表测试", "description": "", "version": "1.0.0",
            "dir": snapshot, "scope": {"kind": "all"}, "on": on,
            "declarations": {"agents": [{"id": "regmock", "name": "Reg Mock", "protocol": "acp", "command": "dolina-reg-mock", "args": ["acp"]}]},
        });
        let mut library = crate::extensions::Library::default();
        library.plugins.push(serde_json::from_value(plugin).unwrap());
        library
    }

    #[cfg(feature = "ui-test")]
    #[gpui_kit::test]
    fn external_acp_delegation_keeps_mode_route_and_scope_until_revoked(cx: &mut gpui_kit::TestAppContext) {
        use crate::{crew::{Access, Role, call}, host::AgentHost, session::Session};
        use agent_core::{ModelInfo, Record};
        use gpui_kit::AppContext as _;
        use serde_json::json;
        let _guard = TEST_REGISTRY.lock().unwrap_or_else(|error| error.into_inner());
        let mut fixture = library(true, "/snapshots/delegation");
        fixture.plugins[0].declarations.agents[0].modes = serde_json::from_value(json!([
            {"mode":"ask","value":"default"}, {"mode":"acceptEdits","value":"edit"},
            {"mode":"bypass","value":"full"}
        ])).unwrap();
        sync_plugins(&fixture);
        let id = plugin_agent_id("test.registry-agents", "regmock");
        let agent = AgentKind::from_id(&id).unwrap();
        let project = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(AgentHost::fixture());
            for mode in [PermissionMode::Ask, PermissionMode::AcceptEdits, PermissionMode::Bypass] {
                let cwd = project.path().to_owned();
                let parent = cx.new(|cx| Session::restored_update_draft(cwd.clone(), agent, Some(mode), cx));
                let route = ModelInfo { id: "test".into(), provider: format!("native:{id}:{id}"), ..Default::default() };
                parent.update(cx, |s, cx| {
                    s.apply_route(route.clone(), cx).unwrap();
                    assert_eq!(s.state().model.as_ref().unwrap().provider, id);
                    s.extension_overrides.memory_off = true;
                    s.extra_dirs.push(cwd.join("other"));
                    s.register_development_fixture();
                    s.apply_records_for_test(&[Record::Out { at: 1, frame: json!({
                        "id":1,"method":"session/prompt","params":{"sessionId":"fixture",
                            "prompt":[{"type":"text","text":"read"}]}
                    }) }], false, cx);
                    assert!(s.may_delegate());
                    assert!(!s.may_continue_development());
                });
                let child = cx.new(|cx| Session::delegate(cwd, agent, parent.read(cx).conversation_id(), cx));
                child.update(cx, |s, cx| {
                    s.configure_delegate(&parent, &Role { access: Access::Inherit, memory: true, ..Role::default() }, cx);
                    s.apply_route(parent.read(cx).model(cx).unwrap(), cx).unwrap();
                    assert_eq!(s.mode(), mode);
                    assert_eq!(s.model(cx).unwrap().provider, route.provider);
                    assert_eq!(s.state().model.as_ref().unwrap().provider, id);
                    assert!(s.inherited && s.extension_overrides.memory_off);
                    assert_eq!(s.extra_dirs, parent.read(cx).extra_dirs);
                    assert!(!s.may_delegate());
                });
                parent.update(cx, |s, _| {
                    s.extension_overrides.mcp_off.insert(call::SERVER.into());
                    assert!(!s.may_delegate());
                    s.extension_overrides.mcp_off.clear();
                    assert!(s.may_delegate());
                    sync_plugins(&library(false, "/snapshots/delegation"));
                    assert!(!s.may_delegate());
                    sync_plugins(&library(true, "/snapshots/new-declaration"));
                    assert!(!s.may_delegate());
                    sync_plugins(&fixture);
                });
            }
        });
        sync_plugins(&crate::extensions::Library::default());
    }

    #[test]
    fn plugin_agents_follow_their_plugin_and_keep_old_conversations_named() {
        let _guard = TEST_REGISTRY.lock().unwrap_or_else(|error| error.into_inner());
        let id = plugin_agent_id("test.registry-agents", "regmock");
        assert_eq!(id, "plugin:test.registry-agents/regmock");
        sync_plugins(&library(true, "/snapshots/a"));
        let agent = AgentKind::from_id(&id).expect("enabled plugin agent");
        assert!(AgentKind::all().contains(&agent) && agent.provided() && agent.is_plugin());
        assert!(agent.delegation_available());
        assert!(!crate::crew::development::supported(agent));
        let config = crate::model_config::UnifiedConfig::default();
        let route = |provider: &str| agent_core::ModelInfo { provider: provider.into(), ..Default::default() };
        let model = route(&format!("native:{id}:vendor:region"));
        assert_eq!(agent.native_provider(&model.provider), Some("vendor:region"));
        assert_eq!(config.why(agent, &model), None);
        assert!(config.why(AgentKind::Pi, &model).is_some());
        for foreign in [format!("native:{id}2:other"), format!("native:{id}"),
            "native:plugin:another/regmock:vendor".into(), "native:pi:vendor".into()] {
            assert!(config.why(agent, &route(&foreign)).is_some());
            assert_eq!(agent.native_provider(&foreign), None);
        }
        assert_eq!(AgentKind::Pi.native_provider("native:pi:vendor:region"), Some("vendor:region"));
        assert_eq!(agent.setup().about, "来自 注册表测试");
        assert_eq!(agent.setup().mark, "R");
        assert!(agent.missing_hint().contains("DOLINA_AGENT_REGMOCK_BIN"));
        assert!(!AgentKind::BUILTIN.contains(&agent));
        assert_ne!(agent.index(), AgentKind::Pi.index());

        assert!(sync_plugins(&library(false, "/snapshots/a")), "turning the plugin off changes what can start");
        let off = AgentKind::from_id(&id).expect("old conversations still name it");
        assert_eq!(off, agent);
        assert!(!agent.delegation_available());
        assert!(!off.provided() && !AgentKind::all().contains(&off));

        sync_plugins(&library(true, "/snapshots/b"));
        let updated = AgentKind::from_id(&id).unwrap();
        assert!(!agent.delegation_available(), "a stale parent cannot delegate to its replacement");
        assert!(updated.delegation_available());
        assert_eq!(updated, agent, "a new snapshot keeps the agent's identity");
        assert!(!std::ptr::eq(updated.plugin().unwrap(), agent.plugin().unwrap()));
        sync_plugins(&library(true, "/snapshots/b"));
        assert!(std::ptr::eq(AgentKind::from_id(&id).unwrap().plugin().unwrap(), updated.plugin().unwrap()), "interned once");

        sync_plugins(&crate::extensions::Library::default());
        assert!(AgentKind::all().iter().all(|agent| !agent.is_plugin() || agent.plugin().unwrap().plugin != "test.registry-agents"));
        assert_eq!(AgentKind::from_id("plugin:nobody/none"), None);
        assert_eq!(AgentKind::from_id("codex"), Some(AgentKind::Codex));
    }
}
