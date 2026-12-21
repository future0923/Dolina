//! 技能 and MCP 服务: everything the agents can use, in one list.
//! Dolina's own items, the projects' and the ones each agent keeps by itself.
use std::{cell::Cell, collections::BTreeSet, rc::Rc, time::Duration};

use gpui_kit::component::FocusTrapElement as _;
use gpui_kit::component::input::InputEvent;
use gpui_kit::{Bounds, Focusable as _, MouseButton, Pixels, Subscription, canvas, point};

use super::project_ui::ReviewItem;
use super::*;
use crate::extensions::project_sources::Status;
use crate::extensions::sharing::{self, Audience, Candidate};
use crate::extensions::{AgentShare, Mcp, Skill, same_server};
use crate::workspace::session_menu::{Entry, Line, MenuPlace, is_outlined};

/// The agents a list item can be given to, in the order the drawer lists them.
const AGENTS: [&str; 5] = ["codex", "claude", "gemini", "opencode", "pi"];
const CHANGED: &str = "设置已变化，请重新打开";
const CONTEXT: &str = "DolinaHubDrawer";
actions!(dolina_hub, [HubDrawerDismiss]);

pub(crate) fn key_bindings() -> [KeyBinding; 1] {
    [KeyBinding::new("escape", HubDrawerDismiss, Some(CONTEXT))]
}

#[derive(Clone)]
enum Kind {
    Skill(Skill),
    Mcp(Mcp),
    Project(ReviewItem, Status),
    AgentSkill(catalog::OwnedEntry),
    AgentMcp(catalog::OwnedEntry),
}

#[derive(Clone)]
enum Problem {
    Update,
    Login,
    Review,
    Service(String),
    Shadow(String),
}

impl Problem {
    fn label(&self) -> String {
        match self {
            Self::Update => "有更新".into(),
            Self::Login => "需登录".into(),
            Self::Review => "待审核".into(),
            Self::Service(text) => text.clone(),
            Self::Shadow(agent) => format!("与 {agent} 不一致"),
        }
    }
}

#[derive(Clone)]
struct Item {
    key: String,
    name: String,
    desc: String,
    icon: IconName,
    plugin: bool,
    tag: Option<String>,
    source: String,
    scope: String,
    on: bool,
    /// Agents that load it from their own folders or configs.
    natives: Vec<&'static str>,
    /// The agent it comes from, by name.
    owner: Option<String>,
    /// Agents besides `natives` that get it, every agent when none.
    agents: Option<BTreeSet<String>>,
    problem: Option<Problem>,
    /// The agent's own same-name copy that differs from this one.
    shadow: Option<catalog::OwnedEntry>,
    /// The MCP service a skill works through.
    service: Option<String>,
    kind: Kind,
}

impl Item {
    fn mcp(&self) -> bool {
        matches!(self.kind, Kind::Mcp(_) | Kind::AgentMcp(_)) || matches!(&self.kind, Kind::Project(review, _) if review.mcp)
    }

    /// An agent's own item, shared with the others or kept to itself.
    fn agent_owned(&self) -> bool {
        self.owner.is_some() || matches!(self.kind, Kind::AgentSkill(_))
    }

    fn removable(&self) -> bool {
        match &self.kind {
            Kind::Skill(skill) => skill.owner.is_none(),
            Kind::Mcp(m) => m.owner.is_none() && m.options.imported_from.is_none(),
            _ => false,
        }
    }

    fn adoptable(&self) -> bool {
        self.shadow.is_some() && match &self.kind {
            Kind::Skill(skill) => skill.owner.is_none(),
            Kind::Mcp(m) => m.owner.is_none(),
            _ => false,
        }
    }

    fn update(&self) -> Option<&Skill> {
        match &self.kind {
            Kind::Skill(skill) if skill.source.as_ref().is_some_and(|source| source.update.is_some()) => Some(skill),
            _ => None,
        }
    }

    fn noun(&self) -> &'static str {
        if self.mcp() { "服务" } else { "技能" }
    }

    /// The agents that get it, `natives` included. None is every agent.
    fn who(&self) -> Option<Vec<String>> {
        let agents = self.agents.as_ref()?;
        Some(AGENTS.iter().filter(|id| self.natives.contains(id) || agents.contains(**id)).map(|id| (*id).to_owned()).collect())
    }

    fn state_label(&self) -> String {
        match (&self.owner, self.on) {
            (Some(owner), false) => format!("仅 {owner} 使用"),
            (None, false) if matches!(self.kind, Kind::AgentSkill(_)) => "未共享".into(),
            (_, false) => "已停用".into(),
            (_, true) => "已启用".into(),
        }
    }
}

fn agent_label(id: &str) -> String {
    sharing_ui::agent_name(id)
}

fn native_id(id: &str) -> Option<&'static str> {
    AGENTS.into_iter().find(|agent| *agent == id)
}

fn scope_label(scope: &Scope) -> String {
    match scope {
        Scope::All => "所有项目".into(),
        Scope::Project { root } => crate::store::project_name(root),
    }
}

fn plugin_on(state: &Library, owner: &str) -> bool {
    state.plugins.iter().any(|plugin| plugin.id == owner && plugin.on && !crate::plugins::desktop::quarantined(plugin))
}

/// What a skill's service lacks, only while services are merged into Dolina's entry.
fn needs(state: &Library, service: &str) -> Option<String> {
    match state.mcp.iter().find(|m| same_server(&m.name, service)) {
        None => Some(format!("缺少 {service}")),
        Some(m) if !m.on || mcp_card::plugin_off(state, m) => Some(format!("{} 已停用", sharing_ui::title(&m.name))),
        Some(m) if m.options.relogin.is_some() => Some(format!("{} 需登录", sharing_ui::title(&m.name))),
        Some(_) => None,
    }
}

fn collect(state: &Library, owned: &catalog::Owned, projects: Vec<(ReviewItem, Status)>, mcp: bool) -> Vec<Item> {
    let plugin = |owner: Option<&str>| owner.and_then(|id| state.plugins.iter().find(|plugin| plugin.id == id));
    let service = |description: &str| state.merge_mcp.then(|| catalog::required_mcp(description)).flatten();
    let mut items = Vec::new();
    if mcp {
        for m in &state.mcp {
            let from = m.options.imported_from.as_deref().and_then(native_id);
            let shadow = owned.mcp.iter().find(|entry| same_server(&entry.name, &m.name) && entry.agent != from
                && !entry.description.is_empty() && entry.description != m.transport.label()).cloned();
            let on = m.on && !mcp_card::plugin_off(state, m);
            let owner = plugin(m.owner.as_deref());
            let problem = if !on {
                None
            } else if m.options.relogin.is_some() {
                Some(Problem::Login)
            } else {
                shadow.as_ref().map(|entry| Problem::Shadow(agent_label(entry.agent.unwrap_or_default())))
            };
            let project = matches!(m.scope, Scope::Project { .. });
            items.push(Item {
                key: m.name.clone(),
                name: sharing_ui::title(&m.name),
                desc: owner.map_or_else(|| endpoint_brief(&m.transport.label()), |plugin| plugin.description.clone()),
                icon: owner.map_or(IconName::Server, |plugin| crate::assets::plugin_icon_or_default(plugin.declarations.icon.as_deref())),
                plugin: owner.is_some(),
                tag: from.map(|id| format!("来自 {}", agent_label(id)))
                    .or_else(|| owner.map(|_| "插件".into()))
                    .or_else(|| project.then(|| "项目".into())),
                source: from.map(|id| format!("来自 {}", agent_label(id))).unwrap_or_else(|| if owner.is_some() {
                    "插件".into()
                } else if project {
                    "项目".into()
                } else if matches!(m.transport, Transport::Http { .. }) {
                    "远程".into()
                } else {
                    "本机".into()
                }),
                scope: scope_label(&m.scope),
                on,
                natives: from.into_iter().collect(),
                owner: from.map(agent_label),
                agents: m.options.agents.clone(),
                problem,
                shadow,
                service: None,
                kind: Kind::Mcp(m.clone()),
            });
        }
    } else {
        for skill in &state.skills {
            let owner = plugin(skill.owner.as_deref());
            let shadow = skill.owner.is_none().then(|| owned.skills.iter()
                .find(|entry| entry.name == skill.name && !catalog::same_skill(&entry.path, &skill.dir))).flatten().cloned();
            let needed = service(&skill.description);
            let on = skill.on && skill.owner.as_deref().is_none_or(|id| plugin_on(state, id));
            let problem = if !on {
                None
            } else if let Some(entry) = &shadow {
                Some(Problem::Shadow(entry.agent.map_or_else(|| "共享目录".into(), agent_label)))
            } else if let Some(text) = needed.as_deref().and_then(|name| needs(state, name)) {
                Some(Problem::Service(text))
            } else {
                skill.source.as_ref().and_then(|source| source.update.as_ref()).map(|_| Problem::Update)
            };
            let project = matches!(skill.scope, Scope::Project { .. });
            let github = skill.source.is_some();
            items.push(Item {
                key: skill.id.clone(),
                name: skill.name.clone(),
                desc: skill.description.clone(),
                icon: owner.map_or(IconName::WandSparkles, |plugin| crate::assets::plugin_icon_or_default(plugin.declarations.icon.as_deref())),
                plugin: owner.is_some(),
                tag: if owner.is_some() { Some("插件".into()) } else if project { Some("项目".into()) } else if github { Some("GitHub".into()) } else { None },
                source: if owner.is_some() { "插件" } else if project { "项目" } else if github { "GitHub" } else { "本机" }.into(),
                scope: scope_label(&skill.scope),
                on,
                natives: vec![],
                owner: None,
                agents: skill.agents.clone(),
                problem,
                shadow,
                service: needed,
                kind: Kind::Skill(skill.clone()),
            });
        }
    }
    for (review, status) in projects {
        let approved = status == Status::Approved;
        let needed = (!mcp).then(|| service(&review.detail)).flatten();
        let problem = if !approved {
            Some(Problem::Review)
        } else {
            needed.as_deref().and_then(|name| needs(state, name)).map(Problem::Service)
        };
        items.push(Item {
            key: format!("project-{}-{}", review.project, review.receipt.name),
            name: review.receipt.name.clone(),
            desc: review.detail.clone(),
            icon: if mcp { IconName::Server } else { IconName::WandSparkles },
            plugin: false,
            tag: Some("项目".into()),
            source: "项目".into(),
            scope: review.project.clone(),
            on: approved,
            natives: vec![],
            owner: None,
            agents: None,
            problem,
            shadow: None,
            service: needed,
            kind: Kind::Project(review, status),
        });
    }
    let mut seen = BTreeSet::new();
    if mcp {
        for entry in &owned.mcp {
            let Some(agent) = entry.agent else { continue };
            if state.mcp.iter().any(|m| same_server(&m.name, &entry.name))
                || items.iter().any(|item| same_server(&item.name, &entry.name))
                || !seen.insert(entry.name.to_ascii_lowercase())
            {
                continue;
            }
            let owner = agent_label(agent);
            items.push(Item {
                key: format!("agent-mcp-{agent}-{}", entry.name),
                name: sharing_ui::title(&entry.name),
                desc: endpoint_brief(&entry.description),
                icon: IconName::Server,
                plugin: false,
                tag: Some(format!("来自 {owner}")),
                source: format!("来自 {owner}"),
                scope: "所有项目".into(),
                on: false,
                natives: vec![agent],
                owner: Some(owner),
                agents: None,
                problem: None,
                shadow: None,
                service: None,
                kind: Kind::AgentMcp(entry.clone()),
            });
        }
    } else {
        for entry in &owned.skills {
            if items.iter().any(|item| item.name == entry.name) || !seen.insert(entry.name.clone()) {
                continue;
            }
            let share = state.agent_skills.get(&entry.share_key()).cloned().unwrap_or_default();
            let needed = service(&entry.description);
            let owner = entry.agent.map(agent_label);
            let problem = if share.off {
                None
            } else {
                needed.as_deref().and_then(|name| needs(state, name)).map(Problem::Service)
            };
            items.push(Item {
                key: format!("agent-skill-{}", entry.share_key()),
                name: entry.name.clone(),
                desc: entry.description.clone(),
                icon: IconName::WandSparkles,
                plugin: false,
                tag: Some(owner.as_ref().map_or_else(|| "共享目录".into(), |owner| format!("来自 {owner}"))),
                source: owner.as_ref().map_or_else(|| "共享目录".into(), |owner| format!("来自 {owner}")),
                scope: "所有项目".into(),
                on: !share.off,
                natives: entry.natives.clone(),
                owner,
                agents: share.agents.clone(),
                problem,
                shadow: None,
                service: needed,
                kind: Kind::AgentSkill(entry.clone()),
            });
        }
    }
    items
}

struct Drawer {
    key: String,
    /// Sharing an agent's service gives it a new key, so the drawer follows it by name.
    name: String,
    remove: bool,
    generation: usize,
    closing: bool,
    focus: FocusHandle,
    restore: Option<FocusHandle>,
    tools: Option<std::result::Result<Vec<String>, String>>,
    calls: Vec<String>,
    guide: Option<String>,
}

pub(super) struct Hub {
    query: Entity<InputState>,
    drawer: Option<Drawer>,
    generation: usize,
    /// Items being connected or shared.
    busy: BTreeSet<String>,
    _subscription: Subscription,
}

fn hub(mcp: bool, window: &mut Window, cx: &mut Context<Workspace>) -> Entity<Hub> {
    let workspace = cx.entity().downgrade();
    window.use_keyed_state(if mcp { "mcp-hub" } else { "skills-hub" }, cx, move |window, cx| {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(if mcp { "搜索服务或工具" } else { "搜索技能或用途" }));
        let subscription = cx.subscribe(&query, move |_: &mut Hub, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let _ = workspace.update(cx, |_, cx| cx.notify());
            }
        });
        Hub { query, drawer: None, generation: 0, busy: BTreeSet::new(), _subscription: subscription }
    })
}

/// The first paragraph of a skill's instructions.
fn guide(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join("SKILL.md")).ok()?;
    let body = text.strip_prefix("---").and_then(|rest| rest.split_once("\n---")).map_or(text.as_str(), |(_, body)| body);
    let paragraph = body.split("\n\n").map(str::trim)
        .find(|block| !block.is_empty() && !block.starts_with('#') && !block.starts_with("```") && !block.starts_with('|'))?;
    let flat = paragraph.lines().map(str::trim).collect::<Vec<_>>().join(" ");
    let mut short: String = flat.chars().take(240).collect();
    if flat.chars().count() > 240 {
        short.push('…');
    }
    Some(short)
}

fn open_drawer(hub: &Entity<Hub>, item: &Item, remove: bool, workspace: &Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let restore = window.focused(cx);
    let focus = cx.focus_handle();
    let guide = match &item.kind {
        Kind::Skill(skill) => guide(&skill.dir),
        Kind::AgentSkill(entry) => guide(&entry.path),
        _ => None,
    };
    enum Probe { Saved(Mcp), Agent(catalog::OwnedEntry) }
    let probe = match &item.kind {
        Kind::Mcp(m) if item.on && !remove => Some(Probe::Saved(m.clone())),
        Kind::AgentMcp(entry) if !remove => Some(Probe::Agent(entry.clone())),
        _ => None,
    };
    let generation = hub.update(cx, |hub, _| {
        hub.generation += 1;
        let restore = hub.drawer.take().map_or(restore, |old| old.restore);
        hub.drawer = Some(Drawer {
            key: item.key.clone(),
            name: item.name.clone(),
            remove,
            generation: hub.generation,
            closing: false,
            focus: focus.clone(),
            restore,
            tools: None,
            calls: Vec::new(),
            guide,
        });
        hub.generation
    });
    focus.focus(window, cx);
    cx.notify();
    let Some(server) = probe else { return };
    let project = match &server {
        Probe::Saved(Mcp { scope: Scope::Project { root }, .. }) => root.clone(),
        _ => mcp_card::project(workspace, cx),
    };
    let hub = hub.downgrade();
    cx.spawn(async move |this, cx| {
        let (tools, calls) = cx.background_spawn(async move {
            let data = root();
            match server {
                Probe::Saved(server) => {
                    let calls = bridge::last_calls(&data, &server.name);
                    let tools = bridge::probe_saved(&data, &server, &project)
                        .map(|tools| tools.into_iter().map(|tool| tool.name).collect())
                        .map_err(|_| "无法读取工具，请检查连接或重新登录".to_owned());
                    (tools, calls)
                }
                Probe::Agent(entry) => {
                    let tools = Candidate::read(entry).probe(&project)
                        .map(|found| found.tools.into_iter().map(|tool| tool.name).collect())
                        .map_err(|error| error.to_string());
                    (tools, Vec::new())
                }
            }
        }).await;
        let _ = this.update(cx, |_, cx| {
            let _ = hub.update(cx, |hub, _| {
                if let Some(drawer) = hub.drawer.as_mut().filter(|drawer| drawer.generation == generation) {
                    drawer.tools = Some(tools);
                    drawer.calls = calls;
                }
            });
            cx.notify();
        });
    }).detach();
}

fn close_drawer(hub: &Entity<Hub>, window: &mut Window, cx: &mut App) {
    let Some((generation, restore)) = hub.update(cx, |hub, _| {
        let drawer = hub.drawer.as_mut().filter(|drawer| !drawer.closing)?;
        drawer.closing = true;
        Some((drawer.generation, drawer.restore.clone()))
    }) else {
        return;
    };
    if let Some(restore) = restore {
        restore.focus(window, cx);
    }
    with_workspace(window, cx);
    let hub = hub.downgrade();
    let delay = if cx.reduce_motion() { 0 } else { 150 };
    window.spawn(cx, async move |cx| {
        cx.background_executor().timer(Duration::from_millis(delay)).await;
        let _ = cx.update(|window, cx| {
            let _ = hub.update(cx, |hub, _| {
                if hub.drawer.as_ref().is_some_and(|drawer| drawer.generation == generation) {
                    hub.drawer = None;
                }
            });
            with_workspace(window, cx);
        });
    }).detach();
}

fn set_busy(hub: &Entity<Hub>, key: &str, busy: bool, cx: &mut App) {
    hub.update(cx, |hub, _| {
        if busy { hub.busy.insert(key.to_owned()); } else { hub.busy.remove(key); }
    });
}

/// Shares an agent's service with the other agents, or puts the agent's version in place of Dolina's.
fn share_mcp(hub: &Entity<Hub>, key: String, entry: catalog::OwnedEntry, replace: Option<Mcp>, workspace: &Workspace,
    window: &mut Window, cx: &mut Context<Workspace>) {
    let cwd = mcp_card::project(workspace, cx);
    let name = sharing_ui::title(&entry.name);
    set_busy(hub, &key, true, cx);
    cx.notify();
    let hub = hub.downgrade();
    let adopt = replace.is_some();
    cx.spawn_in(window, async move |this, cx| {
        let result = cx.background_spawn(async move {
            let inspected = Candidate::read(entry).probe(&cwd)?;
            let audience = Audience { agents: replace.as_ref().and_then(|old| old.options.agents.clone()), scope: Scope::All, manual: false };
            sharing::import_replacing(&root(), &[inspected], &audience, replace.as_ref()).map(|_| ())
        }).await;
        let _ = this.update_in(cx, |_, window, cx| {
            let _ = hub.update(cx, |hub, _| hub.busy.remove(&key));
            match result {
                Ok(()) if adopt => window.push_notification(format!("已改用 {name} 的原配置，所有智能体保持一致"), cx),
                Ok(()) => {}
                Err(error) => window.push_notification(error, cx),
            }
            cx.notify();
        });
    }).detach();
}

fn toggle(hub: &Entity<Hub>, item: &Item, workspace: &Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let data = root();
    let result = match &item.kind {
        Kind::Skill(skill) => Library::update(&data, |state| {
            let found = state.skills.iter_mut().find(|other| other.id == skill.id).ok_or(CHANGED)?;
            found.on = !found.on;
            Ok(())
        }),
        Kind::Mcp(m) if m.options.imported_from.is_some() && m.on => sharing::remove(&data, m),
        Kind::Mcp(m) => {
            if mcp_card::plugin_off(&Library::load(&data).unwrap_or_default(), m) {
                window.push_notification("请先在插件页开启来源插件", cx);
                return;
            }
            Library::update(&data, |state| {
                let found = state.mcp.iter_mut().find(|other| *other == m).ok_or(CHANGED)?;
                found.on = !found.on;
                Ok(())
            })
        }
        Kind::Project(review, Status::Approved) => {
            project_ui::revoke(&review.receipt, window, cx);
            return;
        }
        Kind::Project(review, _) => {
            open(FormKind::ProjectReview(review.clone()), window, cx);
            return;
        }
        Kind::AgentSkill(entry) => Library::update(&data, |state| {
            let key = entry.share_key();
            let mut share = state.agent_skills.remove(&key).unwrap_or_default();
            share.off = !share.off;
            if share != AgentShare::default() {
                state.agent_skills.insert(key, share);
            }
            Ok(())
        }),
        Kind::AgentMcp(entry) => {
            share_mcp(hub, item.key.clone(), entry.clone(), None, workspace, window, cx);
            return;
        }
    };
    show_result(result, window, cx);
}

fn adopt(hub: &Entity<Hub>, item: &Item, workspace: &Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(entry) = item.shadow.clone() else { return };
    let who = entry.agent.map_or_else(|| "共享目录".into(), agent_label);
    match &item.kind {
        Kind::Skill(skill) => match catalog::adopt_skill(&root(), &skill.id, &entry) {
            Ok(()) => {
                close_drawer(hub, window, cx);
                window.push_notification(format!("已改用 {who} 的版本，所有智能体保持一致"), cx);
                cx.notify();
            }
            Err(error) => window.push_notification(error, cx),
        },
        Kind::Mcp(m) => {
            close_drawer(hub, window, cx);
            share_mcp(hub, item.key.clone(), entry, Some(m.clone()), workspace, window, cx);
        }
        _ => {}
    }
}

fn remove(hub: &Entity<Hub>, item: &Item, window: &mut Window, cx: &mut Context<Workspace>) {
    let data = root();
    let result = match &item.kind {
        Kind::Skill(skill) => catalog::remove_skill(&data, &skill.id),
        Kind::Mcp(m) => sharing::remove(&data, m),
        _ => return,
    };
    match result {
        Ok(()) => {
            close_drawer(hub, window, cx);
            window.push_notification(format!("已从 Dolina 移除 {}", item.name), cx);
            cx.notify();
        }
        Err(error) => window.push_notification(error, cx),
    }
}

fn show_update(skill: &Skill, hub: &Entity<Hub>, window: &mut Window, cx: &mut Context<Workspace>) {
    let focus = hub.read(cx).drawer.as_ref().and_then(|drawer| drawer.restore.clone())
        .or_else(|| window.focused(cx)).unwrap_or_else(|| cx.focus_handle());
    close_drawer(hub, window, cx);
    skill_update::open_dialog(skill.clone(), focus.clone(), focus, root(), window, cx);
}

/// Goes to the service a skill works through, or offers to add it.
fn show_service(item: &Item, owned: &catalog::Owned, state: &Library, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(name) = item.service.clone() else { return };
    if let Some(m) = state.mcp.iter().find(|m| same_server(&m.name, &name)) {
        navigation::go(SettingsTab::Mcp, m.name.clone(), window, cx);
    } else if let Some(entry) = owned.mcp.iter().find(|entry| same_server(&entry.name, &name)) {
        navigation::go(SettingsTab::Mcp, format!("agent-mcp-{}-{}", entry.agent.unwrap_or_default(), entry.name), window, cx);
    } else {
        open(FormKind::Mcp { name, transport: String::new() }, window, cx);
    }
}

fn fix(hub: &Entity<Hub>, item: &Item, owned: &catalog::Owned, state: &Library, workspace: &Workspace,
    window: &mut Window, cx: &mut Context<Workspace>) {
    match (&item.problem, &item.kind) {
        (Some(Problem::Login), Kind::Mcp(m)) => open(FormKind::Probe(m.clone()), window, cx),
        (Some(Problem::Review), Kind::Project(review, _)) => open(FormKind::ProjectReview(review.clone()), window, cx),
        (Some(Problem::Update), Kind::Skill(skill)) => show_update(skill, hub, window, cx),
        (Some(Problem::Service(_)), _) => show_service(item, owned, state, window, cx),
        _ => open_drawer(hub, item, false, workspace, window, cx),
    }
}

fn menu(hub: &Entity<Hub>, item: &Item, owned: &Rc<catalog::Owned>, state: &Rc<Library>) -> Vec<Line> {
    let mut lines = Vec::new();
    let entry = |label: String, icon: IconName, run: Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>| {
        Line::Item(Entry::new(label, icon, move |workspace, window, cx| run(workspace, window, cx)))
    };
    let (h, it) = (hub.clone(), item.clone());
    lines.push(entry("查看详情".into(), IconName::FileText, Rc::new(move |workspace, window, cx| open_drawer(&h, &it, false, workspace, window, cx))));
    if let Kind::Mcp(m) = &item.kind && item.on {
        let m = m.clone();
        let label = if m.options.relogin.is_some() { "重新登录" } else { "重新连接" };
        lines.push(entry(label.into(), IconName::RefreshCw, Rc::new(move |_, window, cx| open(FormKind::Probe(m.clone()), window, cx))));
    }
    if item.adoptable() && let Some(shadow) = &item.shadow {
        let (h, it) = (hub.clone(), item.clone());
        let who = shadow.agent.map_or_else(|| "共享目录".into(), agent_label);
        lines.push(entry(format!("改用 {who} 的版本"), IconName::RefreshCw, Rc::new(move |workspace, window, cx| adopt(&h, &it, workspace, window, cx))));
    }
    if let Some(skill) = item.update() {
        let (h, skill) = (hub.clone(), skill.clone());
        lines.push(entry("查看更新".into(), IconName::RefreshCw, Rc::new(move |_, window, cx| show_update(&skill, &h, window, cx))));
    }
    if item.service.as_deref().is_some_and(|name| state.mcp.iter().any(|m| same_server(&m.name, name))) {
        let (it, owned, state) = (item.clone(), owned.clone(), state.clone());
        lines.push(entry("查看关联服务".into(), IconName::Server, Rc::new(move |_, window, cx| show_service(&it, &owned, &state, window, cx))));
    }
    let label = if item.agent_owned() {
        if item.on { "停止共享" } else { "共享给其他智能体" }
    } else if item.on {
        "停用"
    } else {
        "启用"
    };
    let (h, it) = (hub.clone(), item.clone());
    lines.push(entry(label.into(), if item.on { IconName::Pause } else { IconName::Play },
        Rc::new(move |workspace, window, cx| toggle(&h, &it, workspace, window, cx))));
    if item.removable() {
        let (h, it) = (hub.clone(), item.clone());
        lines.push(Line::Rule);
        lines.push(Line::Item(Entry::new("从 Dolina 移除…", IconName::Trash, move |workspace, window, cx| {
            open_drawer(&h, &it, true, workspace, window, cx)
        }).danger()));
    }
    lines
}

fn agent_mark(id: &str, size: f32) -> Option<Div> {
    let kind = crate::agents::AgentKind::from_id(id)?;
    Some(crate::agents::mark(kind.setup(), size).rounded(px(4.)).text_size(px(9.5)))
}

fn badge_tile(item: &Item, size: f32, radius: f32) -> Div {
    let tint = if item.plugin { theme::ACCENT_TEXT } else { theme::MUTED };
    h_flex()
        .size(px(size))
        .flex_none()
        .justify_center()
        .rounded(px(radius))
        .bg(theme::alpha(tint, 0.10))
        .text_color(color(tint))
        .child(Icon::new(item.icon).size(px(19.)))
}

fn title_line(item: &Item, size: f32) -> Div {
    h_flex()
        .min_w_0()
        .gap(px(8.))
        .text_size(px(size))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color(theme::TEXT))
        .child(div().min_w_0().truncate().child(item.name.clone()))
        .when_some(item.tag.clone(), |line, tag| line.child(
            div().flex_none().px(px(6.)).py(px(2.)).rounded(px(5.)).bg(color(theme::RAISED))
                .text_size(px(11.)).font_weight(FontWeight::NORMAL).text_color(color(theme::MUTED)).child(tag),
        ))
        .when_some(item.who().filter(|_| item.on), |line, who| line.child(
            h_flex().flex_none().ml(px(2.)).gap(px(3.)).children(who.iter().filter_map(|id| agent_mark(id, 16.))),
        ))
}

/// The list's switch, 30 × 18.
fn row_switch(id: String, label: String, on: bool, run: Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>,
    cx: &mut Context<Workspace>) -> AnyElement {
    let keyboard = run.clone();
    h_flex()
        .id(id)
        .test_support()
        .flex_none()
        .role(Role::Switch)
        .aria_label(label)
        .aria_toggled(if on { gpui_kit::Toggled::True } else { gpui_kit::Toggled::False })
        .tab_index(0)
        .cursor_pointer()
        .rounded_full()
        .focus_visible(|item| item.border_1().border_color(color(theme::ACCENT)))
        .child(crate::widgets::switch(on))
        .on_key_down(cx.listener(move |workspace, event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "space" | "enter") {
                cx.stop_propagation();
                keyboard(workspace, window, cx);
            }
        }))
        .on_click(cx.listener(move |workspace, _, window, cx| run(workspace, window, cx)))
        .into_any_element()
}

fn pressable(id: impl Into<ElementId>, label: impl Into<SharedString>,
    run: Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>, cx: &mut Context<Workspace>) -> gpui_kit::base::ObservedElement<gpui_kit::Stateful<Div>> {
    let keyboard = run.clone();
    h_flex()
        .id(id)
        .test_support()
        .role(Role::Button)
        .aria_label(label.into())
        .tab_index(0)
        .cursor_pointer()
        .on_key_down(cx.listener(move |workspace, event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "space" | "enter") {
                cx.stop_propagation();
                keyboard(workspace, window, cx);
            }
        }))
        .on_click(cx.listener(move |workspace, _, window, cx| run(workspace, window, cx)))
}

struct Page {
    hub: Entity<Hub>,
    owned: Rc<catalog::Owned>,
    state: Rc<Library>,
    narrow: bool,
    tight: bool,
}

fn row(page: &Page, item: &Item, index: usize, cx: &mut Context<Workspace>) -> AnyElement {
    let hub = &page.hub;
    let id = SharedString::from(format!("hub-row-{}", item.key));
    let row_id = ElementId::Name(id.clone());
    let busy = hub.read(cx).busy.contains(&item.key);
    let outlined = is_outlined(&row_id, cx);
    let open_detail: Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)> = {
        let (h, it) = (hub.clone(), item.clone());
        Rc::new(move |workspace, window, cx| open_drawer(&h, &it, false, workspace, window, cx))
    };
    let main = pressable(("hub-main", index), format!("查看 {} 详情", item.name), open_detail, cx)
        .flex_1()
        .min_w_0()
        .gap(px(if page.tight { 10. } else { 15. }))
        .py(px(12.))
        .rounded(px(7.))
        .when(!item.on && !busy, |main| main.opacity(0.58))
        .focus_visible(|main| main.border_1().border_color(color(theme::ACCENT)))
        .when(!page.narrow || !page.tight, |main| main.child(badge_tile(item, if page.tight { 34. } else { 38. }, 10.)))
        .child(v_flex().flex_1().min_w_0()
            .child(title_line(item, if page.narrow { 13. } else { 14. }))
            .child(div().mt(px(4.)).text_size(px(if page.narrow { 12. } else { 13. })).line_height(relative(1.5))
                .text_color(color(theme::MUTED)).when(!page.narrow, |desc| desc.truncate()).child(item.desc.clone())));
    let state = if busy {
        Some(h_flex().flex_none().gap(px(7.)).text_size(px(12.5)).text_color(color(theme::TEXT_2))
            .child(div().size(px(6.)).rounded_full().bg(color(theme::ACCENT)))
            .child("连接中…").into_any_element())
    } else {
        item.problem.clone().filter(|problem| item.on || matches!(problem, Problem::Review)).map(|problem| {
            let (h, it, owned, state) = (hub.clone(), item.clone(), page.owned.clone(), page.state.clone());
            pressable(("hub-fix", index), problem.label(), Rc::new(move |workspace, window, cx| fix(&h, &it, &owned, &state, workspace, window, cx)), cx)
                .flex_none()
                .gap(px(3.))
                .px(px(6.))
                .py(px(5.))
                .mx(px(-6.))
                .rounded(px(6.))
                .whitespace_nowrap()
                .text_size(px(12.5))
                .text_color(color(theme::ACCENT_TEXT))
                .hover(|fix| fix.bg(theme::alpha(theme::ACCENT, 0.10)))
                .focus_visible(|fix| fix.border_1().border_color(color(theme::ACCENT)))
                .child(problem.label())
                .child(Icon::new(IconName::ChevronRight).size(px(12.)))
                .into_any_element()
        })
    };
    let switch = {
        let (h, it) = (hub.clone(), item.clone());
        row_switch(format!("hub-switch-{}", item.key), item.name.clone(), item.on,
            Rc::new(move |workspace, window, cx| toggle(&h, &it, workspace, window, cx)), cx)
    };
    let bounds = Rc::new(Cell::new(Bounds::<Pixels>::default()));
    let more = {
        let (h, it, owned, state, measured, outline) = (hub.clone(), item.clone(), page.owned.clone(), page.state.clone(), bounds.clone(), row_id.clone());
        let open_menu: Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)> = Rc::new(move |workspace, window, cx| {
            let lines = menu(&h, &it, &owned, &state);
            workspace.open_menu_lines(lines, if it.mcp() { "服务操作" } else { "技能操作" }, Some(outline.clone()),
                MenuPlace::PanelEnd(measured.get()), window, cx);
        });
        div().relative().flex_none()
            .child(pressable(("hub-more", index), format!("{} 更多操作", item.name), open_menu, cx)
                .size(px(30.))
                .justify_center()
                .rounded(px(7.))
                .text_color(color(if outlined { theme::TEXT } else { theme::MUTED }))
                .when(outlined, |more| more.bg(color(theme::RAISED_2)))
                .hover(|more| more.bg(color(theme::RAISED_2)).text_color(color(theme::TEXT)))
                .focus_visible(|more| more.border_1().border_color(color(theme::ACCENT)))
                .child(Icon::new(IconName::Ellipsis).size(px(16.))))
            .child(canvas(move |area, _, _| bounds.set(area), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
    };
    let context = {
        let (h, it, owned, state, outline) = (hub.clone(), item.clone(), page.owned.clone(), page.state.clone(), row_id.clone());
        cx.listener(move |workspace: &mut Workspace, event: &gpui_kit::MouseDownEvent, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
            let lines = menu(&h, &it, &owned, &state);
            workspace.open_menu_lines(lines, if it.mcp() { "服务操作" } else { "技能操作" }, Some(outline.clone()),
                MenuPlace::Panel(event.position), window, cx);
        })
    };
    div()
        .id(row_id)
        .group(id.clone())
        .relative()
        .border_b_1()
        .border_color(color(theme::LINE_SOFT))
        .on_mouse_down(MouseButton::Right, context)
        .child(div().absolute().top(px(3.)).bottom(px(3.)).left(px(-9.)).right(px(-9.)).rounded(px(9.))
            .when(outlined, |glow| glow.bg(theme::alpha(theme::HOVER, 0.76)))
            .group_hover(id.clone(), |glow| glow.bg(theme::alpha(theme::HOVER, 0.76))))
        .child(h_flex()
            .relative()
            .min_h(px(72.))
            .gap(px(if page.narrow { 9. } else if page.tight { 12. } else { 20. }))
            .pl(px(if page.tight { 0. } else { 3. }))
            .pr(px(if page.tight { 0. } else { 5. }))
            .child(main)
            .children(state)
            .child(switch)
            .child(more))
        .into_any_element()
}

fn add_menu(page: &Page, mcp: bool, cx: &mut Context<Workspace>) -> AnyElement {
    let bounds = Rc::new(Cell::new(Bounds::<Pixels>::default()));
    let measured = bounds.clone();
    let owned = page.owned.clone();
    let state = page.state.clone();
    let id = ElementId::Name(if mcp { "hub-add-mcp" } else { "hub-add-skill" }.into());
    let outline = id.clone();
    let open_menu: Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)> = Rc::new(move |workspace, window, cx| {
        let item = |label: &'static str, icon: IconName, run: Box<dyn Fn(&mut Window, &mut Context<Workspace>)>| {
            Line::Item(Entry::new(label, icon, move |_, window, cx| run(window, cx)))
        };
        let lines = if mcp {
            let found = owned.mcp.iter().filter(|entry| !state.mcp.iter().any(|m| same_server(&m.name, &entry.name))).cloned().collect::<Vec<_>>();
            vec![
                item("粘贴网址或启动命令", IconName::Link, Box::new(|window, cx| open(FormKind::Mcp { name: String::new(), transport: String::new() }, window, cx))),
                item("从本机导入", IconName::Monitor, Box::new(move |window, cx| {
                    if found.is_empty() {
                        window.push_notification("没有发现可导入的服务", cx);
                    } else {
                        let route = sharing_ui::Route::Import(found.clone());
                        Workspace::with_global(window, cx, move |workspace, window, cx| sharing_ui::open(workspace, route, window, cx));
                    }
                })),
                item("浏览服务目录", IconName::Grid2x2, Box::new(|window, cx| open(FormKind::Registry, window, cx))),
            ]
        } else {
            vec![
                item("浏览技能市场", IconName::Grid2x2, Box::new(|window, cx| open(FormKind::SkillMarket, window, cx))),
                item("从 GitHub 安装", IconName::Link, Box::new(|window, cx| open(FormKind::Skill, window, cx))),
                item("从本地文件夹添加", IconName::Folder, Box::new(|window, cx| open(FormKind::Skill, window, cx))),
            ]
        };
        workspace.open_menu_lines(lines, if mcp { "添加服务" } else { "添加技能" }, Some(outline.clone()),
            MenuPlace::PanelEnd(measured.get()), window, cx);
    });
    div().relative().flex_none()
        .child(pressable(id, if mcp { "添加服务" } else { "添加技能" }, open_menu, cx)
            .h(px(32.))
            .px(px(14.))
            .gap(px(7.))
            .rounded(px(9.))
            .border_1()
            .border_color(color(theme::ACCENT))
            .bg(color(theme::ACCENT))
            .text_color(color(theme::ACCENT_INK))
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap()
            .hover(|button| button.opacity(0.9))
            .focus_visible(|button| button.border_color(color(theme::ACCENT_TEXT)))
            .child(Icon::new(IconName::Plus).size(px(14.)))
            .child(if mcp { "添加服务" } else { "添加技能" })
            .child(Icon::new(IconName::ChevronDown).size(px(14.))))
        .child(canvas(move |area, _, _| bounds.set(area), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
        .into_any_element()
}

fn master(state: &Library, mcp: bool, narrow: bool, cx: &mut Context<Workspace>) -> AnyElement {
    let on = if mcp { state.merge_mcp } else { state.skill_index };
    let hint = match (mcp, on) {
        (false, true) => "所有技能合成一个 dolina-skills 交给智能体，用到哪个再读哪个。",
        (false, false) => "每个技能单独交给智能体，每个技能的说明都会占用上下文。",
        (true, true) => "所有服务合成一个 dolina 入口交给智能体，用到时再搜索和调用工具。",
        (true, false) => "每个服务单独交给智能体，所有工具在对话开始时就占用上下文。",
    };
    let flip: fn(&mut Library) = if mcp { |state| state.merge_mcp = !state.merge_mcp } else { |state| state.skill_index = !state.skill_index };
    let knob = h_flex()
        .relative()
        .flex_none()
        .w(px(36.))
        .h(px(21.))
        .rounded(px(12.))
        .bg(color(if on { theme::ACCENT } else { theme::SWITCH_OFF }))
        .child(div().absolute().top(px(2.)).left(px(if on { 17. } else { 2. })).size(px(17.)).rounded_full()
            .bg(if on { color(0xffffff) } else { color(theme::SWITCH_KNOB) }));
    let toggle = move |window: &mut Window, cx: &mut Context<Workspace>| {
        show_result(Library::update(&root(), |state| {
            flip(state);
            Ok(())
        }), window, cx);
    };
    h_flex()
        .gap(px(18.))
        .when(narrow, |card| card.items_start().px(px(14.)).py(px(12.)))
        .when(!narrow, |card| card.px(px(18.)).py(px(15.)))
        .justify_between()
        .mb(px(14.))
        .rounded(px(12.))
        .border_1()
        .border_color(color(theme::LINE))
        .bg(color(theme::SIDE))
        .child(v_flex().min_w_0()
            .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).line_height(relative(1.5)).child("由 Dolina 统一管理"))
            .child(div().mt(px(3.)).text_size(px(12.5)).line_height(relative(1.5)).text_color(color(theme::MUTED)).child(hint)))
        .child(h_flex()
            .id(if mcp { "hub-master-mcp" } else { "hub-master-skills" })
            .test_support()
            .flex_none()
            .when(narrow, |switch| switch.mt(px(1.)))
            .role(Role::Switch)
            .aria_label("由 Dolina 统一管理")
            .aria_description(hint)
            .aria_toggled(if on { gpui_kit::Toggled::True } else { gpui_kit::Toggled::False })
            .tab_index(0)
            .cursor_pointer()
            .rounded_full()
            .focus_visible(|switch| switch.border_1().border_color(color(theme::ACCENT)))
            .child(knob)
            .on_key_down(cx.listener(move |_, event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "space" | "enter") {
                    cx.stop_propagation();
                    toggle(window, cx);
                }
            }))
            .on_click(cx.listener(move |_, _, window, cx| toggle(window, cx))))
        .into_any_element()
}

pub(super) fn render(view: crate::plugins::settings_pages::View<'_, '_>, mcp: bool) -> AnyElement {
    let crate::plugins::settings_pages::View { state, viewport, workspace, window, cx, .. } = view;
    let owned = display_catalog(cx);
    let projects = project_ui::items(workspace, state, mcp, cx);
    let items = collect(state, &owned, projects, mcp);
    let hub = hub(mcp, window, cx);
    let nav = if viewport < 810. { 228. } else { 288. };
    let width = (viewport - nav - if viewport - nav < 670. { 48. } else { 80. }).min(960.);
    let page = Page { hub: hub.clone(), owned: owned.clone(), state: Rc::new(state.clone()), narrow: width <= 505., tight: width <= 640. };
    let noun = if mcp { "服务" } else { "技能" };
    let query = hub.read(cx).query.clone();
    let needle = query.read(cx).value().trim().to_lowercase();
    let shown = items.iter().enumerate().filter(|(_, item)| needle.is_empty() || [
        item.name.as_str(), item.desc.as_str(), item.source.as_str(), item.scope.as_str(), item.tag.as_deref().unwrap_or_default(),
    ].join(" ").to_lowercase().contains(&needle)).map(|(index, item)| (index, item.clone())).collect::<Vec<_>>();
    let tab = if mcp { SettingsTab::Mcp } else { SettingsTab::Skills };
    let focused = query.read(cx).focus_handle(cx).is_focused(window);
    let search = h_flex()
        .id(if mcp { "hub-find-mcp" } else { "hub-find-skills" })
        .when(page.narrow, |find| find.w_full().h(px(34.)))
        .when(!page.narrow, |find| find.flex_shrink(1.).flex_basis(px(236.)).min_w(px(125.)).h(px(32.)))
        .rounded(px(9.))
        .border_1()
        .border_color(color(if focused { theme::ACCENT } else { theme::LINE }))
        .bg(color(theme::FIELD))
        .text_size(px(12.5))
        .child(Input::new(&query).appearance(false).prefix(Icon::new(IconName::Search).size(px(16.)).text_color(color(theme::MUTED)))
            .h(px(if page.narrow { 34. } else { 32. })).aria_label(format!("搜索{noun}")));
    let total = div().text_size(px(12.5)).text_color(color(theme::MUTED)).child(format!("{} 个{noun}", items.len()));
    let bar = if page.narrow {
        v_flex().gap(px(4.)).pb(px(8.)).child(search).child(total)
    } else {
        h_flex().justify_between().gap(px(16.)).pb(px(8.)).child(total).child(search)
    };
    let rows = shown.iter().map(|(index, item)| {
        let row = row(&page, item, *index, cx);
        navigation::target(workspace, tab, &item.key, row, window, cx)
    }).collect::<Vec<_>>();
    let empty = rows.is_empty().then(|| {
        let reset = query.clone();
        v_flex().items_center().py(px(55.)).text_size(px(13.)).line_height(relative(2.)).text_color(color(theme::MUTED))
            .child(if items.is_empty() { format!("还没有{noun}") } else { "没有符合条件的结果".into() })
            .when(!items.is_empty(), |empty| empty.child(
                pressable("hub-reset", "显示全部", Rc::new(move |_, window, cx| reset.update(cx, |input, cx| input.set_value("", window, cx))), cx)
                    .text_size(px(12.5)).text_color(color(theme::ACCENT_TEXT)).hover(|link| link.underline()).child("显示全部")))
    });
    let drawer = drawer(&page, &items, window, cx);
    v_flex()
        .child(h_flex().justify_between().items_center().gap(px(12.)).mb(px(18.))
            .child(div().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).child(if mcp { "MCP 服务" } else { "技能" }))
            .child(add_menu(&page, mcp, cx)))
        .child(master(state, mcp, page.narrow, cx))
        .child(bar)
        .child(v_flex().border_t_1().border_color(color(theme::LINE)).children(rows).children(empty))
        .children(drawer)
        .into_any_element()
}

fn foot_button(id: &'static str, label: impl Into<SharedString>, look: Look, enabled: bool,
    run: Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>, cx: &mut Context<Workspace>) -> AnyElement {
    let label = label.into();
    let (bg, border, text) = match look {
        Look::Primary => (color(theme::ACCENT), color(theme::ACCENT), color(theme::ACCENT_INK)),
        Look::Danger => (color(0xbc4343), color(0xbc4343), color(0xffffff)),
        Look::Plain => (color(theme::RAISED), color(theme::LINE), color(theme::TEXT_2)),
    };
    pressable(id, label.clone(), run, cx)
        .h(px(32.))
        .px(px(14.))
        .gap(px(7.))
        .rounded(px(9.))
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_color(text)
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .when(!enabled, |button| button.opacity(0.4))
        .when(matches!(look, Look::Plain), |button| button.hover(|button| button.bg(color(theme::RAISED_2))))
        .when(!matches!(look, Look::Plain), |button| button.hover(|button| button.opacity(0.9)))
        .focus_visible(|button| button.border_color(color(theme::ACCENT_TEXT)))
        .child(label)
        .into_any_element()
}

#[derive(Clone, Copy)]
enum Look {
    Plain,
    Primary,
    Danger,
}

fn group(rows: Vec<AnyElement>) -> Div {
    v_flex().rounded(px(11.)).border_1().border_color(color(theme::LINE)).bg(color(theme::MAIN)).px(px(14.))
        .children(rows.into_iter().enumerate().map(|(index, row)| {
            div().when(index > 0, |row| row.border_t_1().border_color(color(theme::LINE_SOFT))).child(row)
        }))
}

fn pair(name: impl Into<SharedString>, value: impl IntoElement) -> AnyElement {
    h_flex().min_h(px(45.)).py(px(8.)).justify_between().gap(px(10.)).text_size(px(13.)).line_height(relative(1.5))
        .child(div().flex_none().text_color(color(theme::MUTED)).child(name.into()))
        .child(div().min_w_0().text_color(color(theme::TEXT)).child(value))
        .into_any_element()
}

fn heading4(text: impl Into<SharedString>) -> Div {
    div().mt(px(24.)).mb(px(9.)).text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(text.into())
}

fn note(text: impl Into<SharedString>) -> Div {
    div().mt(px(14.)).px(px(14.)).py(px(12.)).rounded(px(9.)).bg(theme::alpha(theme::ACCENT, 0.08))
        .text_size(px(12.5)).line_height(relative(1.7)).text_color(color(theme::TEXT_2)).child(text.into())
}

fn dot(text: impl Into<SharedString>, tone: theme::Tone) -> Div {
    h_flex().gap(px(7.)).text_size(px(12.5)).whitespace_nowrap().text_color(color(theme::TEXT_2))
        .child(div().size(px(6.)).flex_none().rounded_full().bg(color(tone)))
        .child(text.into())
}

fn link(id: impl Into<ElementId>, label: String, run: Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>,
    cx: &mut Context<Workspace>) -> AnyElement {
    pressable(id, label.clone(), run, cx).text_size(px(12.5)).text_color(color(theme::ACCENT_TEXT))
        .hover(|link| link.underline()).child(format!("{label} ›")).into_any_element()
}

/// Checks the agents an item goes to. One agent always keeps it, unless it is an agent's own.
fn pick_agent(item: &Item, agent: &'static str, window: &mut Window, cx: &mut Context<Workspace>) {
    let others = AGENTS.into_iter().filter(|id| !item.natives.contains(id)).map(str::to_owned).collect::<BTreeSet<_>>();
    let mut picked = item.agents.clone().unwrap_or_else(|| others.clone()).intersection(&others).cloned().collect::<BTreeSet<_>>();
    if !picked.remove(agent) {
        picked.insert(agent.to_owned());
    }
    if picked.is_empty() && !item.agent_owned() {
        window.push_notification("至少留一个智能体", cx);
        return;
    }
    let next = (picked != others).then_some(picked);
    let result = Library::update(&root(), |state| {
        match &item.kind {
            Kind::Skill(skill) => state.skills.iter_mut().find(|other| other.id == skill.id).ok_or(CHANGED)?.agents = next,
            Kind::Mcp(m) => state.mcp.iter_mut().find(|other| *other == m).ok_or(CHANGED)?.options.agents = next,
            Kind::AgentSkill(entry) => {
                let key = entry.share_key();
                let mut share = state.agent_skills.remove(&key).unwrap_or_default();
                share.agents = next;
                if share != AgentShare::default() {
                    state.agent_skills.insert(key, share);
                }
            }
            _ => {}
        }
        Ok(())
    });
    show_result(result, window, cx);
}

fn drawer(page: &Page, items: &[Item], window: &mut Window, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    let hub = page.hub.clone();
    let (key, name, remove_view, generation, closing, focus, tools, calls, guide) = {
        let drawer = hub.read(cx).drawer.as_ref()?;
        (drawer.key.clone(), drawer.name.clone(), drawer.remove, drawer.generation, drawer.closing, drawer.focus.clone(),
            drawer.tools.clone(), drawer.calls.clone(), drawer.guide.clone())
    };
    let found = items.iter().find(|item| item.key == key).or_else(|| {
        (!closing).then(|| items.iter().find(|item| item.agent_owned() && item.mcp() && same_server(&item.name, &name))).flatten()
    });
    let Some(item) = found.cloned() else {
        if !closing {
            let hub = hub.clone();
            window.on_next_frame(move |window, cx| close_drawer(&hub, window, cx));
        }
        return None;
    };
    if item.key != key {
        let (hub, new_key) = (hub.clone(), item.key.clone());
        window.on_next_frame(move |_, cx| hub.update(cx, |hub, _| {
            if let Some(drawer) = hub.drawer.as_mut().filter(|drawer| drawer.generation == generation) {
                drawer.key = new_key;
            }
        }));
    }
    let busy = hub.read(cx).busy.contains(&item.key);
    let state = page.state.clone();
    let viewport = window.viewport_size();
    let width = viewport.width.min(px(430.));
    let noun = item.noun();
    let mcp = item.mcp();
    let action = |run: fn(&Entity<Hub>, &Item, &Workspace, &mut Window, &mut Context<Workspace>)| -> Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)> {
        let (h, it) = (hub.clone(), item.clone());
        Rc::new(move |workspace, window, cx| run(&h, &it, workspace, window, cx))
    };
    let close: Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)> = {
        let h = hub.clone();
        Rc::new(move |_, window, cx| close_drawer(&h, window, cx))
    };
    let mut body = v_flex().child(
        h_flex().gap(px(13.)).mt(px(8.)).mb(px(13.))
            .child(badge_tile(&item, 42., 12.))
            .child(v_flex().min_w_0()
                .child(div().text_size(px(17.)).line_height(relative(1.4)).font_weight(FontWeight::SEMIBOLD).child(item.name.clone()))
                .child(div().mt(px(4.)).text_size(px(12.5)).text_color(color(theme::MUTED)).child(format!("{} · {}", item.source, item.scope)))),
    ).child(div().text_size(px(13.)).line_height(relative(1.7)).text_color(color(theme::TEXT_2)).child(item.desc.clone()));
    let mut foot: Vec<AnyElement> = Vec::new();
    let title;
    if remove_view {
        title = "从 Dolina 移除".to_owned();
        body = body.child(note(format!("移除后，新对话将无法使用这项{noun}。原始文件和已有对话会保留。")));
        foot.push(foot_button("hub-cancel", "取消", Look::Plain, true, close.clone(), cx));
        let (h, it) = (hub.clone(), item.clone());
        foot.push(foot_button("hub-delete", "移除", Look::Danger, true, Rc::new(move |_, window, cx| remove(&h, &it, window, cx)), cx));
    } else {
        title = format!("{noun}详情");
        let owner = item.owner.clone().unwrap_or_else(|| "共享目录".into());
        let shadow_note = item.shadow.as_ref().map(|entry| {
            let who = entry.agent.map_or_else(|| "共享目录".into(), agent_label);
            note(format!("{who} 自带一个同名{noun}，{}和这里不同。{who} 的对话用它自带的，其他智能体用这里的。改用它的版本后各智能体保持一致，原配置不会改动。",
                if mcp { "配置" } else { "内容" }))
        });
        let own_note = item.agent_owned().then(|| {
            let file = if mcp { "配置" } else { "文件" };
            let whose = if item.owner.is_some() { format!("这是 {owner} 自己的{noun}") } else {
                format!("这是共享目录里的{noun}，{} 自己会读取", item.natives.iter().map(|id| agent_label(id)).collect::<Vec<_>>().join("、"))
            };
            note(format!("{whose}，Dolina 直接沿用原{file}。{}，原{file}不会改动。",
                if item.on { "共享后下面勾选的智能体也能用" } else { "共享后其他智能体也能用" }))
        });
        let checks = (!item.agent_owned() || item.on).then(|| {
            let rows = AGENTS.into_iter().map(|agent| {
                let label = agent_label(agent);
                let name = h_flex().gap(px(8.)).children(agent_mark(agent, 16.)).child(label.clone());
                let value = if item.natives.contains(&agent) {
                    div().text_size(px(12.5)).text_color(color(theme::MUTED)).child("自带").into_any_element()
                } else {
                    let on = item.agents.as_ref().is_none_or(|agents| agents.contains(agent));
                    let it = item.clone();
                    pressable(SharedString::from(format!("hub-agent-{agent}")), format!("给 {label} 用"),
                        Rc::new(move |_, window, cx| pick_agent(&it, agent, window, cx)), cx)
                        .role(Role::CheckBox)
                        .aria_toggled(if on { gpui_kit::Toggled::True } else { gpui_kit::Toggled::False })
                        .size(px(18.))
                        .justify_center()
                        .rounded(px(5.))
                        .border_1()
                        .border_color(color(if on { theme::ACCENT } else { theme::LINE }))
                        .when(on, |check| check.bg(color(theme::ACCENT)))
                        .focus_visible(|check| check.border_color(color(theme::ACCENT_TEXT)))
                        .child(Icon::new(IconName::Check).size(px(12.)).text_color(if on { color(theme::ACCENT_INK) } else { gpui_kit::transparent_black() }))
                        .into_any_element()
                };
                h_flex().min_h(px(45.)).py(px(8.)).justify_between().text_size(px(13.))
                    .child(name).child(value).into_any_element()
            }).collect::<Vec<_>>();
            v_flex().child(heading4("给哪些智能体")).child(group(rows))
        });
        if mcp {
            let status = if !item.on {
                dot(item.state_label(), theme::MUTED).text_color(color(theme::MUTED))
            } else if busy || tools.is_none() && matches!(item.kind, Kind::Mcp(_)) {
                dot("连接中…", theme::ACCENT)
            } else if matches!(item.problem, Some(Problem::Login)) {
                dot("需登录", theme::ACCENT)
            } else if matches!(tools, Some(Err(_))) {
                dot("连接失败", theme::ORANGE)
            } else if matches!(item.problem, Some(Problem::Review)) {
                dot("待审核", theme::ACCENT)
            } else {
                dot("已连接", theme::GREEN)
            };
            let mut rows = vec![pair("状态", status)];
            let related = page.state.skills.iter().find(|skill| catalog::required_mcp(&skill.description)
                .is_some_and(|name| same_server(&name, &item.name))).cloned();
            if let Some(skill) = related {
                rows.push(pair("关联技能", if page.state.merge_mcp {
                    let id = skill.id.clone();
                    link("hub-related-skill", skill.name.clone(), Rc::new(move |_, window, cx| navigation::go(SettingsTab::Skills, id.clone(), window, cx)), cx)
                } else {
                    div().child(format!("{} · 使用原配置", skill.name)).into_any_element()
                }));
            }
            rows.push(pair("最近调用", calls.first().cloned().unwrap_or_else(|| "暂无记录".into())));
            body = body.child(heading4("连接")).child(group(rows));
            if matches!(item.problem, Some(Problem::Login)) && item.on {
                body = body.child(note("登录已过期。重新登录后，所有对话都可以继续使用这个服务。"));
            }
            body = body.children(shadow_note).children(own_note).children(checks);
            if let Some(Ok(tools)) = &tools {
                body = body.child(heading4(format!("工具 · {}", tools.len()))).child(group(tools.iter().map(|tool| {
                    h_flex().min_h(px(45.)).py(px(8.)).gap(px(10.)).text_size(px(13.))
                        .child(Icon::new(IconName::Braces).size(px(14.)).text_color(color(theme::MUTED)))
                        .child(div().min_w_0().truncate().child(tool.clone())).into_any_element()
                }).collect()));
            } else if let Some(Err(error)) = &tools {
                body = body.child(note(error.clone()));
            }
        } else {
            let update_mode = match &item.kind {
                Kind::AgentSkill(_) => format!("跟随 {owner} 的原文件"),
                Kind::Skill(skill) if skill.owner.is_some() => "随插件更新".into(),
                Kind::Skill(skill) if skill.source.is_some() => "从 GitHub 检查更新".into(),
                _ => "跟随源文件".into(),
            };
            if let Some(guide) = guide {
                body = body.child(heading4("使用方式")).child(div().text_size(px(13.)).line_height(relative(1.7)).text_color(color(theme::TEXT_2)).child(guide));
            }
            let mut rows = vec![
                pair("状态", item.state_label()),
                pair("生效范围", item.scope.clone()),
                pair("更新方式", update_mode),
            ];
            if let Some(service) = item.service.clone() {
                let value = if !page.state.merge_mcp {
                    div().child(format!("{service} · 使用原配置")).into_any_element()
                } else {
                    let (it, owned, state) = (item.clone(), page.owned.clone(), state.clone());
                    let label = match page.state.mcp.iter().find(|m| same_server(&m.name, &service)) {
                        Some(m) => format!("{} · {}", sharing_ui::title(&m.name), needs(&page.state, &service)
                            .map_or("已连接", |_| if !m.on { "已停用" } else { "需登录" })),
                        None => format!("添加 {service}"),
                    };
                    link("hub-related-service", label, Rc::new(move |_, window, cx| show_service(&it, &owned, &state, window, cx)), cx)
                };
                rows.push(pair("关联服务", value));
            }
            body = body.child(heading4("技能信息")).child(group(rows));
            if let (Some(Problem::Service(_)), Some(service)) = (&item.problem, &item.service) {
                body = body.child(note(format!("这个技能要用到 {service}。处理好之后，所有智能体都能正常使用。")));
            }
            body = body.children(shadow_note).children(own_note).children(checks);
        }
        let toggle_label = if item.agent_owned() {
            if item.on { "停止共享".to_owned() } else { "共享给其他智能体".to_owned() }
        } else if matches!(item.kind, Kind::Project(_, Status::Pending | Status::Changed)) {
            "审核并启用".to_owned()
        } else if item.on {
            format!("停用{noun}")
        } else {
            format!("启用{noun}")
        };
        let primary_toggle = !item.on && item.problem.is_none() || matches!(item.kind, Kind::Project(_, Status::Pending | Status::Changed));
        let toggle_look = if primary_toggle && !item.adoptable() { Look::Primary } else { Look::Plain };
        foot.push(foot_button("hub-toggle", toggle_label, toggle_look, !busy, action(toggle), cx));
        if let Kind::Mcp(m) = &item.kind && item.on && !item.adoptable() {
            let m = m.clone();
            let login = m.options.relogin.is_some();
            foot.push(foot_button("hub-connect", if busy { "连接中…" } else if login { "重新登录" } else { "重新连接" },
                if login { Look::Primary } else { Look::Plain }, !busy, Rc::new(move |_, window, cx| open(FormKind::Probe(m.clone()), window, cx)), cx));
        }
        if item.adoptable() && let Some(entry) = &item.shadow {
            let who = entry.agent.map_or_else(|| "共享目录".into(), agent_label);
            foot.push(foot_button("hub-adopt", format!("改用 {who} 的版本"), Look::Primary, !busy, action(adopt), cx));
        } else if let Some(skill) = item.update().cloned() {
            let h = hub.clone();
            foot.push(foot_button("hub-update", "查看更新", Look::Primary, true, Rc::new(move |_, window, cx| show_update(&skill, &h, window, cx)), cx));
        }
    }
    let dismiss = hub.clone();
    let outside = hub.clone();
    let left = viewport.width - width;
    let ease = |t: f32| theme::ease(t, [0.2, 0.8, 0.2, 1.]);
    let reduce = cx.reduce_motion();
    let panel = v_flex()
        .id(("hub-drawer", generation))
        .test_support()
        .role(Role::Dialog)
        .aria_label(title.clone())
        .key_context(CONTEXT)
        .track_focus(&focus)
        .on_action(move |_: &HubDrawerDismiss, window, cx| close_drawer(&dismiss, window, cx))
        .absolute()
        .top_0()
        .h(viewport.height)
        .w(width)
        .occlude()
        .bg(color(theme::SIDE))
        .border_l_1()
        .border_color(color(theme::LINE))
        .shadow(vec![gpui_kit::BoxShadow { color: theme::shadow(0.13, 0.08), offset: point(px(-12.), px(0.)), blur_radius: px(45.), spread_radius: px(0.), inset: false }])
        .text_size(px(13.))
        .text_color(color(theme::TEXT))
        .child(h_flex().flex_none().justify_between().pt(px(24.)).px(px(22.)).pb(px(14.))
            .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(title))
            .child(pressable("hub-close", "关闭", close.clone(), cx).size(px(30.)).justify_center().rounded(px(7.))
                .text_color(color(theme::MUTED)).hover(|button| button.bg(color(theme::RAISED_2)).text_color(color(theme::TEXT)))
                .focus_visible(|button| button.border_1().border_color(color(theme::ACCENT)))
                .child(Icon::new(IconName::X).size(px(16.)))))
        .child(div().id("hub-drawer-body").flex_1().min_h_0().overflow_y_scroll().pt(px(4.)).px(px(24.)).pb(px(30.)).child(body))
        .when(!foot.is_empty(), |panel| panel.child(h_flex().flex_none().justify_end().flex_wrap().gap(px(10.))
            .border_t_1().border_color(color(theme::LINE)).py(px(16.)).px(px(24.)).children(foot)))
        .focus_trap(("hub-drawer-trap", generation), &focus);
    let (duration, out) = if closing { (150, true) } else { (210, false) };
    let panel = div().absolute().top_0().left(left).size_full().child(panel)
        .with_animation(("hub-drawer-slide", generation * 2 + usize::from(out)),
            Animation::new(Duration::from_millis(if reduce { 1 } else { duration })),
            move |panel, t| {
                let shift = if out { t * t } else { 1. - ease(t) };
                panel.left(left + width * if reduce { if out { 1. } else { 0. } } else { shift })
            });
    let veil = div()
        .id(("hub-veil", generation))
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .occlude()
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            if event.position.x < left {
                close_drawer(&outside, window, cx);
            }
        })
        .with_animation(("hub-veil-fade", generation * 2 + usize::from(out)),
            Animation::new(Duration::from_millis(if reduce { 1 } else { duration })),
            move |veil, t| veil.bg(gpui_kit::black().opacity(0.36 * if out { 1. - t } else { t })));
    Some(gpui_kit::deferred(gpui_kit::anchored().position(point(px(0.), px(0.)))
        .child(div().w(viewport.width).h(viewport.height).relative().child(veil).child(panel)))
        .with_priority(1)
        .into_any_element())
}

/// A short line for a service that has no description of its own.
fn endpoint_brief(label: &str) -> String {
    if label.starts_with("http://") || label.starts_with("https://") {
        let rest = label.split_once("://").map_or(label, |(_, rest)| rest);
        let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
        return format!("远程 · {host}");
    }
    if label.starts_with("Dolina JavaScript") {
        return label.to_owned();
    }
    let argv = shell_words::split(label).unwrap_or_else(|_| label.split_whitespace().map(str::to_owned).collect());
    let base = |arg: &str| Path::new(arg).file_name().map_or_else(|| arg.to_owned(), |name| name.to_string_lossy().into_owned());
    let Some(program) = argv.first() else { return String::new() };
    const LAUNCHERS: &[&str] = &["npx", "uvx", "bunx", "pnpm", "node", "python", "python3", "deno", "docker", "uv", "bun"];
    let program = base(program);
    let shown = if LAUNCHERS.contains(&program.as_str()) {
        argv.iter().skip(1).find(|arg| !arg.starts_with('-') && !matches!(arg.as_str(), "run" | "dlx" | "exec" | "-y"))
            .map_or(program.clone(), |arg| base(arg))
    } else {
        program
    };
    format!("本机命令 · {shown}")
}

#[test]
fn services_without_a_description_get_a_short_line() {
    assert_eq!(endpoint_brief("https://mcp.example.com/v1/sse?key=1"), "远程 · mcp.example.com");
    assert_eq!(endpoint_brief("'/tmp/a b/notes.sh'"), "本机命令 · notes.sh");
    assert_eq!(endpoint_brief("npx -y @modelcontextprotocol/server-github"), "本机命令 · server-github");
    assert_eq!(endpoint_brief("uvx mcp-server-fetch --flag"), "本机命令 · mcp-server-fetch");
}
