mod market_signature;
pub(crate) mod official;
mod local_archive;
#[cfg(test)]
mod archive_tests;
#[cfg(test)]
mod market_snapshot;
#[cfg(test)]
mod market_offline;
pub(crate) mod market_worker;

use std::fs;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

const MARKET_CACHE_MS: u64 = 86_400_000;
static MARKET_SYNC: Mutex<()> = Mutex::new(());
const SKILL_CHECK_MS: u64 = 86_400_000;
static SKILL_SYNC: Mutex<()> = Mutex::new(());

use super::{
    Base, Library, Market, Mcp, Plugin, PluginSource, Result, Scope, Skill, SkillSource, SkillUpdate, SkillFileChange, FileChange, Transport, canonical,
    err, read_json, valid_id, validate_server_name,
};

#[derive(Clone)]
pub(crate) struct OwnedEntry {
    pub name: String,
    pub agent: Option<&'static str>,
    pub path: PathBuf,
    /// The agents that load it from their own folders or configs.
    pub natives: Vec<&'static str>,
    pub description: String,
    pub slash_only: bool,
}

impl OwnedEntry {
    pub(crate) fn mcp(name: impl Into<String>, agent: &'static str, path: PathBuf) -> Self {
        Self { name: name.into(), agent: Some(agent), path, natives: vec![agent], description: String::new(), slash_only: false }
    }

    /// The agent already loads it itself, so Dolina does not hand it over again.
    pub(crate) fn native(&self, agent: &str) -> bool {
        self.natives.contains(&agent)
    }

    /// The key that remembers whether an agent's skill is shared with the others.
    pub(crate) fn share_key(&self) -> String {
        format!("{}:{}", self.agent.unwrap_or("agents"), self.name)
    }
}

#[derive(Default)]
pub(crate) struct Owned {
    pub mcp: Vec<OwnedEntry>,
    pub skills: Vec<OwnedEntry>,
    pub requirements: Vec<(Option<&'static str>, String)>,
}

pub(crate) fn agent_owned() -> Owned {
    // Unit tests must not pick up the skills and servers of this computer.
    // Real-agent tests run with an isolated DOLINA_DATA_DIR and still scan.
    #[cfg(test)]
    if std::env::var_os("DOLINA_DATA_DIR").is_none() {
        return Owned::default();
    }
    let paths = crate::model_config::Paths::detect();
    let mut result = Owned::default();
    let codex = paths.codex_config();
    if let Some(parsed) = fs::read_to_string(&codex)
        .ok()
        .and_then(|text| text.parse::<toml_edit::DocumentMut>().ok())
        && let Some(table) = parsed
            .get("mcp_servers")
            .and_then(toml_edit::Item::as_table_like)
    {
        result.mcp.extend(table.iter().map(|(name, _)| OwnedEntry::mcp(name, "codex", codex.clone())));
    }
    let claude = paths
        .claude_settings()
        .parent()
        .map(|dir| dir.join(".claude.json"))
        .filter(|file| file.exists())
        .unwrap_or_else(|| paths.home.join(".claude.json"));
    let gemini = std::env::var_os("GEMINI_CLI_HOME").filter(|home| !home.is_empty()).map(PathBuf::from)
        .unwrap_or_else(|| paths.home.clone()).join(".gemini/settings.json");
    for (agent, path, field) in [
        ("claude", claude, "mcpServers"),
        ("pi", paths.pi.join("mcp.json"), "mcpServers"),
        ("opencode", paths.opencode_config(), "mcp"),
        ("gemini", gemini, "mcpServers"),
    ] {
        if let Ok(Some(value)) = read_json::<Value>(&path)
            && let Some(table) = value[field].get("servers").filter(|_| agent == "opencode")
                .unwrap_or(&value[field]).as_object()
        {
            result.mcp.extend(table.keys().map(|name| OwnedEntry::mcp(name.clone(), agent, path.clone())));
        }
    }
    let gemini_home = std::env::var_os("GEMINI_CLI_HOME").filter(|home| !home.is_empty()).map(PathBuf::from)
        .unwrap_or_else(|| paths.home.clone());
    // The folders each agent reads by itself. Agent folders come before the
    // shared one, so a skill linked from both is labelled with its agent.
    for (agent, path, natives) in [
        (Some("codex"), paths.codex.join("skills"), &["codex"][..]),
        (Some("claude"), paths.claude_settings().with_file_name("skills"), &["claude", "opencode"][..]),
        (Some("gemini"), gemini_home.join(".gemini/skills"), &["gemini"][..]),
        (Some("opencode"), paths.opencode_config.join("skills"), &["opencode"][..]),
        (Some("pi"), paths.pi.join("skills"), &["pi"][..]),
        (None, paths.home.join(".agents/skills"), &["codex", "gemini", "opencode", "pi"][..]),
    ] {
        scan_skills(&mut result, agent, &path, natives);
    }
    result
}

fn scan_skills(result: &mut Owned, agent: Option<&'static str>, path: &Path, natives: &[&'static str]) {
    let mut children = directories(path).take(512).collect::<Vec<_>>();
    children.sort();
    for child in children {
        // Magpie's own router. Its skills are listed one by one.
        if child.file_name().is_some_and(|name| name == "magpie-skills") {
            continue;
        }
        let Ok(skill) = inspect_skill(&child) else { continue };
        if let Some(found) = result.skills.iter_mut().find(|entry| entry.path.canonicalize().ok() == Some(skill.dir.clone())) {
            for agent in natives {
                if !found.natives.contains(agent) {
                    found.natives.push(agent);
                }
            }
            continue;
        }
        if let Some(service) = required_mcp(&skill.description) {
            for agent in natives {
                result.requirements.push((Some(agent), service.clone()));
            }
        }
        result.skills.push(OwnedEntry {
            name: skill.name,
            agent,
            path: child,
            natives: natives.to_vec(),
            description: skill.description,
            slash_only: skill.slash_only,
        });
    }
}

/// Same skill text, so two copies are one skill.
pub(crate) fn same_skill(left: &Path, right: &Path) -> bool {
    let read = |dir: &Path| fs::read(dir.join("SKILL.md")).ok();
    left.canonicalize().ok().zip(right.canonicalize().ok()).is_some_and(|(a, b)| a == b)
        || read(left).zip(read(right)).is_some_and(|(a, b)| a == b)
}

fn take_skill(root: &Path, id: &str, share: Option<&OwnedEntry>) -> Result<()> {
    let copies = root.join("library/skills");
    let removed = Library::update(root, |state| {
        let index = state.skills.iter().position(|item| item.id == id && item.owner.is_none())
            .ok_or("技能已变化，请重新打开设置")?;
        let skill = state.skills.remove(index);
        if let Some(entry) = share {
            state.agent_skills.insert(entry.share_key(), super::AgentShare { off: false, agents: skill.agents.clone() });
        }
        Ok(skill)
    })?;
    if removed.dir.starts_with(&copies) {
        let _ = fs::remove_dir_all(&removed.dir);
    }
    Ok(())
}

/// Removes a skill from Dolina. A copy Dolina made is deleted, the user's own folder is kept.
pub(crate) fn remove_skill(root: &Path, id: &str) -> Result<()> {
    take_skill(root, id, None)
}

/// Every agent uses the agent's own copy. Dolina's copy goes and the agent's is shared.
pub(crate) fn adopt_skill(root: &Path, id: &str, entry: &OwnedEntry) -> Result<()> {
    take_skill(root, id, Some(entry))
}

/// A dependency hint only. A skill name alone does not establish a
/// dependency, and a description never grants access to a server.
pub(super) fn required_mcp(description: &str) -> Option<String> {
    let text = description.to_ascii_lowercase();
    let server = if let Some((_, rest)) = text.split_once("requires a configured ") {
        rest.split_once(" mcp server")?.0
    } else {
        text.split_once("requires mcp:")?.1.split_whitespace().next()?.trim_end_matches('.')
    };
    valid_id(server).then(|| server.replace('_', "-"))
}

#[test]
fn only_explicit_service_requirements_are_hints() {
    assert_eq!(required_mcp("Requires a configured QueryCraft MCP server.").as_deref(), Some("querycraft"));
    assert_eq!(required_mcp("Requires MCP: dev_ops.").as_deref(), Some("dev-ops"));
    assert_eq!(required_mcp("Support QueryCraft and other MCP servers"), None);
    assert_eq!(required_mcp("Requires MCP: https://example.org"), None);
}

fn directories(path: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
}

fn text_field(content: &str, name: &str) -> Option<String> {
    if let Ok(serde_yaml_ng::Value::Mapping(map)) = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(content) {
        if let Some(value) = map.get(name) {
            return match value {
                serde_yaml_ng::Value::String(text) => Some(text.trim().to_owned()),
                serde_yaml_ng::Value::Bool(flag) => Some(flag.to_string()),
                serde_yaml_ng::Value::Number(number) => Some(number.to_string()),
                _ => None,
            };
        }
        return None;
    }
    // Hand-written front matter is often not valid YAML (an unquoted colon in a
    // description), so read it line by line, following block scalars.
    let lines = content.lines().collect::<Vec<_>>();
    let at = lines.iter().position(|line| line.split_once(':').is_some_and(|(key, _)| key == name))?;
    let value = lines[at].split_once(':').map(|(_, value)| value.trim())?;
    let Some(style) = value.chars().next().filter(|c| matches!(c, '>' | '|'))
        .filter(|_| value.len() <= 2 && value.chars().skip(1).all(|c| matches!(c, '-' | '+')))
    else {
        return Some(value.trim_matches(['"', '\'']).to_owned());
    };
    let body = lines[at + 1..].iter()
        .take_while(|line| line.trim().is_empty() || line.starts_with([' ', '\t']))
        .map(|line| line.trim())
        .collect::<Vec<_>>();
    let joined = if style == '|' {
        body.join("\n")
    } else {
        body.split(|line| line.is_empty()).map(|para| para.join(" ")).collect::<Vec<_>>().join("\n")
    };
    Some(joined.trim().to_owned())
}

#[test]
fn skill_front_matter_reads_folded_and_loose_descriptions() {
    let folded = "name: cli\ndescription: >-\n  Use the cli for apps.\n  Build and run.\nother: x";
    assert_eq!(text_field(folded, "description").as_deref(), Some("Use the cli for apps. Build and run."));
    let literal = "name: cli\ndescription: |\n  one\n  two";
    assert_eq!(text_field(literal, "description").as_deref(), Some("one\ntwo"));
    let loose = "name: cli\ndescription: Use when: the user asks: anything\ndisable-model-invocation: true";
    assert_eq!(text_field(loose, "description").as_deref(), Some("Use when: the user asks: anything"));
    assert_eq!(text_field(loose, "disable-model-invocation").as_deref(), Some("true"));
    let loose_folded = "name: cli\ndescription: >\n  Use when: asked.\n  Then go.\nx: 1: 2";
    assert_eq!(text_field(loose_folded, "description").as_deref(), Some("Use when: asked. Then go."));
    assert_eq!(text_field("name: \"quoted\"", "name").as_deref(), Some("quoted"));
    assert_eq!(text_field("name: a", "description"), None);
}

pub(crate) fn inspect_skill(path: &Path) -> Result<Skill> {
    let dir = path.canonicalize().map_err(err)?;
    let source = dir.join("SKILL.md");
    if !source.is_file() || source.metadata().map_err(err)?.len() > 128 * 1024 {
        return Err("未找到有效的 SKILL.md（最大 128 KB）".into());
    }
    let text = fs::read_to_string(source).map_err(err)?;
    let front = text
        .strip_prefix("---\r\n")
        .or_else(|| text.strip_prefix("---\n"))
        .and_then(|text| text.split_once("\n---").map(|(header, _)| header))
        .ok_or("SKILL.md 缺少 frontmatter")?;
    let name = text_field(front, "name")
        .filter(|name| valid_id(name))
        .ok_or("SKILL.md 缺少有效的 name")?;
    let description = text_field(front, "description")
        .filter(|line| !line.is_empty())
        .ok_or("SKILL.md 缺少 description")?;
    Ok(Skill {
        id: name.clone(),
        name,
        description,
        dir,
        slash_only: text_field(front, "disable-model-invocation").as_deref() == Some("true"),
        owner: None,
        scope: Scope::All,
        on: true,
        source: None,
        agents: None,
    })
}

pub(crate) fn add_skill(root: &Path, path: &Path, copy: bool, scope: Scope) -> Result<()> {
    add_skill_for(root, path, copy, scope, None)
}

/// Adds the skill at `path` for only `agents`, or for every agent when none.
pub(crate) fn add_skill_for(
    root: &Path,
    path: &Path,
    copy: bool,
    scope: Scope,
    agents: Option<std::collections::BTreeSet<String>>,
) -> Result<()> {
    let mut skill = inspect_skill(path)?;
    skill.scope = scope;
    skill.agents = agents;
    store_skill(root, skill, copy)
}

fn store_skill(root: &Path, mut skill: Skill, copy: bool) -> Result<()> {
    Library::update(root, |state| {
        if state.skills.iter().any(|item| item.id == skill.id) {
            return Err("该技能已存在".into());
        }
        if copy {
            let skills = root.join("library/skills");
            fs::create_dir_all(&skills).map_err(err)?;
            let temp = tempfile::Builder::new()
                .prefix(&format!("{}-", skill.id))
                .tempdir_in(skills)
                .map_err(err)?;
            copy_tree(&skill.dir, temp.path())?;
            skill.dir = temp.keep();
        }
        state.skills.push(skill);
        Ok(())
    })
}

pub(crate) fn copy_tree(source: &Path, dest: &Path) -> Result<()> {
    const MAX_BYTES: u64 = 100 * 1024 * 1024;
    fn visit(
        source: &Path,
        dest: &Path,
        depth: usize,
        bytes: &mut u64,
        count: &mut usize,
    ) -> Result<()> {
        if depth > 16 {
            return Err("目录层级超过 16 层".into());
        }
        fs::create_dir_all(dest).map_err(err)?;
        for entry in fs::read_dir(source).map_err(err)? {
            let entry = entry.map_err(err)?;
            if entry.file_name() == ".git" {
                continue;
            }
            *count += 1;
            if *count > 5000 {
                return Err("扩展文件超过 5000 个".into());
            }
            let kind = entry.file_type().map_err(err)?;
            let out = dest.join(entry.file_name());
            if kind.is_dir() {
                visit(&entry.path(), &out, depth + 1, bytes, count)?;
            } else if kind.is_file() {
                *bytes = bytes.saturating_add(entry.metadata().map_err(err)?.len());
                if *bytes > MAX_BYTES {
                    return Err("扩展目录超过 100 MB".into());
                }
                fs::copy(entry.path(), out).map_err(err)?;
            } else {
                return Err(format!(
                    "扩展不能包含符号链接或特殊文件：{}",
                    entry.path().display()
                ));
            }
        }
        Ok(())
    }
    visit(source, dest, 0, &mut 0, &mut 0)
}

// Only constructed from a verified package or an exact, retained snapshot.
// A market name in the saved library alone is not evidence of trust.
#[derive(Clone)]
enum Distribution {
    Ordinary,
    SignedMarket,
    Rollback(String),
}

// Cloning shares the staged files. The review dialog keeps its copy on screen
// while the install works on another, and a failed install can be retried.
#[derive(Clone)]
pub(crate) struct PluginDraft {
    distribution: Distribution,
    pub plugin: Plugin,
    /// Verified preview only. The installed receipt is bound to the copied snapshot.
    pub(crate) desktop: Option<String>,
    pub skills: Vec<Skill>,
    pub mcp: Vec<Mcp>,
    pub knowledge: Vec<Base>,
    pub knowledge_urls: std::collections::BTreeMap<String, String>,
    pub ignored: Vec<String>,
    staged: std::sync::Arc<tempfile::TempDir>,
    pub worker_review: Option<WorkerReview>,
}

impl PluginDraft {
    fn reviewed_source(&self) -> bool {
        match &self.plugin.source {
            Some(PluginSource::Direct { location }) => Path::new(location).is_absolute(),
            Some(PluginSource::Market { .. }) => self.desktop.is_some()
                && !matches!(self.distribution, Distribution::Ordinary),
            None => false,
        }
    }

    fn check_market_upgrade(&self, installed: &Plugin) -> Result<()> {
        match &self.distribution {
            Distribution::Ordinary => return Ok(()),
            Distribution::Rollback(receipt) => {
                return (installed.desktop.as_ref() == Some(receipt))
                    .then_some(()).ok_or_else(|| "回退前安装状态已改变，请重新核对".into());
            }
            Distribution::SignedMarket => {}
        }
        let version = |s: &str| semver::Version::parse(s).map_err(|_| "市场包版本号无效");
        if installed.desktop.is_none()
            || version(&self.plugin.version)?.cmp_precedence(&version(&installed.version)?).is_le()
        {
            return Err("市场更新需要同一原生插件的更高版本，回退请使用已保存的上一版".into());
        }
        Ok(())
    }

    pub(super) fn needs_service_review(&self) -> bool {
        self.desktop.is_some() || self.plugin.declarations.needs_service_review()
    }

    fn bind_desktop(&mut self, destination: &Path) -> Result<()> {
        let receipt = crate::plugins::desktop::verify(destination)?;
        if receipt != self.desktop {
            return Err("原生扩展在审核后发生变化，未安装".into());
        }
        self.plugin.desktop = receipt;
        Ok(())
    }
}

#[derive(Clone, Default)]
pub(crate) struct WorkerConsent {
    pub desktop: bool,
    pub checked: std::collections::BTreeSet<dolina_plugin_api::Capability>,
    pub observe: bool,
    pub sidebar: std::collections::BTreeSet<String>,
}

#[derive(Clone)]
pub(crate) struct WorkerReview {
    pub previous: Option<Plugin>,
    pub required: std::collections::BTreeSet<dolina_plugin_api::Capability>,
}

type ViewGrants = std::collections::BTreeMap<String, dolina_plugin_api::ui::View>;

fn reviewed_views_with_status(
    previous: Option<&crate::plugins::review::Review>,
    next: &[dolina_plugin_api::ui::View],
    status: &[dolina_plugin_api::ui::StatusItem],
    blocks: &[dolina_plugin_api::blocks::Block],
    selected: &std::collections::BTreeSet<String>,
) -> Result<ViewGrants> {
    let unchanged = |view: &dolina_plugin_api::ui::View| {
        previous.is_some_and(|old| view_change_label(Some(old), view, status, blocks).is_none())
    };
    if selected.iter().any(|id| !next.iter().any(|view| &view.id == id && !unchanged(view))) {
        return Err("侧栏入口未在本次审核中声明或发生变更".into());
    }
    Ok(next.iter().filter(|view| {
        if unchanged(view) {
            previous.and_then(|old| old.approved_views.get(&view.id)) == Some(*view)
        } else {
            selected.contains(&view.id)
        }
    }).map(|view| (view.id.clone(), view.clone())).collect())
}

#[cfg(test)]
fn reviewed_views(
    previous: Option<&crate::plugins::review::Review>,
    next: &[dolina_plugin_api::ui::View],
    selected: &std::collections::BTreeSet<String>,
) -> Result<ViewGrants> {
    reviewed_views_with_status(previous, next, &[], &[], selected)
}

pub(crate) fn prepare_worker_review(root: &Path, draft: &mut PluginDraft) -> Result<()> {
    let Some(review) = draft.plugin.review() else { return Ok(()); };
    if !draft.reviewed_source() {
        return Err("可信 Worker 目前只接受从本地文件夹安装".into());
    }
    let previous = Library::load(root)?.plugins.into_iter().find(|item| item.id == draft.plugin.id);
    if let Some(old) = &previous {
        if old.review().is_none() { return Err("不能用可信 Worker 覆盖其他类型的同 ID 插件".into()); }
        let same_path = matches!((&old.source, &draft.plugin.source),
            (Some(PluginSource::Direct { location: a }), Some(PluginSource::Direct { location: b })) if a == b);
        // A second download may have a versioned filename. A reviewed, signed
        // package is tied to its publisher and id even when it moves. Keep
        // path pinning for ordinary Workers and for changes of trust model.
        if old.desktop.is_some() && draft.desktop.is_some() {
            crate::plugins::desktop::verify_predecessor(old)?;
        } else if draft.plugin.native_tasks.is_some() != old.native_tasks.is_some()
            || (old.native_tasks.is_some() && draft.desktop.is_some() != old.desktop.is_some()) {
            return Err("纯原生任务来源只能与同一发行方的签名包互相更新".into());
        } else if !same_path {
            return Err("更新必须来自原本安装的文件夹".into());
        }
    }
    let required = match previous.as_ref().and_then(|item| item.review()) {
        Some(old) => review.manifest.capabilities.difference(&old.manifest.capabilities).copied().collect(),
        None => review.manifest.capabilities.clone(),
    };
    draft.worker_review = Some(WorkerReview { previous, required });
    Ok(())
}

pub(crate) fn view_change_label(old: Option<&crate::plugins::review::Review>, view: &dolina_plugin_api::ui::View, status: &[dolina_plugin_api::ui::StatusItem], blocks: &[dolina_plugin_api::blocks::Block]) -> Option<&'static str> {
    let same_status = |old: &crate::plugins::review::Review| {
        old.manifest.contributes.status_bar_items.iter().filter(|item| item.view == view.id)
            .eq(status.iter().filter(|item| item.view == view.id))
    };
    let old = old?;
    let same_blocks = old.manifest.contributes.message_blocks.iter().filter(|block| block.view == view.id)
        .eq(blocks.iter().filter(|block| block.view == view.id));
    let previous = old.manifest.contributes.views.iter().find(|previous| previous.id == view.id);
    Some(match previous {
        Some(previous) if previous == view && same_status(old) && same_blocks => return None,
        Some(_) => "有变化",
        None => "新增",
    })
}

pub(crate) fn read_plugin(source: &Path) -> Result<PluginDraft> {
    let staged = std::sync::Arc::new(tempfile::tempdir().map_err(err)?);
    if source.is_dir() {
        copy_tree(source, staged.path())?;
    } else {
        local_archive::extract(source, staged.path())?;
    }
    let dir = staged.path().canonicalize().map_err(err)?;
    let desktop = crate::plugins::desktop::verify(&dir)?;
    if let Some(review) = crate::plugins::review::inspect(&dir, desktop.is_some())? {
        let manifest = &review.manifest;
        let (id, name, description, version) = (manifest.id.clone(), manifest.name.clone(), manifest.description.clone(), manifest.version.clone());
        let (worker, native_tasks) = if manifest.execution == "native" {
            (None, Some(review))
        } else {
            (Some(review), None)
        };
        return Ok(PluginDraft {
            distribution: Distribution::Ordinary,
            desktop,
            plugin: Plugin {
                desktop: None,
                id, name, description, version, dir, scope: Default::default(), on: true, source: None, sha: None,
                declarations: Default::default(), claude_commands: vec![], claude: Default::default(), worker, native_tasks,
            },
            skills: vec![], mcp: vec![], knowledge: vec![], knowledge_urls: Default::default(), ignored: vec![], staged, worker_review: None,
        });
    }
    let declared = crate::plugins::manifest::Manifest::load(&dir)?;
    if desktop.is_some() && declared.is_none() {
        return Err("原生扩展必须提供 Dolina 插件清单".into());
    }
    let manifest = [".claude-plugin/plugin.json", ".codex-plugin/plugin.json"]
        .into_iter()
        .find(|file| dir.join(file).is_file());
    if manifest.is_none() && declared.is_none() {
        let manifest = dir.join("package.json");
        if !manifest.is_file() {
            return Err("没有找到 Dolina、Claude、Codex 或受支持的 Magpie 工具插件清单".into());
        }
        let runtime = super::plugin_runtime::Package::load(&manifest)?
            .ok_or("未找到受支持的 Magpie 运行时")?;
        let id = super::plugin_runtime::MAGPIE_CALC_ID.to_owned();
        let mcp = vec![runtime_service(&id, manifest, &runtime)?];
        return Ok(PluginDraft {
            distribution: Distribution::Ordinary,
            desktop: None,
            plugin: Plugin {
                desktop: None,
                id,
                name: "Magpie Calc".into(),
                description: "Magpie 社区原版工具：精确运算和单位转换".into(),
                version: "0.1.0".into(),
                dir,
                scope: Default::default(),
                on: true,
                source: None,
                sha: None,
                declarations: Default::default(),
                claude_commands: vec![], claude: Default::default(),
                worker: None, native_tasks: None,
            },
            skills: vec![],
            mcp,
            knowledge: vec![],
            knowledge_urls: Default::default(),
            ignored: vec!["date：此运行时未提供 Intl 时区支持".into()],
            staged,
            worker_review: None,
        });
    }
    let metadata = match manifest {
        Some(path) => read_json::<Value>(&dir.join(path))?.ok_or("找不到插件清单")?,
        None => Value::Null,
    };
    let legacy_id = || metadata["name"]
        .as_str()
        .filter(|name| valid_id(name))
        .map(str::to_owned)
        .ok_or("插件名称不合法");
    let id = declared.as_ref().map(|manifest| Ok(manifest.id.clone())).unwrap_or_else(legacy_id)?;
    let prefix = id.replace('.', "-");
    let mut plugin = Plugin {
        desktop: None,
        id: id.clone(),
        name: declared.as_ref().map_or_else(
            || metadata["interface"]["displayName"].as_str().unwrap_or(&id).to_owned(),
            |manifest| manifest.name.clone(),
        ),
        description: declared.as_ref().map_or_else(
            || metadata["description"].as_str().unwrap_or_default().to_owned(),
            |manifest| manifest.description.clone(),
        ),
        version: declared.as_ref().map_or_else(
            || metadata["version"].as_str().unwrap_or("未标注版本").to_owned(),
            |manifest| manifest.version.clone(),
        ),
        dir: dir.clone(),
        scope: Default::default(),
        on: true,
        source: None,
        sha: None,
        declarations: declared.as_ref().map_or_else(Default::default, |manifest| manifest.declarations.clone()),
        claude_commands: vec![], claude: Default::default(),
        worker: None, native_tasks: None,
    };
    let skills_path = metadata["skills"]
        .as_str()
        .map_or_else(|| dir.join("skills"), |value| dir.join(value));
    let mut ignored = Vec::new();
    let mut skills = Vec::new();
    if let Some(paths) = declared.as_ref().and_then(|manifest| manifest.skills.as_ref()) {
        for path in paths {
            let location = declared_directory(&dir, path)?;
            let mut skill = inspect_skill(&location).map_err(|error| format!("{path}：{error}"))?;
            skill.id = format!("{prefix}-{}", skill.id);
            if !valid_id(&skill.id) || skills.iter().any(|other: &Skill| other.id == skill.id) {
                return Err(format!("技能 ID 太长或重复：{}", skill.id));
            }
            skill.owner = Some(id.clone());
            skills.push(skill);
        }
    } else if let Some(path) = within(&dir, &skills_path) {
        for folder in directories(&path) {
            match inspect_skill(&folder) {
                Ok(mut skill) => {
                    skill.id = format!("{prefix}-{}", skill.id);
                    if !valid_id(&skill.id) {
                        ignored.push(format!("技能名称过长：{}", skill.name));
                        continue;
                    }
                    skill.owner = Some(id.clone());
                    skills.push(skill);
                }
                Err(error) => ignored.push(format!("{}：{error}", folder.display())),
            }
        }
    }
    for task in plugin.declarations.slash_commands.iter().filter_map(|command| command.session.as_ref()) {
        if !skills.iter().any(|skill| skill.name == task.skill && !skill.slash_only) {
            return Err(format!("未找到插件会话声明的自动加载技能 {}", task.skill));
        }
    }
    let mut mcp = Vec::new();
    if let Some(path) = manifest
        && metadata.pointer("/dolina/runtime").is_some()
        && let manifest_path = dir.join(path)
        && let Some(runtime) = super::plugin_runtime::Package::load(&manifest_path)? {
        let mut service = runtime_service(&prefix, manifest_path, &runtime)?;
        service.owner = Some(id.clone());
        mcp.push(service);
    }
    let service = |name: String, transport| Mcp {
        name, transport, owner: Some(id.clone()), scope: Scope::All, on: true, allowed: None,
        options: Default::default(), oauth_client: None, secret_name: None, ask_writes: false, blocked: Default::default(), per_session: false,
        idle_minutes: super::default_mcp_idle(),
    };
    if let Some(servers) = declared.as_ref().and_then(|manifest| manifest.mcp.as_ref()) {
        mcp.extend(servers.iter().map(|(name, transport)| service(name.clone(), transport.clone())));
    } else if let Some(config) = read_json::<Value>(&dir.join(".mcp.json"))? {
        let table = config.get("mcpServers").unwrap_or(&config);
        if let Some(table) = table.as_object() {
            for (name, entry) in table {
                if validate_server_name(name).is_err() {
                    ignored.push(format!("无效 MCP 名称：{name}"));
                    continue;
                }
                match mcp_transport(entry) {
                    Ok(transport) => mcp.push(service(name.clone(), transport)),
                    Err(error) => ignored.push(format!("{name}：{error}")),
                }
            }
        }
    }
    if manifest == Some(".claude-plugin/plugin.json") && declared.is_none() {
        plugin.claude_commands = super::claude_commands::inspect(&dir, &metadata, &mut ignored);
        plugin.claude = super::claude_plugin::inspect(&dir, &metadata, &mut ignored);
    } else if dir.join("commands").exists() {
        ignored.push("不加载 commands".into());
    }
    for name in ["agents", "hooks", ".app.json"] {
        if dir.join(name).exists() && (name == ".app.json" || manifest != Some(".claude-plugin/plugin.json") || declared.is_some()) {
            ignored.push(format!("不加载 {name}"));
        }
    }
    let mut knowledge_urls = std::collections::BTreeMap::new();
    let knowledge = if let Some(bases) = declared.as_ref().and_then(|manifest| manifest.knowledge.as_ref()) {
        let mut entries = Vec::<Base>::new();
        for base in bases {
            let key = format!("{prefix}-{}", base.id);
            let name = base.name.trim();
            if key.len() > 38 || !valid_id(&key) || name.is_empty()
                || entries.iter().any(|entry| entry.id == key || entry.name == name)
            {
                return Err(format!("知识库 ID 太长或名称无效、重复：{}", base.id));
            }
            let source = match (&base.path, &base.url) {
                (Some(path), None) => declared_directory(&dir, path)?,
                (None, Some(url)) => {
                    let url = super::sources::web_url(url)?;
                    knowledge_urls.insert(key.clone(), url.into());
                    dir.clone() // Installed outside the immutable package snapshot.
                }
                _ => return Err(format!("知识库 {} 必须填写 path 或 url 其中一项", base.id)),
            };
            entries.push(Base {
                id: key, name: name.into(), dir: source,
                owner: Some(id.clone()), scope: Scope::All, on: true,
            });
        }
        entries
    } else if dir.join("knowledge").is_dir() && valid_id(&format!("{prefix}-knowledge")) {
        vec![Base {
            id: format!("{prefix}-knowledge"),
            name: plugin.name.clone(),
            dir: dir.join("knowledge"),
            owner: Some(id),
            scope: Scope::All,
            on: true,
        }]
    } else {
        vec![]
    };
    if declared.is_some() && skills.is_empty() && mcp.is_empty() && knowledge.is_empty()
        && plugin.declarations.is_empty() {
        return Err("插件未提供可安装的贡献".into());
    }
    for (index, server) in mcp.iter().enumerate() {
        if mcp[..index].iter().any(|other| super::same_server(&other.name, &server.name)) {
            return Err("插件内含有互相冲突的 MCP 名称".into());
        }
    }
    Ok(PluginDraft {
        distribution: Distribution::Ordinary,
        plugin,
        desktop,
        skills,
        mcp,
        knowledge,
        knowledge_urls,
        ignored,
        staged,
        worker_review: None,
    })
}

fn declared_directory(root: &Path, value: &str) -> Result<PathBuf> {
    if value.trim().is_empty() {
        return Err("插件目录路径不能为空".into());
    }
    let directory = relative_repo_path(root, value)?;
    directory.is_dir().then_some(directory).ok_or_else(|| format!("插件目录不存在：{value}"))
}

fn runtime_service(id: &str, manifest: PathBuf, runtime: &super::plugin_runtime::Package) -> Result<Mcp> {
    let name = format!("pg-{id}");
    validate_server_name(&name).map_err(|_| "插件名太长，无法生成 pg- 开头的运行时服务名")?;
    Ok(Mcp {
        name,
        transport: Transport::Plugin { manifest, sha256: runtime.digest(), entry: runtime.entry().into() },
        owner: Some(id.into()), scope: Scope::All, on: true, allowed: Some(runtime.tool_names()),
        options: Default::default(), oauth_client: None, secret_name: None, ask_writes: false, blocked: Default::default(),
        per_session: false, idle_minutes: super::default_mcp_idle(),
    })
}

pub(super) fn mcp_transport(entry: &Value) -> Result<Transport> {
    if ["headers", "env", "oauth", "cwd"].iter().any(|key| {
        entry.get(*key).is_some_and(|value| {
            !value.is_null() && !value.as_object().is_some_and(|map| map.is_empty())
        })
    }) {
        return Err("需要单独配置授权或运行目录，不能随插件注入".into());
    }
    if let Some(url) = entry["url"]
        .as_str()
        .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
    {
        return Transport::parse(url);
    }
    let command = entry["command"]
        .as_str()
        .filter(|name| !name.trim().is_empty())
        .ok_or("缺少命令或 HTTP 地址")?;
    let mut argv = vec![command.to_owned()];
    if let Some(args) = entry["args"].as_array() {
        for arg in args {
            argv.push(arg.as_str().ok_or("命令参数必须是字符串")?.to_owned());
        }
    }
    if argv
        .iter()
        .any(|part| part.contains("${") || part.contains('\0'))
    {
        return Err("命令需要未配置的变量".into());
    }
    Ok(Transport::Stdio { argv })
}

pub(crate) fn install_plugin(root: &Path, draft: PluginDraft) -> Result<()> {
    install_reviewed_plugin(root, draft, false)
}

pub(super) fn install_reviewed_plugin(root: &Path, mut draft: PluginDraft, desktop_consent: bool) -> Result<()> {
    crate::plugins::native::check_install(&draft.plugin.id)?;
    if draft.plugin.native_tasks.is_some() { return Err("请先确认原生扩展权限".into()); }
    if draft.plugin.worker.is_some() { return Err("先确认可信 Worker 的权限".into()); }
    if draft.desktop.is_some() && (!desktop_consent
        || !draft.reviewed_source()) {
        return Err("请从本地插件包安装并确认原生扩展权限".into());
    }
    // Outside the library lock: failed runtime preparation never replaces a live snapshot.
    let _runtime = crate::plugins::node_runtime::prepare(root, &draft.plugin)?;
    let destination = Library::update(root, |state| {
        if state.plugins.iter().any(|item| item.id == draft.plugin.id && item.review().is_some()) {
            return Err("不能覆盖同 ID 的可信 Worker".into());
        }
        for slash in &draft.plugin.declarations.slash_commands {
            if state.plugins.iter().any(|plugin| plugin.id != draft.plugin.id
                && plugin.declarations.slash_commands.iter().any(|command| command.name == slash.name))
            {
                return Err(format!("斜杠命令 /{} 已由另一个插件提供", slash.name));
            }
        }
        for agent in &draft.plugin.declarations.agents {
            if state.plugins.iter().any(|plugin| plugin.id != draft.plugin.id
                && plugin.declarations.agents.iter().any(|other| other.id == agent.id))
            {
                return Err(format!("Agent {} 已由另一个插件提供", agent.id));
            }
        }
        let owner = Some(draft.plugin.id.as_str());
        if draft.skills.iter().any(|item| {
            state
                .skills
                .iter()
                .any(|existing| item.id == existing.id && existing.owner.as_deref() != owner)
        }) || draft.knowledge.iter().any(|item| {
            state
                .knowledge
                .iter()
                .any(|existing| item.id == existing.id && existing.owner.as_deref() != owner)
        }) || draft.mcp.iter().any(|item| {
            state.mcp.iter().any(|existing| {
                super::same_server(&item.name, &existing.name) && existing.owner.as_deref() != owner
            })
        }) {
            return Err("插件包含与现有扩展冲突的名称".into());
        }
        for (index, service) in draft.mcp.iter().enumerate() {
            if draft.mcp[..index]
                .iter()
                .any(|other| super::same_server(&other.name, &service.name))
            {
                return Err("插件内含有互相冲突的 MCP 名称".into());
            }
        }
        if let Some(previous) = state
            .plugins
            .iter()
            .find(|plugin| plugin.id == draft.plugin.id)
        {
            draft.check_market_upgrade(previous)?;
            if previous.desktop.is_some() && draft.desktop.is_none() {
                return Err("已签名的原生扩展不能由未签名包覆盖".into());
            }
            draft.plugin.on = previous.on;
            draft.plugin.scope = previous.scope.clone();
            draft.plugin.claude.hooks_on = previous.claude.hooks_on && !draft.plugin.claude.hooks.is_empty()
                && !super::claude_plugin::hooks_changed(previous, &draft.plugin);
            state
                .plugin_previous
                .insert(previous.id.clone(), previous.clone());
        }
        let folder = root.join("plugins").join(&draft.plugin.id);
        fs::create_dir_all(&folder).map_err(err)?;
        let dest = tempfile::Builder::new()
            .prefix("release-")
            .tempdir_in(folder)
            .map_err(err)?;
        copy_tree(draft.staged.path(), dest.path())?;
        draft.bind_desktop(dest.path())?;
        let old = draft.plugin.dir.clone();
        let new = dest.path().to_path_buf();
        draft.plugin.dir = new.clone();
        for skill in &mut draft.skills {
            skill.dir = new.join(skill.dir.strip_prefix(&old).map_err(err)?);
            if let Some(previous) = state
                .skills
                .iter()
                .find(|item| item.id == skill.id && item.owner == skill.owner)
            {
                skill.on = previous.on;
                skill.scope = previous.scope.clone();
            }
        }
        for server in &mut draft.mcp {
            if let Transport::Stdio { argv } = &mut server.transport {
                for arg in argv {
                    if let Some(relative) = crate::plugins::manifest::package_arg(arg, &old)? {
                        *arg = new.join(relative).to_str().ok_or("插件路径不是 UTF-8")?.to_owned();
                    }
                }
            }
            if let Transport::Plugin { manifest, .. } = &mut server.transport {
                *manifest = new.join(manifest.strip_prefix(&old).map_err(err)?);
            }
            // The installation review lists the declared tools by approval category.
            // Enable requests for those tools. Execution still goes through the broker.
            let reviewed_tools = draft.plugin.declarations.tool_names(&server.name);
            let reviewed = !reviewed_tools.is_empty();
            if reviewed {
                server.ask_writes = reviewed_tools.iter().any(|tool| draft.plugin.declarations.tool(&server.name, tool)
                    .and_then(|spec| spec.category) != Some(crate::plugins::declarative::ToolCategory::Read));
                server.allowed = Some(reviewed_tools);
            }
            if let Some(previous) = state
                .mcp
                .iter()
                .find(|item| item.name == server.name && item.owner == server.owner)
            {
                server.on = previous.on;
                server.scope = previous.scope.clone();
                if reviewed {
                    // A new snapshot changes the absolute executable path. Keep the
                    // user's restrictions while requiring fresh category approvals.
                    server.ask_writes &= previous.ask_writes;
                    if let (Some(tools), Some(allowed)) = (&mut server.allowed, &previous.allowed) {
                        let used_manifest_list = state.plugins.iter()
                            .find(|plugin| Some(&plugin.id) == previous.owner.as_ref())
                            .is_some_and(|plugin| plugin.declarations.tool_names(&previous.name).iter().eq(allowed.iter()));
                        if !used_manifest_list {
                            tools.retain(|tool| allowed.contains(tool));
                        }
                    }
                    server.blocked = previous.blocked.clone();
                } else if previous.transport == server.transport {
                    server.ask_writes = previous.ask_writes;
                    server.allowed = previous.allowed.clone();
                    server.blocked = previous.blocked.clone();
                }
            }
        }
        for base in &mut draft.knowledge {
            base.dir = new.join(base.dir.strip_prefix(&old).map_err(err)?);
            if let Some(previous) = state
                .knowledge
                .iter()
                .find(|entry| entry.owner == base.owner && entry.name == base.name)
            {
                base.on = previous.on;
                base.scope = previous.scope.clone();
            }
            let revision = new
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or("无效插件快照")?;
            let url = draft.knowledge_urls.remove(&base.id);
            base.id = format!(
                "{}-{revision}",
                base.id.chars().take(38).collect::<String>()
            );
            if let Some(url) = url {
                base.dir = root.join("kb/web").join(&base.id);
                let url = super::sources::capture_web(&url, &base.dir)?;
                state.knowledge_urls.insert(base.id.clone(), url);
            }
            super::knowledge::index(root, base, state.embedding.enabled())?;
        }
        let owner = Some(draft.plugin.id.as_str());
        state.skills.retain(|item| item.owner.as_deref() != owner);
        state.mcp.retain(|item| item.owner.as_deref() != owner);
        state
            .knowledge
            .retain(|item| item.owner.as_deref() != owner);
        state.plugins.retain(|item| item.id != draft.plugin.id);
        if let Some(stored) = state.plugin_settings.get_mut(&draft.plugin.id) {
            let valid = draft.plugin.declarations.values(Some(stored));
            stored.retain(|key, value| valid.get(key) == Some(value));
        }
        state.plugins.push(draft.plugin);
        state.skills.extend(draft.skills);
        state.mcp.extend(draft.mcp);
        state.knowledge.extend(draft.knowledge);
        Ok(dest)
    })?;
    let _ = destination.keep();
    Ok(())
}

pub(crate) fn install_reviewed_worker(root: &Path, draft: PluginDraft, consent: WorkerConsent) -> Result<()> {
    if !draft.reviewed_source()
        || draft.plugin.review().is_some_and(|r| r.market.is_some())
    {
        return Err("本地 Worker 审核不能用于市场安装".into());
    }
    commit_worker(root, draft, consent, None)
}

fn commit_worker(root: &Path, mut draft: PluginDraft, consent: WorkerConsent,
                 market: Option<market_worker::Checked>) -> Result<()> {
    crate::plugins::native::check_install(&draft.plugin.id)?;
    if draft.desktop.is_some() && (!consent.desktop || market.is_some()) {
        return Err("请从本地插件包安装并确认原生扩展权限".into());
    }
    let review = draft.worker_review.take().ok_or("没有读取可信 Worker 的审核清单")?;
    let worker = draft.plugin.review_mut().ok_or("不是可信 Worker")?;
    if consent.checked != review.required {
        return Err("请逐项确认所需权限".into());
    }
    if consent.observe && worker.manifest.contributes.hooks.is_empty() {
        return Err("这个插件未声明发送前钩子".into());
    }
    worker.observe = consent.observe;
    let rollback = market.as_ref().is_some_and(|change| change.rollback());
    worker.approved_views = reviewed_views_with_status(
        review.previous.as_ref().filter(|_| !rollback).and_then(|plugin| plugin.review()),
        &worker.manifest.contributes.views,
        &worker.manifest.contributes.status_bar_items,
        &worker.manifest.contributes.message_blocks,
        &consent.sidebar,
    )?;
    let digest = worker.digest.clone();
    let _runtime = crate::plugins::node_runtime::prepare(root, &draft.plugin)?;
    let destination = Library::update(root, |state| {
        if let Some(change) = &market {
            change.validate(root, state, &draft.plugin)?;
        }
        let previous = state.plugins.iter().find(|item| item.id == draft.plugin.id);
        if previous.map(|item| &item.dir) != review.previous.as_ref().map(|item| &item.dir) {
            return Err("安装状态已改变，请重新核对插件权限".into());
        }
        if let (Some(current), Some(reviewed)) = (previous, review.previous.as_ref())
            && (current.scope != reviewed.scope || current.review().map(|worker| (&worker.approved_views, &worker.view_epochs))
                != reviewed.review().map(|worker| (&worker.approved_views, &worker.view_epochs)))
        {
            return Err("插件生效范围或页面权限已改变，请重新核对".into());
        }
        if let Some(previous) = previous {
            draft.check_market_upgrade(previous)?;
            if previous.desktop.is_some() && draft.desktop.is_none() {
                return Err("已签名的原生扩展不能由未签名包覆盖".into());
            }
            draft.plugin.scope = previous.scope.clone();
            draft.plugin.on = previous.on;
        }
        let folder = root.join("plugins").join(&draft.plugin.id);
        fs::create_dir_all(&folder).map_err(err)?;
        let dest = tempfile::Builder::new().prefix("release-").tempdir_in(folder).map_err(err)?;
        copy_tree(draft.staged.path(), dest.path())?;
        draft.bind_desktop(dest.path())?;
        if crate::plugins::review::fingerprint(dest.path())? != digest {
            return Err("插件文件在审核后发生变化，未安装".into());
        }
        let new_identity = dest.path().file_name().and_then(|part| part.to_str()).ok_or("Worker 数据标识无效")?;
        let storage = previous.and_then(|p| p.review()).and_then(|r| r.storage.clone()).unwrap_or_else(|| {
            // Temporary directory names may use uppercase letters. Use a
            // lower-hex encoding rather than collapsing those letters.
            new_identity.as_bytes().iter().map(|byte| format!("{byte:02x}")).collect()
        });
        let installed = draft.plugin.review_mut().ok_or("Worker 审核清单丢失")?;
        let epoch = state.revision.checked_add(1).ok_or("扩展库版本溢出")?;
        installed.view_epochs = installed.approved_views.keys().map(|id| (id.clone(), epoch)).collect();
        installed.storage = Some(storage);
        draft.plugin.dir = dest.path().to_path_buf();
        if let Some(old) = previous
            && (market.as_ref().is_some_and(|change| !change.rollback())
                || (market.is_none() && old.desktop.is_some() && draft.plugin.desktop.is_some()))
        {
            state.plugin_previous.insert(old.id.clone(), old.clone());
        } else {
            state.plugin_previous.remove(&draft.plugin.id);
        }
        match state.plugins.iter_mut().find(|item| item.id == draft.plugin.id) {
            Some(previous) => *previous = draft.plugin,
            None => state.plugins.push(draft.plugin),
        }
        Ok(dest)
    })?;
    let _ = destination.keep();
    if review.previous.is_some_and(|old| old.desktop.is_some()) {
        crate::task_sources::upgrade::restore(root);
    }
    Ok(())
}

pub(crate) fn set_worker_page(
    root: &Path,
    expected: &Plugin,
    view: &dolina_plugin_api::ui::View,
    show: bool,
) -> Result<()> {
    Library::update(root, |state| {
        let epoch = state.revision.checked_add(1).ok_or("扩展库版本溢出")?;
        let previous = expected.review().ok_or("插件无页面权限")?;
        let plugin = state.plugins.iter_mut().find(|plugin| plugin.id == expected.id && plugin.dir == expected.dir && plugin.scope == expected.scope)
            .ok_or("插件版本或生效范围已变化，请重新核对")?;
        let dir = plugin.dir.clone();
        let worker = plugin.review_mut().filter(|worker| worker.digest == previous.digest && worker.manifest.contributes.views.contains(view))
            .ok_or("页面清单已变化，请重新核对")?;
        if previous.view_epochs.get(&view.id) != worker.view_epochs.get(&view.id)
            || previous.approved_views.get(&view.id) != worker.approved_views.get(&view.id)
        {
            return Err("页面权限已变化，请重新打开插件卡片".into());
        }
        if show {
            if crate::plugins::review::fingerprint(&dir).ok().as_ref() != Some(&worker.digest) {
                return Err("已审核的插件文件已改变，请从原安装来源重新确认".into());
            }
            worker.approved_views.insert(view.id.clone(), view.clone());
            worker.view_epochs.insert(view.id.clone(), epoch);
        } else {
            worker.approved_views.remove(&view.id);
            worker.view_epochs.remove(&view.id);
        }
        Ok(())
    })
}

pub(crate) fn uninstall_plugin(root: &Path, installed: &Plugin) -> Result<()> {
    Library::update(root, |state| {
        if !state.plugins.iter().any(|plugin| plugin.id == installed.id && plugin.dir == installed.dir) {
            return Err("插件已卸载或版本已变化，请重新打开插件列表".into());
        }
        let owner = Some(installed.id.as_str());
        state.plugins.retain(|plugin| plugin.id != installed.id);
        state.plugin_previous.remove(&installed.id);
        state.plugin_settings.remove(&installed.id);
        state.skills.retain(|item| item.owner.as_deref() != owner);
        state.mcp.retain(|item| item.owner.as_deref() != owner);
        for base in state.knowledge.iter().filter(|item| item.owner.as_deref() == owner) {
            state.knowledge_urls.remove(&base.id);
        }
        state.knowledge.retain(|item| item.owner.as_deref() != owner);
        Ok(())
    })?;
    crate::plugins::node_runtime::cleanup(root);
    Ok(())
}

fn within(root: &Path, path: &Path) -> Option<PathBuf> {
    let result = path.canonicalize().ok()?;
    result.starts_with(root).then_some(result)
}

fn git_url(input: &str) -> Result<String> {
    let value = input.trim();
    let url = if repo_name(value) {
        format!("https://github.com/{value}")
    } else {
        value.to_owned()
    };
    let parsed = reqwest::Url::parse(&url).map_err(err)?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err("只支持无账号、无令牌的 HTTPS Git 地址".into());
    }
    Ok(url)
}

fn repo_name(value: &str) -> bool {
    value.split_once('/').is_some_and(|(owner, name)| {
        [owner, name].into_iter().all(|part| {
            !part.is_empty()
                && !matches!(part, "." | "..")
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        })
    })
}

fn git(args: &[&str], dir: &Path) -> Result<()> {
    git_with_output(args, dir, Stdio::null())
}

fn git_with_output(args: &[&str], dir: &Path, stdout: Stdio) -> Result<()> {
    let mut child = Command::new("git")
        .args([
            "-c",
            "protocol.allow=never",
            "-c",
            "protocol.https.allow=always",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::null())
        .spawn()
        .map_err(err)?;
    let until = Instant::now() + Duration::from_secs(45);
    loop {
        if let Some(status) = child.try_wait().map_err(err)? {
            return if status.success() {
                Ok(())
            } else {
                Err(format!("Git 操作失败：{}（{status}）", args[0]))
            };
        }
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Git 操作超时".into());
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

fn clone_repo(url: &str, reference: Option<&str>, sha: Option<&str>) -> Result<tempfile::TempDir> {
    let checkout = tempfile::tempdir().map_err(err)?;
    clone_into(url, reference, sha, checkout.path())?;
    Ok(checkout)
}

fn clone_into(
    url: &str,
    reference: Option<&str>,
    sha: Option<&str>,
    checkout: &Path,
) -> Result<()> {
    let url = git_url(url)?;
    let mut args = vec!["clone", "--quiet", "--depth", "1"];
    if let Some(reference) = reference.filter(|_| sha.is_none()) {
        if reference.starts_with('-') || reference.contains(char::is_whitespace) {
            return Err("无效 Git ref".into());
        }
        args.extend(["--branch", reference]);
    }
    args.extend(["--", &url, "repo"]);
    git(&args, checkout)?;
    if let Some(sha) = sha {
        if sha.len() != 40 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("无效 Git SHA".into());
        }
        git(
            &["fetch", "--depth", "1", "origin", sha],
            &checkout.join("repo"),
        )?;
        git(&["checkout", "--detach", sha], &checkout.join("repo"))?;
    }
    Ok(())
}

pub(crate) fn plugin_source(value: &str) -> Result<PluginDraft> {
    let path = Path::new(value.trim());
    let mut result = if path.is_absolute() {
        read_plugin(path)?
    } else if value.trim().starts_with("npm:") {
        let package = super::plugin_runtime::download_magpie(value.trim())?;
        read_plugin(package.path())?
    } else {
        let checkout = clone_repo(value, None, None)?;
        let repo = checkout.path().join("repo");
        let mut draft = read_plugin(&repo)?;
        draft.plugin.sha = git_sha(&repo);
        draft
    };
    result.plugin.source = Some(PluginSource::Direct {
        location: value.trim().into(),
    });
    Ok(result)
}

fn git_sha(repo: &Path) -> Option<String> {
    let head = fs::read_to_string(repo.join(".git/HEAD")).ok()?;
    let commit = if let Some(reference) = head.trim().strip_prefix("ref: ") {
        let git = repo.join(".git");
        let reference = relative_repo_path(&git, reference).ok()?;
        fs::read_to_string(reference).ok()?.trim().to_owned()
    } else {
        head.trim().to_owned()
    };
    valid_git_sha(&commit).then_some(commit)
}

fn valid_git_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
pub(crate) fn update_source(plugin: &Plugin) -> Result<PluginDraft> {
    update_source_at(&super::root(), plugin)
}

#[cfg(test)]
fn update_source_at(root: &Path, plugin: &Plugin) -> Result<PluginDraft> {
    check_update(root, plugin)?.ok_or_else(|| "插件已是最新版本".to_owned())
}

pub(super) fn check_update(root: &Path, plugin: &Plugin) -> Result<Option<PluginDraft>> {
    let validate = |draft: PluginDraft| {
        if draft.plugin.id != plugin.id {
            return Err("更新来源返回了另一个插件，未覆盖当前安装".into());
        }
        if plugin.desktop.is_some() && draft.desktop.is_none() {
            return Err("已签名的原生扩展不能由未签名包覆盖".into());
        }
        if draft.desktop != plugin.desktop {
            draft.check_market_upgrade(plugin)?;
        }
        Ok(Some(draft))
    };
    match plugin.source.as_ref().ok_or("这个插件没有已保存的安装来源")? {
        PluginSource::Direct { location } => validate(plugin_source(location)?),
        PluginSource::Market { market, entry } => {
            with_market(root, market, true, |catalog| {
                let index = catalog.items.iter().position(|item| item.name == *entry)
                    .ok_or("市场已不再提供此插件")?;
                if plugin.desktop.is_some()
                    && (!catalog.native || catalog.items[index].source["source"] != "desktop")
                {
                    return Err("原生扩展的市场来源已改变，请重新核对".into());
                }
                let item = &catalog.items[index];
                if market.url == official::URL && plugin.desktop.is_some()
                    && item.version.as_deref() == Some(&plugin.version)
                    && item.source["desktop"].as_str() == plugin.desktop.as_deref()
                {
                    crate::plugins::desktop::verify_snapshot(plugin)?;
                    return Ok(None);
                }
                validate(catalog.inspect(index)?)
            })
        }
    }
}

pub(crate) fn rollback_source(plugin: &Plugin) -> Result<PluginDraft> {
    rollback_source_at(&super::root(), plugin)
}

fn rollback_source_at(root: &Path, plugin: &Plugin) -> Result<PluginDraft> {
    let library = Library::load(root)?;
    if !library.plugins.iter().any(|p| p.id == plugin.id && p.dir == plugin.dir) {
        return Err("安装状态已改变，请重新核对要回退的版本".into());
    }
    let old = library
        .plugin_previous
        .get(&plugin.id)
        .ok_or("没有可回退的插件版本")?;
    let mut draft = read_plugin(&old.dir)?;
    if draft.plugin.id != plugin.id || draft.plugin.version != old.version
        || draft.desktop != old.desktop
        || draft.plugin.review().map(|w| &w.digest) != old.review().map(|w| &w.digest)
    {
        return Err("旧版本清单与已安装插件不匹配".into());
    }
    draft.plugin.source = old.source.clone();
    if draft.desktop.is_some() && let Some(receipt) = &plugin.desktop {
        draft.distribution = Distribution::Rollback(receipt.clone());
    }
    draft.plugin.sha = old.sha.clone();
    Ok(draft)
}

pub(crate) fn new_market(name: &str, url: &str) -> Result<Market> {
    let name = name.trim();
    if name.is_empty() {
        return Err("请输入市场名称".into());
    }
    Ok(Market {
        name: name.into(),
        url: git_url(url)?,
    })
}

#[derive(Clone)]
pub(crate) struct MarketItem {
    display_name: Option<String>,
    pub incompatible: Option<&'static str>,
    pub name: String,
    pub description: String,
    pub author: Option<String>,
    pub category: Option<String>,
    pub version: Option<String>,
    source: Value,
}

impl MarketItem {
    pub(crate) fn display_name(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.name)
    }
}

pub(crate) struct MarketCatalog {
    pub items: Vec<MarketItem>,
    pub synced_at: u64,
    pub offline: bool,
    repo: PathBuf,
    market: Market,
    native: bool,
}

pub(crate) const BUNDLED_MARKET: &str = "dolina://bundled";

pub(crate) fn bundled_plugins() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let macos = executable.parent()?;
    if !macos.ends_with("Contents/MacOS") { return None; }
    let plugins = macos.parent()?.join("Resources/plugins");
    fs::read_dir(&plugins).ok()?.flatten().any(|entry| entry.path().is_dir()).then_some(plugins)
}

fn bundled_catalog(market: &Market, repo: PathBuf) -> Result<MarketCatalog> {
    let mut items = Vec::new();
    for entry in fs::read_dir(&repo).map_err(err)? {
        let entry = entry.map_err(err)?;
        if !entry.file_type().map_err(err)?.is_dir() { continue; }
        let plugin = read_plugin(&entry.path())?.plugin;
        items.push(MarketItem {
            display_name: None, incompatible: None,
            name: plugin.name, description: plugin.description, version: Some(plugin.version),
            author: None, category: None, source: Value::from(entry.file_name().to_string_lossy().as_ref()),
        });
    }
    items.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(MarketCatalog { items, synced_at: 0, offline: false, repo, market: market.clone(), native: false })
}

pub(crate) fn market_catalog(market: &Market) -> Result<MarketCatalog> {
    if market.url == BUNDLED_MARKET {
        return bundled_catalog(market, bundled_plugins().ok_or("随包插件目录不存在")?);
    }
    cached_market(&super::root(), market, false)
}

#[derive(Serialize, Deserialize)]
struct CachedMarket {
    directory: String,
    at: u64,
}

fn market_dir(root: &Path, url: &str) -> PathBuf {
    let mut hash = DefaultHasher::new();
    url.hash(&mut hash);
    root.join("markets").join(format!("{:016x}", hash.finish()))
}

fn cached_market(root: &Path, market: &Market, force: bool) -> Result<MarketCatalog> {
    with_market(root, market, force, Ok)
}

// Keep the previous offline catalog until the caller has verified its actual
// selection, including the signed archive. A successful clone alone is insufficient.
fn with_market<T>(
    root: &Path,
    market: &Market,
    force: bool,
    inspect: impl FnOnce(MarketCatalog) -> Result<T>,
) -> Result<T> {
    if market.url == official::URL {
        return official::with_catalog(root, force, inspect);
    }
    let _lock = MARKET_SYNC.lock().map_err(err)?;
    let directory = market_dir(root, &market.url);
    let manifest = directory.join("current.json");
    let cached = read_json::<CachedMarket>(&manifest)
        .ok()
        .flatten()
        .filter(|entry| valid_id(&entry.directory));
    let old = cached
        .as_ref()
        .map(|entry| directory.join(&entry.directory).join("repo"));
    if !force
        && cached
            .is_some_and(|entry| agent_core::now_ms().saturating_sub(entry.at) < MARKET_CACHE_MS)
        && let Some(repo) = &old
        && let Ok(catalog) = read_market(market, repo.clone())
    {
        return inspect(catalog);
    }
    fs::create_dir_all(&directory).map_err(err)?;
    let checkout = tempfile::Builder::new()
        .prefix("catalog-")
        .tempdir_in(&directory)
        .map_err(err)?;
    if let Err(error) = clone_into(&market.url, None, None, checkout.path()) {
        if !force && let Some(repo) = old {
            return inspect(read_market(market, repo).map_err(|_| error)?);
        }
        return Err(error);
    }
    let catalog = read_market(market, checkout.path().join("repo"))?;
    let verified = inspect(catalog)?;
    let path = checkout.path();
    let label = path
        .file_name()
        .and_then(|label| label.to_str())
        .ok_or("无效市场缓存目录")?;
    super::write_json(
        &manifest,
        &CachedMarket {
            directory: label.into(),
            at: agent_core::now_ms(),
        },
    )?;
    let path = checkout.keep();
    for entry in fs::read_dir(&directory)
        .into_iter()
        .flatten()
        .filter_map(std::result::Result::ok)
    {
        if entry.path() == path
            || !entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("catalog-"))
            || !entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            continue;
        }
        if entry
            .metadata()
            .ok()
            .and_then(|stat| stat.modified().ok())
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age > Duration::from_secs(7 * 86400))
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
    Ok(verified)
}

pub(super) fn refresh_used_markets(root: &Path) -> Result<()> {
    for market in Library::load(root)?.markets {
        let manifest = market_dir(root, &market.url).join("current.json");
        if let Ok(Some(cache)) = read_json::<CachedMarket>(&manifest)
            && agent_core::now_ms().saturating_sub(cache.at) >= MARKET_CACHE_MS
        {
            let _ = cached_market(root, &market, false);
        }
    }
    Ok(())
}

fn read_market(market: &Market, repo: PathBuf) -> Result<MarketCatalog> {
    const NATIVE: &str = ".dolina-plugin/marketplace.json";
    let files = [
        NATIVE,
        ".claude-plugin/marketplace.json",
        ".agents/plugins/marketplace.json",
    ];
    let entry = files
        .iter()
        .find(|file| fs::symlink_metadata(repo.join(file)).is_ok())
        .ok_or("仓库里没有支持的市场目录")?;
    let file = relative_repo_path(&repo, entry)?;
    let native = *entry == NATIVE;
    if native && git_sha(&repo).is_none() { return Err("Dolina 市场仓库必须固定到 Git 提交".into()); }
    let data = read_json::<Value>(&file)?.ok_or("没有可读取的市场目录")?;
    let items = data["plugins"]
        .as_array()
        .ok_or("市场目录缺少 plugins 列表")?
        .iter()
        .filter_map(|item| {
            let name = item["name"].as_str()?.to_owned();
            let description = item["description"].as_str().unwrap_or_default().to_owned();
            Some(MarketItem {
                display_name: None, incompatible: None,
                name,
                description,
                author: item["author"]["name"].as_str()
                    .or_else(|| item["author"].as_str()).map(str::to_owned),
                category: item["category"].as_str().map(str::to_owned),
                version: item["version"].as_str().map(str::to_owned),
                source: item.get("source")?.clone(),
            })
        })
        .collect::<Vec<_>>();
    let synced_at = file.metadata().ok().and_then(|metadata| metadata.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |age| age.as_millis() as u64);
    Ok(MarketCatalog {
        items,
        synced_at,
        offline: false,
        repo,
        market: market.clone(),
        native,
    })
}

fn relative_repo_path(root: &Path, path: &str) -> Result<PathBuf> {
    let path = Path::new(path);
    if path
        .components()
        .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return Err("插件路径不能离开市场仓库".into());
    }
    within(&canonical(root), &root.join(path)).ok_or_else(|| "市场条目的路径不存在或越界".into())
}

impl MarketCatalog {
    pub(crate) fn installed_from(&self, plugin: &Plugin, item: &MarketItem) -> bool {
        match &plugin.source {
            Some(PluginSource::Direct { location }) if self.market.url == BUNDLED_MARKET =>
                item.source.as_str().is_some_and(|dir| self.repo.join(dir) == Path::new(location)),
            Some(PluginSource::Market { market, entry }) => market.url == self.market.url && entry == &item.name,
            _ => false,
        }
    }

    pub(crate) fn inspect(&self, index: usize) -> Result<PluginDraft> {
        let item = self.items.get(index).ok_or("找不到市场条目")?;
        let finish = |mut draft: PluginDraft, repo: &Path| {
            draft.plugin.source = Some(PluginSource::Market {
                market: self.market.clone(),
                entry: item.name.clone(),
            });
            draft.plugin.sha = if self.market.url == official::URL { None } else { git_sha(repo) };
            draft
        };
        if self.native && item.source["source"] == "desktop" {
            let downloaded;
            let archive = if self.market.url == official::URL {
                downloaded = official::download(item)?;
                downloaded.to_path_buf()
            } else {
                let path = item.source["path"].as_str().ok_or("市场缺少发行包路径")?;
                relative_repo_path(&self.repo, path)?
            };
            if archive.extension().and_then(|x| x.to_str()) != Some("dolina")
                || !archive.is_file()
                || self.items.iter().filter(|other| other.name == item.name).count() != 1
            {
                return Err("市场包路径无效或标识重复".into());
            }
            let mut draft = read_plugin(&archive)?;
            let digest = draft.desktop.as_deref().ok_or("市场发行包必须有可信原生签名")?;
            if item.source["desktop"].as_str() != Some(digest)
                || draft.plugin.id != item.name
                || (self.market.url == official::URL && (item.display_name() != draft.plugin.name
                    || item.description != draft.plugin.description))
                || item.version.as_deref() != Some(draft.plugin.version.as_str())
                || semver::Version::parse(&draft.plugin.version).is_err()
            {
                return Err("市场条目与已签名发行包的标识、版本或摘要不符".into());
            }
            draft.distribution = Distribution::SignedMarket;
            return Ok(finish(draft, &self.repo));
        }
        if let Some(path) = item.source.as_str().or_else(|| {
            (item.source["source"] == "local")
                .then(|| item.source["path"].as_str())
                .flatten()
        }) {
            let repo = self.repo.clone();
            let folder = relative_repo_path(&repo, path)?;
            if self.market.url == BUNDLED_MARKET {
                return plugin_source(folder.to_str().ok_or("插件路径无法读取")?);
            }
            if self.native && !folder.join(crate::plugins::manifest::FILE).is_file() {
                return Err("Dolina 市场条目必须包含 dolina-plugin.json".into());
            }
            let draft = read_plugin(&folder)?;
            if self.native && draft.plugin.review().is_some() {
                return Err("本地代码插件暂不能从市场安装，请从本地文件夹审核安装".into());
            }
            return Ok(finish(draft, &repo));
        }
        if self.native { return Err("Dolina 市场条目只能指向同一 Git 仓库内的插件目录".into()); }
        let source = &item.source;
        if !matches!(
            source["source"].as_str(),
            Some("url" | "git-subdir" | "github")
        ) {
            return Err("目前不支持这种市场来源".into());
        }
        let url = source["url"]
            .as_str()
            .or_else(|| source["repo"].as_str())
            .ok_or("市场条目没有 Git 地址")?;
        let external = clone_repo(url, source["ref"].as_str(), source["sha"].as_str())?;
        let repo = external.path().join("repo");
        let path = relative_repo_path(&repo, source["path"].as_str().unwrap_or("."))?;
        Ok(finish(read_plugin(&path)?, &repo))
    }
}

pub(crate) fn client() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(25))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(err)
}

pub(crate) fn registry(query: &str) -> Result<Vec<(String, String, Transport)>> {
    let data: Value = client()?
        .get("https://registry.modelcontextprotocol.io/v0.1/servers")
        .query(&[("search", query), ("limit", "25"), ("version", "latest")])
        .send()
        .and_then(|reply| reply.error_for_status())
        .and_then(|reply| reply.json())
        .map_err(err)?;
    Ok(data["servers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let status =
                row["_meta"]["io.modelcontextprotocol.registry/official"]["status"].as_str()?;
            if status != "active" {
                return None;
            }
            let server = &row["server"];
            let name = server["name"]
                .as_str()?
                .rsplit('/')
                .next()?
                .replace('.', "-");
            validate_server_name(&name).ok()?;
            let description = server["description"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let remote = server["remotes"]
                .as_array()
                .into_iter()
                .flatten()
                .find_map(|remote| {
                    (remote["type"] == "streamable-http"
                        && remote["headers"].as_array().is_none_or(Vec::is_empty))
                    .then(|| remote["url"].as_str())
                    .flatten()
                    .filter(|url| url.starts_with("https://"))
                    .and_then(|url| Transport::parse(url).ok())
                });
            let transport = remote.or_else(|| {
                server["packages"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find_map(|package| {
                        if package["transport"]["type"] != "stdio"
                            || [
                                "environmentVariables",
                                "packageArguments",
                                "runtimeArguments",
                            ]
                            .iter()
                            .any(|field| {
                                package[*field]
                                    .as_array()
                                    .is_some_and(|array| !array.is_empty())
                            })
                        {
                            return None;
                        }
                        let id = package["identifier"].as_str()?;
                        let version = package["version"]
                            .as_str()
                            .filter(|version| !version.is_empty())?;
                        if id.starts_with('-')
                            || ![id, version].into_iter().all(|part| {
                                part.bytes().all(|byte| {
                                    byte.is_ascii_alphanumeric()
                                        || matches!(byte, b'@' | b'/' | b'.' | b'-' | b'_' | b'+')
                                })
                            })
                        {
                            return None;
                        }
                        let argv = match package["registryType"].as_str()? {
                            "npm" => vec!["npx".into(), "-y".into(), format!("{id}@{version}")],
                            "pypi" => vec!["uvx".into(), format!("{id}=={version}")],
                            _ => return None,
                        };
                        Some(Transport::Stdio { argv })
                    })
            })?;
            Some((name, description, transport))
        })
        .collect())
}

#[derive(Clone)]
pub(crate) struct SkillSearch {
    pub id: String,
    pub name: String,
    pub repo: String,
}

pub(crate) fn search_skills(query: &str) -> Result<Vec<SkillSearch>> {
    if query.trim().chars().count() < 2 {
        return Err("至少输入两个字符".into());
    }
    let data: Value = client()?
        .get("https://skills.sh/api/search")
        .query(&[("q", query)])
        .send()
        .and_then(|reply| reply.error_for_status())
        .and_then(|reply| reply.json())
        .map_err(err)?;
    Ok(data["skills"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = item["skillId"].as_str().filter(|id| valid_id(id))?.into();
            let repo = item["source"]
                .as_str()
                .filter(|source| repo_name(source))?
                .into();
            let name = item["name"].as_str()?.into();
            Some(SkillSearch { id, name, repo })
        })
        .take(30)
        .collect())
}

pub(crate) fn install_market_skill(root: &Path, item: &SkillSearch) -> Result<()> {
    let checkout = clone_repo(&item.repo, None, None)?;
    install_git_skill(root, &checkout.path().join("repo"), &item.repo, &item.id)
}

fn install_git_skill(root: &Path, repo: &Path, source: &str, id: &str) -> Result<()> {
    if !valid_id(id) {
        return Err("无效的技能 ID".into());
    }
    let path = find_skill_path(repo, id).ok_or("仓库里没有匹配的 SKILL.md")?;
    store_skill(root, inspect_git_skill(repo, source, &path, Scope::All)?, true)
}

fn find_skill_path(repo: &Path, id: &str) -> Option<String> {
    ["skills", "", ".claude/skills"]
        .into_iter()
        .map(|parent| if parent.is_empty() { id.to_owned() } else { format!("{parent}/{id}") })
        .find(|path| relative_repo_path(repo, path).is_ok_and(|dir| dir.join("SKILL.md").is_file()))
}

pub(crate) struct GitSkillDraft {
    _checkout: tempfile::TempDir,
    pub skill: Skill,
}

pub(crate) fn inspect_git_skill_source(input: &str, scope: Scope) -> Result<GitSkillDraft> {
    let (source, id) = input.rsplit_once('@').map_or((input, None), |(repo, id)| (repo, Some(id)));
    if id.is_some_and(|id| !valid_id(id)) {
        return Err("无效的技能名，请使用 owner/repo@技能名".into());
    }
    let checkout = clone_repo(source, None, None)?;
    let repo = checkout.path().join("repo");
    let path = if let Some(id) = id {
        find_skill_path(&repo, id).ok_or("仓库里没有匹配的 SKILL.md")?
    } else if repo.join("SKILL.md").is_file() {
        ".".into()
    } else {
        let candidates = ["skills", "", ".claude/skills"].into_iter()
            .flat_map(|parent| directories(&repo.join(parent)))
            .filter(|dir| dir.join("SKILL.md").is_file())
            .take(2).collect::<Vec<_>>();
        let [dir] = candidates.as_slice() else {
            return Err("请用 owner/repo@技能名 指定仓库中的一个技能".into());
        };
        dir.strip_prefix(&repo).map_err(err)?.to_str().ok_or("技能路径无效")?.to_owned()
    };
    let skill = inspect_git_skill(&repo, source, &path, scope)?;
    Ok(GitSkillDraft { _checkout: checkout, skill })
}

impl GitSkillDraft {
    pub(crate) fn install(&self, root: &Path) -> Result<()> {
        store_skill(root, self.skill.clone(), true)
    }
}

fn inspect_git_skill(repo: &Path, source: &str, path: &str, scope: Scope) -> Result<Skill> {
    let sha = git_sha(repo).ok_or("技能仓库没有有效的 Git 提交")?;
    let dir = checked_skill_directory(repo, path)?;
    let mut skill = inspect_skill(&dir)?;
    skill.scope = scope;
    skill.source = Some(SkillSource {
        repo: git_url(source)?,
        path: path.into(),
        tree: skill_tree(repo, &sha, path)?,
        checked_at: agent_core::now_ms(),
        check_failed: false,
        checked_head: Some(sha.clone()),
        sha,
        update: None,
    });
    Ok(skill)
}

fn checked_skill_directory(repo: &Path, path: &str) -> Result<PathBuf> {
    let dir = relative_repo_path(repo, path)?;
    let relative: PathBuf = Path::new(path).components().filter_map(|component| match component {
        Component::Normal(name) => Some(name),
        _ => None,
    }).collect();
    let expected = repo.canonicalize().map_err(err)?.join(relative);
    if dir != expected || fs::symlink_metadata(dir.join("SKILL.md")).is_ok_and(|meta| meta.is_symlink()) {
        return Err("技能目录和 SKILL.md 不能是符号链接".into());
    }
    Ok(dir)
}

fn skill_tree(repo: &Path, sha: &str, path: &str) -> Result<String> {
    let tree = if path == "." { format!("{sha}^{{tree}}") } else { format!("{sha}:{path}") };
    Ok(git_output(&["rev-parse", "--verify", &tree], repo)?.trim().to_owned())
}

fn skill_path(parent: &str, file: &str) -> String {
    if parent == "." { file.to_owned() } else { format!("{parent}/{file}") }
}

fn git_output(args: &[&str], dir: &Path) -> Result<String> {
    use std::io::{Read as _, Seek as _};
    let mut output = tempfile::tempfile().map_err(err)?;
    git_with_output(args, dir, Stdio::from(output.try_clone().map_err(err)?))?;
    output.rewind().map_err(err)?;
    let mut text = String::new();
    output.take(1024 * 1024 + 1).read_to_string(&mut text).map_err(err)?;
    if text.len() > 1024 * 1024 {
        return Err("Git 输出过大".into());
    }
    Ok(text)
}

fn remote_skill_head(source: &str) -> Result<String> {
    let url = git_url(source)?;
    let dir = tempfile::tempdir().map_err(err)?;
    let response = git_output(
        &["-c", "credential.helper=", "ls-remote", "--exit-code", "--", &url, "HEAD"],
        dir.path(),
    )?;
    let (sha, reference) = response.trim_end().split_once('\t').ok_or("无效的 Git HEAD")?;
    if reference != "HEAD" || !valid_git_sha(sha) {
        return Err("无效的 Git HEAD".into());
    }
    Ok(sha.to_ascii_lowercase())
}

fn fetch_skill_repo(source: &str) -> Result<tempfile::TempDir> {
    let url = git_url(source)?;
    let checkout = tempfile::tempdir().map_err(err)?;
    git(
        &["clone", "--quiet", "--depth", "1", "--filter=blob:none", "--no-checkout", "--", &url, "repo"],
        checkout.path(),
    )?;
    Ok(checkout)
}

pub(crate) fn refresh_git_skills(root: &Path) -> Result<()> {
    let Ok(_guard) = SKILL_SYNC.try_lock() else { return Ok(()); };
    check_skill_sources(root, agent_core::now_ms(), remote_skill_head, fetch_skill_repo)
}

fn check_skill_sources(
    root: &Path,
    now: u64,
    mut head: impl FnMut(&str) -> Result<String>,
    mut fetch: impl FnMut(&str) -> Result<tempfile::TempDir>,
) -> Result<()> {
    use std::collections::BTreeMap;
    let mut pending = BTreeMap::<String, Vec<(String, SkillSource)>>::new();
    for skill in Library::load(root)?.skills {
        if let Some(source) = skill.source.filter(|source| now.saturating_sub(source.checked_at) >= SKILL_CHECK_MS) {
            pending.entry(source.repo.clone()).or_default().push((skill.id, source));
        }
    }
    if pending.is_empty() {
        return Ok(());
    }
    let mut results = BTreeMap::new();
    for (repo, skills) in pending {
        // A failed check keeps the last known update and retries the next day.
        let mut checked = remote_skill_changes(&repo, &skills, &mut head, &mut fetch).unwrap_or_default();
        for (id, source) in skills {
            let found = checked.remove(&id);
            results.insert(id, (source, found));
        }
    }
    Library::update(root, |state| {
        for skill in &mut state.skills {
            if let Some((previous, found)) = results.remove(&skill.id)
                && let Some(source) = &mut skill.source
                && *source == previous
            {
                source.checked_at = now;
                source.check_failed = found.is_none();
                if let Some((checked_head, update)) = found {
                    source.checked_head = Some(checked_head);
                    source.update = update;
                }
            }
        }
        Ok(())
    })
}

type SkillChanges = std::collections::BTreeMap<String, (String, Option<SkillUpdate>)>;

fn remote_skill_changes(
    repo: &str,
    skills: &[(String, SkillSource)],
    head: &mut impl FnMut(&str) -> Result<String>,
    fetch: &mut impl FnMut(&str) -> Result<tempfile::TempDir>,
) -> Result<SkillChanges> {
    let latest = head(repo)?.to_ascii_lowercase();
    if !valid_git_sha(&latest) {
        return Err("无效的 Git HEAD".into());
    }
    let mut changes = SkillChanges::new();
    let mut checkout = None;
    for (id, source) in skills {
        let update = if latest == source.sha {
            None
        } else if source.checked_head.as_deref() == Some(latest.as_str()) {
            source.update.clone()
        } else {
            if checkout.is_none() {
                checkout = Some(fetch(repo)?);
            }
            let dir = checkout.as_ref().expect("checkout was fetched").path().join("repo");
            if git_sha(&dir).as_deref() != Some(latest.as_str()) {
                return Err("上游提交在检查期间变化".into());
            }
            skill_change(&dir, source)?
        };
        changes.insert(id.clone(), (latest.clone(), update));
    }
    Ok(changes)
}

fn skill_change(repo: &Path, source: &SkillSource) -> Result<Option<SkillUpdate>> {
    let head = git_output(&["rev-parse", "HEAD"], repo)?.trim().to_ascii_lowercase();
    if head == source.sha {
        return Ok(None);
    }
    let manifest = skill_path(&source.path, "SKILL.md");
    let entry = git_output(&["--literal-pathspecs", "ls-tree", "HEAD", "--", &manifest], repo)?;
    let removed = !(entry.starts_with("100644 blob ") || entry.starts_with("100755 blob "));
    if !removed && !source.tree.is_empty() && skill_tree(repo, &head, &source.path)? == source.tree {
        return Ok(None);
    }
    let mut files = if removed { None } else { changed_skill_files(repo, source, &head).ok() };
    if files.as_ref().is_some_and(Vec::is_empty) {
        return Ok(None);
    }
    if let Some(files) = &mut files {
        files.truncate(200);
    }
    let log = git_output(&["log", "-1", "--format=%ct%x00%s", "HEAD"], repo)?;
    let (time, subject) = log.trim_end().split_once('\0').ok_or("无法读取提交信息")?;
    Ok(Some(SkillUpdate {
        sha: head,
        committed_at: time.parse().map_err(err)?,
        subject: subject.chars().take(200).collect(),
        removed,
        files,
    }))
}

fn fetch_skill_commit(repo: &Path, sha: &str) -> Result<()> {
    if !valid_git_sha(sha) {
        return Err("无效的 Git 提交".into());
    }
    if git(&["cat-file", "-e", &format!("{sha}^{{commit}}")], repo).is_ok() {
        return Ok(());
    }
    git(&["fetch", "--quiet", "--depth", "1", "--filter=blob:none", "origin", sha], repo)
}

fn changed_skill_files(repo: &Path, source: &SkillSource, head: &str) -> Result<Vec<SkillFileChange>> {
    fetch_skill_commit(repo, &source.sha)?;
    let raw = git_output(
        &["--literal-pathspecs", "diff", "--raw", "-z", "--no-renames", "--no-abbrev", &source.sha, head, "--", &source.path],
        repo,
    )?;
    let prefix = format!("{}/", source.path);
    let mut parts = raw.split('\0');
    let mut files = Vec::new();
    while let Some(meta) = parts.next().filter(|meta| !meta.is_empty()) {
        let path = parts.next().ok_or("无效的 Git 差异")?;
        let fields: Vec<_> = meta.trim_start_matches(':').split(' ').collect();
        let [old_mode, mode, _, _, status] = fields[..] else {
            return Err("无效的 Git 差异".into());
        };
        let change = match status {
            "A" => FileChange::Added,
            "D" => FileChange::Deleted,
            _ => FileChange::Modified,
        };
        let path = path.strip_prefix(&prefix).unwrap_or(path).to_owned();
        let script = change != FileChange::Deleted && (mode == "100755" || old_mode == "100755" || script_path(&path));
        files.push(SkillFileChange { path, change, script });
    }
    Ok(files)
}

fn script_path(path: &str) -> bool {
    const EXTENSIONS: [&str; 13] = ["sh", "bash", "zsh", "py", "js", "mjs", "cjs", "ts", "rb", "pl", "ps1", "bat", "cmd"];
    let path = Path::new(path);
    path.components().any(|part| matches!(part.as_os_str().to_str(), Some("scripts" | "bin")))
        || path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| EXTENSIONS.contains(&ext))
}

pub(crate) struct SkillPreview {
    snapshot: tempfile::TempDir,
    skill: Skill,
    pub files: Vec<SkillDiff>,
}

pub(crate) struct SkillDiff {
    pub file: SkillFileChange,
    pub patch: Option<String>,
}

pub(crate) fn preview_skill_update(installed: &Skill) -> Result<SkillPreview> {
    let (source, update) = pending_skill_update(installed)?;
    let checkout = fetch_skill_repo(&source.repo)?;
    preview_skill_checkout(installed, source, update, &checkout.path().join("repo"))
}

fn pending_skill_update(installed: &Skill) -> Result<(&SkillSource, &SkillUpdate)> {
    let source = installed.source.as_ref().filter(|_| installed.owner.is_none()).ok_or("技能没有 Git 来源")?;
    let update = source.update.as_ref().ok_or("技能没有待处理的更新")?;
    Ok((source, update))
}

fn preview_skill_checkout(installed: &Skill, source: &SkillSource, update: &SkillUpdate, repo: &Path) -> Result<SkillPreview> {
    if update.removed {
        return Err("技能已被上游移除".into());
    }
    fetch_skill_commit(repo, &update.sha)?;
    let changes = changed_skill_files(repo, source, &update.sha)?;
    // Checkout only the selected skill and keep the exact reviewed files for confirmation.
    git(&["--literal-pathspecs", "checkout", &update.sha, "--", &source.path], repo)?;
    let dir = checked_skill_directory(repo, &source.path)?;
    let snapshot = tempfile::tempdir().map_err(err)?;
    copy_tree(&dir, snapshot.path())?;
    let skill = inspect_skill(snapshot.path())?;
    if skill.name != installed.name {
        return Err("上游更改了技能名称，请从原来源重新添加".into());
    }

    let mut remaining = 1024 * 1024;
    let mut files = Vec::with_capacity(changes.len());
    for file in changes {
        let patch = if file.change == FileChange::Deleted || remaining == 0 {
            None
        } else {
            let path = skill_path(&source.path, &file.path);
            let diff = git_output(
                &["--literal-pathspecs", "diff", "--no-ext-diff", "--no-textconv", "--no-color",
                    "--no-renames", "--patch", &source.sha, &update.sha, "--", &path],
                repo,
            );
            match diff {
                Ok(diff) if diff.len() <= remaining => {
                    remaining -= diff.len();
                    Some(diff)
                }
                Ok(_) => { remaining = 0; None }
                Err(error) if error == "Git 输出过大" => { remaining = 0; None }
                Err(error) => return Err(error),
            }
        };
        files.push(SkillDiff { file, patch });
    }
    let mut skill = skill;
    skill.source = Some(SkillSource {
        repo: source.repo.clone(),
        path: source.path.clone(),
        sha: update.sha.clone(),
        tree: skill_tree(repo, &update.sha, &source.path)?,
        checked_at: agent_core::now_ms(),
        check_failed: false,
        checked_head: Some(update.sha.clone()),
        update: None,
    });
    Ok(SkillPreview { snapshot, skill, files })
}

fn current_skill_update(actual: &Skill, expected: &Skill) -> bool {
    actual.id == expected.id && actual.dir == expected.dir && actual.owner.is_none()
        && actual.source.as_ref().zip(expected.source.as_ref()).is_some_and(|(a, b)| {
            a.repo == b.repo && a.path == b.path && a.sha == b.sha && a.update == b.update
        })
}

impl SkillPreview {
    pub(crate) fn apply(&self, root: &Path, expected: &Skill, acknowledged: bool) -> Result<()> {
        if self.files.iter().any(|file| file.file.script) && !acknowledged {
            return Err("请先确认脚本改动".into());
        }
        let (_, update) = pending_skill_update(expected)?;
        if self.skill.source.as_ref().is_none_or(|source| source.sha != update.sha) {
            return Err("技能更新已变化，请重新查看".into());
        }
        let parent = root.join("library/skills");
        fs::create_dir_all(&parent).map_err(err)?;
        let staged = tempfile::Builder::new().prefix(&format!("{}-", expected.id)).tempdir_in(parent).map_err(err)?;
        copy_tree(self.snapshot.path(), staged.path())?;
        Library::update(root, |state| {
            let current = state.skills.iter_mut().find(|item| current_skill_update(item, expected))
                .ok_or("技能更新已变化，请重新查看")?;
            current.dir = staged.path().to_owned();
            current.description.clone_from(&self.skill.description);
            current.slash_only = self.skill.slash_only;
            current.source.clone_from(&self.skill.source);
            Ok(())
        })?;
        let _ = staged.keep();
        Ok(())
    }
}

pub(crate) fn resolve_removed_skill(root: &Path, expected: &Skill, remove: bool) -> Result<()> {
    if !pending_skill_update(expected)?.1.removed {
        return Err("技能未被上游移除".into());
    }
    Library::update(root, |state| {
        let index = state.skills.iter().position(|item| current_skill_update(item, expected))
            .ok_or("技能更新已变化，请重新查看")?;
        if remove {
            state.skills.remove(index);
        } else {
            state.skills[index].source = None;
        }
        Ok(())
    })?;
    if remove {
        // Only delete the copy created under Dolina's managed skill directory.
        let parent = root.join("library/skills");
        if expected.dir.parent() == Some(parent.as_path())
            && expected.dir.file_name().is_some_and(|name| name.to_string_lossy().starts_with(&format!("{}-", expected.id)))
            && let Err(error) = fs::remove_dir_all(&expected.dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("removing the unregistered skill copy failed: {error}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn agent_skill_folders_merge_links_skip_magpie_and_follow_sharing() {
        use super::*;
        use super::super::{AgentShare, shared_skills};
        let home = tempfile::tempdir().unwrap();
        let skill = |dir: &Path, name: &str| {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("SKILL.md"), format!("---\nname: {name}\ndescription: {name} fixture\n---\n")).unwrap();
        };
        let codex = home.path().join("codex/skills");
        let claude = home.path().join("claude/skills");
        let shared = home.path().join("agents/skills");
        skill(&codex.join("linked"), "linked");
        skill(&claude.join("review"), "review");
        skill(&shared.join("magpie-skills"), "magpie-skills");
        fs::create_dir_all(&shared).unwrap();
        std::os::unix::fs::symlink(codex.join("linked"), shared.join("linked")).unwrap();

        let mut owned = Owned::default();
        scan_skills(&mut owned, Some("codex"), &codex, &["codex"]);
        scan_skills(&mut owned, Some("claude"), &claude, &["claude", "opencode"]);
        scan_skills(&mut owned, None, &shared, &["codex", "gemini", "opencode", "pi"]);
        let names = owned.skills.iter().map(|entry| entry.name.as_str()).collect::<Vec<_>>();
        assert_eq!(names, ["linked", "review"], "a linked folder is one skill and Magpie's router is skipped");
        let linked = &owned.skills[0];
        assert_eq!(linked.agent, Some("codex"));
        assert!(["codex", "gemini", "opencode", "pi"].iter().all(|agent| linked.native(agent)));
        assert!(!linked.native("claude"));

        let names = |library: &Library, agent| shared_skills(library, &owned, agent)
            .into_iter().map(|skill| skill.name).collect::<Vec<_>>();
        let mut library = Library::default();
        assert_eq!(names(&library, "claude"), ["linked"]);
        assert_eq!(names(&library, "gemini"), ["review"]);
        assert!(names(&library, "opencode").is_empty(), "OpenCode already reads both folders");
        library.agent_skills.insert("claude:review".into(), AgentShare { off: false, agents: Some(["pi".to_owned()].into()) });
        assert!(names(&library, "gemini").is_empty());
        assert_eq!(names(&library, "pi"), ["review"]);
        library.agent_skills.insert("claude:review".into(), AgentShare { off: true, agents: None });
        assert!(names(&library, "pi").is_empty());
    }

    #[test]
    fn mcp_services_are_merged_into_one_server_by_default() {
        use super::*;
        use super::super::{Overrides, resolve};
        assert!(Library::default().merge_mcp);
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        Library::update(data.path(), |library| {
            library.add_mcp("fixture", Transport::Stdio { argv: vec!["/bin/true".into()] })
        }).unwrap();
        let names = |data: &Path| resolve(data, project.path(), "pi", false, false, &Overrides::default(), "merged", &[])
            .unwrap().0.mcp.into_iter().map(|server| server.name).collect::<Vec<_>>();
        let merged = names(data.path());
        assert!(merged.iter().any(|name| name == "dolina") && !merged.iter().any(|name| name == "fixture"));
        Library::update(data.path(), |library| { library.merge_mcp = false; Ok(()) }).unwrap();
        let separate = names(data.path());
        assert!(separate.iter().any(|name| name == "fixture") && !separate.iter().any(|name| name == "dolina"));
    }

    #[test]
    fn managed_gemini_home_turns_off_folder_trust() {
        use super::super::{Overrides, Resolution, resolve_for};
        // An untrusted folder makes Gemini skip every MCP server and refuse full access.
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let (set, _) = resolve_for(data.path(), project.path(), "gemini", false, false, &Overrides::default(), "trust", &[],
            Resolution::Launch { crew: None, delegation: false, interactive: false, managed_gemini: true }).unwrap();
        let home = set.gemini_home.unwrap();
        let settings: serde_json::Value = serde_json::from_slice(&fs::read(home.join(".gemini/settings.json")).unwrap()).unwrap();
        assert_eq!(settings["security"]["folderTrust"]["enabled"], false);
        assert_eq!(settings["security"]["auth"]["selectedType"], "gemini-api-key");
    }

    #[cfg(unix)]
    #[test]
    fn git_skills_report_only_changes_inside_their_own_directory() {
        use super::*;
        use std::os::unix::fs::PermissionsExt as _;
        let run = |dir: &Path, args: &[&str]| {
            let output = Command::new("git")
                .args(["-c", "user.name=Dolina", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        let root = tempfile::tempdir().unwrap();
        let upstream = tempfile::tempdir().unwrap();
        let repo = upstream.path();
        run(repo, &["init", "--quiet", "--initial-branch=main"]);
        for name in ["first", "second"] {
            let dir = repo.join("skills").join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("SKILL.md"), format!("---\nname: {name}\ndescription: Test skill\n---\nOriginal content\n")).unwrap();
        }
        run(repo, &["add", "."]);
        run(repo, &["commit", "--quiet", "-m", "Initial skills"]);
        let installed = run(repo, &["rev-parse", "HEAD"]);
        for name in ["first", "second"] {
            install_git_skill(root.path(), repo, "fixture/skills", name).unwrap();
        }
        let source = |id: &str| {
            Library::load(root.path()).unwrap().skills.into_iter()
                .find(|skill| skill.id == id).unwrap().source.unwrap()
        };
        let now = source("second").checked_at.max(source("first").checked_at);
        let fetches = std::cell::Cell::new(0);
        let check = |at: u64, head: Result<String>| {
            check_skill_sources(root.path(), at, |url| {
                assert_eq!(url, "https://github.com/fixture/skills");
                head.clone()
            }, |_| {
                fetches.set(fetches.get() + 1);
                let checkout = tempfile::tempdir().unwrap();
                run(checkout.path(), &["clone", "--quiet", "--no-checkout", repo.to_str().unwrap(), "repo"]);
                Ok(checkout)
            }).unwrap();
        };
        check(now, Err("not due".into()));

        fs::write(repo.join("skills/first/SKILL.md"), "---\nname: first\ndescription: Test skill\n---\nNew rollback steps\n").unwrap();
        let script = repo.join("skills/first/scripts/run.sh");
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        fs::write(&script, "echo rollback\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        run(repo, &["add", "."]);
        run(repo, &["commit", "--quiet", "-m", "Add rollback steps"]);
        let edited = run(repo, &["rev-parse", "HEAD"]);
        check(now + SKILL_CHECK_MS, Ok(edited.clone()));
        let update = source("first").update.unwrap();
        assert_eq!((update.sha.as_str(), update.subject.as_str(), update.removed), (edited.as_str(), "Add rollback steps", false));
        assert!(update.committed_at > 0);
        assert_eq!(update.files.unwrap(), [
            SkillFileChange { path: "SKILL.md".into(), change: FileChange::Modified, script: false },
            SkillFileChange { path: "scripts/run.sh".into(), change: FileChange::Added, script: true },
        ]);
        let second = source("second");
        assert_eq!((second.update, second.checked_head.as_deref()), (None, Some(edited.as_str())));
        assert_eq!(source("first").sha, installed);
        let installed_dir = Library::load(root.path()).unwrap().skills.into_iter().find(|skill| skill.id == "first").unwrap().dir;
        assert!(fs::read_to_string(installed_dir.join("SKILL.md")).unwrap().contains("Original content"));

        check(now + 2 * SKILL_CHECK_MS, Ok(edited.clone()));
        check(now + 3 * SKILL_CHECK_MS, Err("offline".into()));
        assert_eq!(fetches.get(), 1);
        assert_eq!(source("first").update.unwrap().sha, edited);

        run(repo, &["rm", "--quiet", "-r", "skills/second"]);
        run(repo, &["commit", "--quiet", "-m", "Remove second skill"]);
        let removed = run(repo, &["rev-parse", "HEAD"]);
        let load = |id: &str| Library::load(root.path()).unwrap().skills.into_iter()
            .find(|skill| skill.id == id).unwrap();
        let first = load("first");
        let (old_source, candidate) = pending_skill_update(&first).unwrap();
        let staged_checkout = tempfile::tempdir().unwrap();
        run(staged_checkout.path(), &["clone", "--quiet", "--no-checkout", repo.to_str().unwrap(), "repo"]);
        let preview = preview_skill_checkout(&first, old_source, candidate, &staged_checkout.path().join("repo")).unwrap();
        assert_eq!(preview.files.len(), 2);
        assert!(preview.files[0].patch.as_ref().unwrap().contains("+New rollback steps"));
        assert!(preview.files[1].file.script);
        assert!(preview.apply(root.path(), &first, false).is_err());
        assert_eq!(load("first").dir, installed_dir);
        Library::update(root.path(), |state| {
            let skill = state.skills.iter_mut().find(|item| item.id == "first").unwrap();
            skill.on = false;
            skill.scope = Scope::Project { root: upstream.path().to_owned() };
            Ok(())
        }).unwrap();
        preview.apply(root.path(), &first, true).unwrap();
        let applied = load("first");
        assert!(!applied.on);
        assert_eq!(applied.scope, Scope::Project { root: upstream.path().to_owned() });
        assert_eq!(applied.source.as_ref().unwrap().sha, edited);
        assert!(applied.source.as_ref().unwrap().update.is_none());
        assert!(fs::read_to_string(applied.dir.join("SKILL.md")).unwrap().contains("New rollback steps"));
        assert!(preview.apply(root.path(), &first, true).is_err());

        check(now + 4 * SKILL_CHECK_MS, Ok(removed.clone()));
        let second = load("second");
        let second_update = second.source.as_ref().unwrap().update.as_ref().unwrap();
        assert!(second_update.removed && second_update.files.is_none());
        assert!(source("first").update.is_none());
        assert_eq!(fetches.get(), 2);
        resolve_removed_skill(root.path(), &second, false).unwrap();
        assert!(load("second").source.is_none());
        assert!(second.dir.join("SKILL.md").is_file());
        assert!(resolve_removed_skill(root.path(), &second, true).is_err());
        Library::update(root.path(), |state| {
            state.skills.iter_mut().find(|item| item.id == "second").unwrap().source.clone_from(&second.source);
            Ok(())
        }).unwrap();
        resolve_removed_skill(root.path(), &second, true).unwrap();
        assert!(!second.dir.exists());
        assert!(!Library::load(root.path()).unwrap().skills.iter().any(|skill| skill.id == "second"));
    }

    #[test]
    fn native_market_uses_committed_in_repo_declarative_plugins_only() {
        use super::*;
        let repo = tempfile::tempdir().unwrap();
        let repo = repo.path();
        fs::create_dir(repo.join(".dolina-plugin")).unwrap();
        let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins");
        copy_tree(&samples.join("release-kit"), &repo.join("kit")).unwrap();
        copy_tree(&samples.join("build-status"), &repo.join("worker")).unwrap();
        fs::create_dir(repo.join("legacy")).unwrap();
        let manifest = repo.join(".dolina-plugin/marketplace.json");
        fs::write(&manifest, r#"{"name":"Team Market","plugins":[
            {"name":"kit","source":"./kit"},
            {"name":"worker","source":"./worker"},
            {"name":"legacy","source":"./legacy"},
            {"name":"escape","source":"../elsewhere"},
            {"name":"external","source":{"source":"github","repo":"unrelated/vendor"}}
        ]}"#).unwrap();
        let market = Market { name: "Team Market".into(), url: "https://example.invalid/team/market.git".into() };
        assert!(read_market(&market, repo.to_owned()).err().unwrap().contains("Git 提交"));
        let git = |args: &[&str]| {
            let child = Command::new("git").args(args).current_dir(repo).output().unwrap();
            assert!(child.status.success(), "{}", String::from_utf8_lossy(&child.stderr));
        };
        git(&["init","-q"]);
        git(&["add","."]);
        git(&["-c","user.name=QA","-c","user.email=qa@example.invalid","-c","commit.gpgsign=false","-c","core.hooksPath=/dev/null","commit","-qm","Fixture"]);
        let catalog = read_market(&market, repo.to_owned()).unwrap();
        let draft = catalog.inspect(0).unwrap();
        assert_eq!(draft.plugin.sha, git_sha(repo));
        assert_eq!(draft.plugin.id, "example.release-kit");
        let data = tempfile::tempdir().unwrap();
        install_plugin(data.path(), draft).unwrap();
        let installed = Library::load(data.path()).unwrap();
        assert!(!installed.skills.is_empty() && !installed.knowledge.is_empty());
        assert!(catalog.inspect(1).err().unwrap().contains("不能从市场安装"));
        assert!(catalog.inspect(2).err().unwrap().contains("dolina-plugin.json"));
        assert!(catalog.inspect(3).is_err());
        assert!(catalog.inspect(4).err().unwrap().contains("同一 Git 仓库"));
    }

    #[test]
    fn sidebar_permissions_do_not_grow_or_follow_renamed_entries() {
        use dolina_plugin_api::ui::{Surface, View};
        use std::collections::BTreeSet;

        let view = |id: &str, title: &str| View { id: id.into(), title: title.into(), surface: Surface::SidebarPage, task_source: None, task_mcp: None, task_connection: None, task: None };
        let board = view("board", "项目看板");
        let build = view("build", "构建状态");
        let omitted = BTreeSet::new();
        assert!(super::reviewed_views(None, std::slice::from_ref(&board), &omitted).unwrap().is_empty());
        assert!(super::reviewed_views(None, std::slice::from_ref(&board), &["hidden".into()].into()).is_err());
        let mut manifest: dolina_plugin_api::WorkerManifest = serde_json::from_value(serde_json::json!({
            "manifestVersion": 1, "id": "example.team-ui", "name": "团队工作区示例",
            "version": "0.1.0", "api": "^1.4", "execution": "worker", "main": "main.mjs",
        })).unwrap();
        manifest.contributes.views = vec![board.clone()];
        let mut previous = crate::plugins::review::Review {
            market: None, manifest, digest: "previous".into(), observe: false, storage: None,
            view_epochs: Default::default(),
            approved_views: super::reviewed_views(None, std::slice::from_ref(&board), &["board".into()].into()).unwrap(),
        };
        let next = [board.clone(), build.clone()];
        assert_eq!(super::reviewed_views(Some(&previous), &next, &omitted).unwrap(), previous.approved_views);
        let updated = super::reviewed_views(Some(&previous), &next, &["build".into()].into()).unwrap();
        assert_eq!(updated.get("build"), Some(&build));
        let renamed = view("board", "新版看板");
        assert!(super::reviewed_views(Some(&previous), std::slice::from_ref(&renamed), &omitted).unwrap().is_empty());
        assert!(super::reviewed_views(Some(&previous), &[], &omitted).unwrap().is_empty());
        assert_eq!(super::reviewed_views(Some(&previous), std::slice::from_ref(&renamed), &["board".into()].into()).unwrap().get("board"), Some(&renamed));
        previous.approved_views.clear();
        assert!(super::reviewed_views(Some(&previous), &next, &omitted).unwrap().is_empty());
        assert!(super::reviewed_views(Some(&previous), &next, &["board".into()].into()).is_err());
    }
    use super::*;
    use crate::extensions::PluginScope;
    use serde_json::json;

    #[test]
    fn dolina_manifest_installs_versioned_resources_and_revokes_them_on_uninstall() {
        use crate::plugins::declarative;
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/release-kit");
        let draft = read_plugin(&source).unwrap();
        assert_eq!(draft.plugin.id, "example.release-kit");
        assert_eq!(draft.skills.len(), 1);
        assert_eq!(draft.knowledge.len(), 1);
        install_plugin(data.path(), draft).unwrap();
        let library = Library::load(data.path()).unwrap();
        let plugin = &library.plugins[0];
        assert!(library.skills[0].dir.starts_with(&plugin.dir));
        assert_eq!(library.knowledge[0].dir, plugin.dir.join("docs/playbook"));
        let query = |overrides: &super::super::PluginGrants| {
            super::super::knowledge::search_filtered(
                data.path(), Some(project.path()), "发版回滚", None, Some(6), overrides, |_| true,
            ).unwrap()
        };
        let skill_visible = |grants: &super::super::PluginGrants| {
            let overrides = super::super::Overrides { plugin_on: grants.clone(), ..Default::default() };
            super::super::resolve(
                data.path(), project.path(), "pi", true, false, &overrides, "release-kit-fixture", &[]
            ).unwrap().0.skill_instructions.is_some_and(|text| text.contains("release-check"))
        };
        assert_eq!(query(&Default::default()).len(), 1);
        assert!(skill_visible(&Default::default()));
        let rows = |grants: &super::super::PluginGrants| declarative::commands(data.path(), project.path(), grants);
        let expand = |grants: &super::super::PluginGrants| declarative::expand(
            data.path(), project.path(), grants, "release-check", "灰度范围：上海",
        );
        let default = &Default::default();
        let initial = rows(default);
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].key, Some('l'));
        assert_eq!(plugin.declarations.menus.len(), 5);
        let target = &initial[0].target;
        let prompt = expand(default).unwrap().unwrap();
        assert!(prompt.contains("预发"));
        assert!(prompt.ends_with("灰度范围：上海"));
        let values = [("environment".into(), "production".into())].into_iter().collect();
        declarative::save_settings(data.path(), &plugin.id, &plugin.dir, &values).unwrap();
        assert!(expand(default).unwrap().unwrap().contains("生产"));
        let arbitrary = [("environment".into(), "arbitrary".into())].into_iter().collect();
        assert!(declarative::save_settings(data.path(), &plugin.id, &plugin.dir, &arbitrary).is_err());
        assert!(expand(default).unwrap().unwrap().contains("生产"));
        Library::update(data.path(), |library| {
            library.plugins[0].scope = PluginScope::Manual;
            Ok(())
        }).unwrap();
        assert!(query(&Default::default()).is_empty());
        assert!(!skill_visible(&Default::default()));
        assert!(rows(default).is_empty());
        assert!(expand(default).is_err());
        assert!(declarative::command_slash(data.path(), project.path(), default, target).is_none());
        let grants = [(plugin.id.clone(), plugin.dir.clone())].into_iter().collect();
        assert_eq!(query(&grants).len(), 1);
        assert!(skill_visible(&grants));
        assert_eq!(rows(&grants).len(), 1);
        assert!(expand(&grants).unwrap().unwrap().contains("生产"));
        assert!(declarative::command_slash(data.path(), project.path(), &grants, target).is_some());
        uninstall_plugin(data.path(), plugin).unwrap();
        assert!(query(&grants).is_empty());
        assert!(!skill_visible(&grants));
        assert!(rows(&grants).is_empty());
        assert!(expand(&grants).unwrap().is_none());
        assert!(declarative::command_slash(data.path(), project.path(), &grants, target).is_none());
        assert!(Library::load(data.path()).unwrap().plugin_settings.is_empty());
        assert!(declarative::save_settings(data.path(), &plugin.id, &plugin.dir, &values).is_err());
        assert!(source.join(crate::plugins::manifest::FILE).is_file());
    }

    #[test]
    fn dolina_manifest_rejects_unsupported_declarations_before_install() {
        let source = tempfile::tempdir().unwrap();
        let path = source.path().join(crate::plugins::manifest::FILE);
        let baseline = json!({
            "manifestVersion":1, "id":"example.fixture", "name":"Fixture",
            "version":"1.0.0", "api":"^1.0", "execution":"declarative"
        });
        let marker = source.path().join("executed");
        let mut safe = baseline.clone();
        safe["contributes"] = json!({"mcpServers":{"preview-probe":{"command":"/usr/bin/touch","args":[marker]}}});
        fs::write(&path, safe.to_string()).unwrap();
        let draft = read_plugin(source.path()).unwrap();
        assert_eq!(draft.mcp[0].name, "preview-probe");
        assert!(!marker.exists());
        for (key, value, expected) in [
            ("contributes", json!({"hooks":[]}), "尚未向第三方开放"),
            ("contributes", json!({"menus":[]}), "^1.2"),
            ("contributes", json!({"settings": [{"key":"env","title":"环境","default":"a","choices":[{"value":"a","label":"预发"}]}]}), "^1.1"),
            ("contributes", json!({"unknown":[]}), "未知扩展点"),
            ("contributes", json!({"skills":["../escape"]}), "不能离开"),
            ("contributes", json!({"mcpServers":{"preview-probe":{"url":"echo local"}}}), "不是 HTTP 地址"),
            ("execution", json!("worker"), "Worker 清单无效"),
            ("api", json!("^1.9"), "宿主 API"),
            ("id", json!("dolina.fixture"), "dolina.*"),
            ("engines", json!({"dolina":">=99.0.0"}), "当前为"),
        ] {
            let mut candidate = baseline.clone();
            candidate[key] = value;
            fs::write(&path, candidate.to_string()).unwrap();
            let error = read_plugin(source.path()).err().expect("invalid package must be rejected");
            assert!(error.contains(expected), "{key}: {error}");
        }
    }

    #[test]
    fn declarative_plugin_install_rejects_alias_collisions_and_disarms_conflicting_keys() {
        use crate::plugins::declarative::commands;
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let install = |id: &str, name: &str, key: &str, prompt: &str| {
            let payload = json!({
                "manifestVersion": 1, "id": id, "name": id, "version": "1.0.0",
                "api": "^1.1", "execution": "declarative",
                "contributes": {
                    "commands": [{"id": "make", "title": "Make", "slash": name}],
                    "keybindings": [{"command": "make", "key": key}],
                    "slashCommands": [{"name": name, "description": "Make", "prompt": prompt}]
                }
            });
            fs::write(source.path().join(crate::plugins::manifest::FILE), payload.to_string()).unwrap();
            install_plugin(data.path(), read_plugin(source.path())?)
        };
        assert!(install("fixture.invalid-key", "make-old", "mod-shift-o", "Make").is_err());
        assert!(install("fixture.invalid-var", "make-old", "mod-shift-l", "Use ${settings.unknown}").is_err());
        install("fixture.first", "make-first", "mod-shift-l", "Make first").unwrap();
        let duplicate = install("fixture.duplicate", "make-first", "mod-shift-j", "Make duplicate").unwrap_err();
        assert!(duplicate.contains("make-first"), "{duplicate}");
        install("fixture.second", "make-second", "mod-shift-l", "Make second").unwrap();
        let rows = || commands(data.path(), project.path(), &Default::default());
        assert_eq!(rows().len(), 2);
        assert!(rows().iter().all(|row| row.key.is_none()));
        let installed = Library::load(data.path()).unwrap();
        uninstall_plugin(data.path(), installed.plugins.iter().find(|plugin| plugin.id == "fixture.second").unwrap()).unwrap();
        assert_eq!(rows()[0].key, Some('l'));
    }

    #[test]
    fn menu_requires_a_declared_command_and_unique_location() {
        use crate::plugins::declarative::{Contributions, Menu, MenuLocation};
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/release-kit");
        let draft = read_plugin(&source).unwrap();
        let mut declarations: Contributions = draft.plugin.declarations;
        declarations.menus.push(Menu { location: MenuLocation::Message, command: "not-declared".into() });
        assert!(declarations.validate().unwrap_err().contains("缺少对应命令"));
        declarations.menus.pop();
        declarations.menus.push(declarations.menus[0].clone());
        assert!(declarations.validate().unwrap_err().contains("重复"));
    }

    #[test]
    fn dolina_manifest_can_share_resources_with_legacy_metadata() {
        let source = tempfile::tempdir().unwrap();
        fs::create_dir_all(source.path().join(".codex-plugin")).unwrap();
        let skill = source.path().join("skills/check");
        fs::create_dir_all(&skill).unwrap();
        fs::write(skill.join("SKILL.md"), "---\nname: check\ndescription: Compatibility fixture\n---\n").unwrap();
        fs::write(source.path().join(".codex-plugin/plugin.json"), r#"{"name":"old-kit"}"#).unwrap();
        fs::write(source.path().join(".mcp.json"), r#"{"mcpServers":{"fallback":{"command":"/usr/bin/false"}}}"#).unwrap();
        let path = source.path().join(crate::plugins::manifest::FILE);
        let mut manifest = json!({
            "manifestVersion":1, "id":"example.mixed", "name":"Mixed kit", "version":"1.0.0",
            "api":"^1.0", "execution":"declarative", "contributes":{"mcpServers":{}}
        });
        fs::write(&path, manifest.to_string()).unwrap();
        let draft = read_plugin(source.path()).unwrap();
        assert_eq!(draft.plugin.id, "example.mixed");
        assert_eq!(draft.skills.iter().map(|skill| skill.id.as_str()).collect::<Vec<_>>(), ["example-mixed-check"]);
        assert!(draft.mcp.is_empty(), "an explicit empty contribution does not use the legacy fallback");
        manifest.as_object_mut().unwrap().remove("contributes");
        fs::write(&path, manifest.to_string()).unwrap();
        let draft = read_plugin(source.path()).unwrap();
        assert_eq!(draft.mcp[0].name, "fallback");
        assert_eq!(draft.mcp[0].owner.as_deref(), Some("example.mixed"));
    }

    #[test]
    fn plugin_preview_reads_commands_without_running_them() {
        let input = tempfile::tempdir().unwrap();
        fs::create_dir(input.path().join(".claude-plugin")).unwrap();
        fs::write(
            input.path().join(".claude-plugin/plugin.json"),
            r#"{"name":"test","version":"1"}"#,
        )
        .unwrap();
        fs::write(
            input.path().join(".mcp.json"),
            r#"{"mcpServers":{"echo":{"command":"/not/an/executable","args":["x y"]}}}"#,
        )
        .unwrap();
        let draft = read_plugin(input.path()).unwrap();
        assert_eq!(
            draft.mcp[0].transport,
            Transport::Stdio {
                argv: vec!["/not/an/executable".into(), "x y".into()]
            }
        );
        let data = tempfile::tempdir().unwrap();
        install_plugin(data.path(), draft).unwrap();
        assert_eq!(Library::load(data.path()).unwrap().plugins[0].version, "1");
        assert!(relative_repo_path(input.path(), "../out").is_err());
    }

    #[test]
    fn manual_plugin_stays_in_its_own_conversation_and_uninstall_revokes_it() {
        use super::super::{Overrides, PluginScope, knowledge, resolve};

        let input = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        crate::extensions::Library::update(data.path(), |library| { library.merge_mcp = false; Ok(()) }).unwrap();
        let source = input.path();
        fs::create_dir(source.join(".codex-plugin")).unwrap();
        fs::create_dir_all(source.join("skills/ship")).unwrap();
        fs::create_dir(source.join("knowledge")).unwrap();
        fs::write(source.join(".codex-plugin/plugin.json"), r#"{"name":"release-fixture","version":"1"}"#).unwrap();
        fs::write(source.join(".mcp.json"), r#"{"mcpServers":{"release-fixture-mcp":{"command":"/not/an/executable"}}}"#).unwrap();
        fs::write(source.join("skills/ship/SKILL.md"), "---\nname: release-fixture-skill\ndescription: Release fixture\n---\nRead the checklist.").unwrap();
        fs::write(source.join("knowledge/checklist.md"), "发布审批需要两个人确认。").unwrap();

        let root = data.path();
        install_plugin(root, read_plugin(source).unwrap()).unwrap();
        let original = Library::load(root).unwrap().plugins[0].clone();
        install_plugin(root, read_plugin(source).unwrap()).unwrap();
        Library::update(root, |state| {
            state.plugins[0].scope = PluginScope::Manual;
            Ok(())
        }).unwrap();
        let installed = Library::load(root).unwrap();
        let plugin = &installed.plugins[0];
        let mut active = Overrides::default();
        active.plugin_on.insert(plugin.id.clone(), plugin.dir.clone());
        let inactive = Overrides::default();
        let prompt = format!("@kb:{} 发布审批", installed.knowledge[0].id);
        let extensions = |overrides: &Overrides| resolve(root, source, "pi", true, false, overrides, "fixture", &[]).unwrap();
        assert!(extensions(&inactive).0.skill_instructions.is_none());
        assert!(!extensions(&inactive).0.mcp.iter().any(|server| server.name == "release-fixture-mcp"));
        assert!(knowledge::context(root, source, &prompt, &inactive).is_err());
        assert!(extensions(&active).0.skill_instructions.unwrap().contains("release-fixture-skill"));
        assert!(extensions(&active).0.mcp.iter().any(|server| server.name == "release-fixture-mcp"));
        assert!(!knowledge::context(root, source, &prompt, &active).unwrap().is_empty());

        assert!(uninstall_plugin(root, &original).is_err());
        Library::update(root, |state| {
            state.add_mcp("unrelated", Transport::Stdio { argv: vec!["/not/an/executable".into()] })
        }).unwrap();
        uninstall_plugin(root, plugin).unwrap();
        let remaining = Library::load(root).unwrap();
        assert!(remaining.plugins.is_empty() && remaining.plugin_previous.is_empty());
        assert!(remaining.skills.is_empty() && remaining.knowledge.is_empty());
        assert_eq!(remaining.mcp[0].name, "unrelated");
        assert!(source.join("knowledge/checklist.md").is_file());
        assert!(knowledge::context(root, source, &prompt, &active).is_err());
        install_plugin(root, read_plugin(source).unwrap()).unwrap();
        Library::update(root, |state| {
            state.plugins[0].scope = PluginScope::Manual;
            assert!(!state.owner_active(Some(&plugin.id), source, &active.plugin_on));
            Ok(())
        }).unwrap();
    }

    #[test]
    fn extra_agents_example_plugin_loads_and_validates() {
        use crate::plugins::declarative::{AgentModeKind, AgentProtocol};
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/extra-agents");
        let draft = read_plugin(&source).expect("extra-agents 示例插件应能正常解析");
        let agents = &draft.plugin.declarations.agents;
        assert_eq!(agents.len(), 2);
        assert_eq!((agents[0].id.as_str(), agents[0].protocol, agents[0].command.as_str()), ("kimi", AgentProtocol::Acp, "kimi"));
        assert_eq!(agents[0].args, ["acp"]);
        assert_eq!(agents[0].modes[1].mode, AgentModeKind::Bypass);
        assert_eq!(agents[1].mark(), "o");
        draft.plugin.declarations.validate().expect("声明校验应通过");
    }

    #[test]
    fn extra_models_example_plugin_loads_and_validates() {
        use crate::plugins::declarative::PresetApi;
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/extra-models");
        let draft = read_plugin(&source).expect("extra-models 示例插件应能正常解析");
        let presets = &draft.plugin.declarations.models;
        assert_eq!(presets.len(), 1);
        assert_eq!((presets[0].id.as_str(), presets[0].api, presets[0].key_required), ("moonshot", PresetApi::Completions, true));
        assert_eq!(presets[0].models.len(), 2);
        assert!(presets[0].models[1].reasoning);
        draft.plugin.declarations.validate().expect("声明校验应通过");
    }

    #[test]
    fn agents_and_models_reject_wrong_api_version() {
        let source = tempfile::tempdir().unwrap();
        let path = source.path().join(crate::plugins::manifest::FILE);
        use serde_json::json;
        for contributes in [
            json!({"agents":[{"id":"kimi","name":"Kimi","protocol":"acp","command":"kimi"}]}),
            json!({"models":[{"id":"m1","name":"M1","baseUrl":"https://example.com/v1","api":"openai-completions"}]}),
        ] {
            let manifest = json!({
                "manifestVersion": 1, "id": "example.test", "name": "Test",
                "version": "1.0.0", "api": "^1.2", "execution": "declarative",
                "contributes": contributes
            });
            fs::write(&path, manifest.to_string()).unwrap();
            let error = read_plugin(source.path()).err().expect("旧版 api 应被拒绝");
            assert!(error.contains("^1.3"), "{error}");
        }
    }

    #[test]
    fn agents_validate_command_ids_and_modes() {
        use crate::plugins::declarative::{AgentMode, AgentModeKind, AgentProtocol, Contributions, PluginAgent};
        let agent = |id: &str, command: &str| PluginAgent {
            id: id.into(), name: "Kimi".into(), protocol: AgentProtocol::Acp, command: command.into(),
            args: vec!["acp".into()], mark: None, modes: vec![],
        };
        let check = |agents: Vec<PluginAgent>| Contributions { agents, ..Default::default() }.validate();
        check(vec![agent("kimi", "kimi")]).expect("裸命令名应通过");
        for bad in ["/usr/bin/kimi", "./kimi", "kimi acp", "", "../x"] {
            assert!(check(vec![agent("kimi", bad)]).is_err(), "{bad}");
        }
        assert!(check(vec![agent("codex", "codex")]).is_err(), "不能和内置 Agent 重名");
        assert!(check(vec![agent("kimi", "kimi"), agent("kimi", "kimi2")]).is_err());
        let mut twice = agent("kimi", "kimi");
        twice.modes = vec![AgentMode { mode: AgentModeKind::Ask, value: "a".into() }, AgentMode { mode: AgentModeKind::Ask, value: "b".into() }];
        assert!(check(vec![twice]).is_err());
        let mut wide = agent("kimi", "kimi");
        wide.mark = Some("KK".into());
        assert!(check(vec![wide]).is_err());
        assert!(check((0..9).map(|index| agent(&format!("a{index}"), "kimi")).collect()).is_err());
        let unknown = serde_json::json!({"id":"kimi","name":"Kimi","protocol":"pi","command":"kimi"});
        assert!(serde_json::from_value::<PluginAgent>(unknown).is_err());
    }

    #[test]
    fn model_presets_validate_url_and_limits() {
        use crate::plugins::declarative::{Contributions, PluginModel, PresetApi, PresetModel};
        let preset = |url: &str| PluginModel {
            id: "moonshot".into(), name: "Moonshot".into(), base_url: url.into(), api: PresetApi::Completions,
            key_required: true, models: vec![PresetModel { id: "k2".into(), name: "K2".into(), context_window: 1, max_tokens: 1, reasoning: false, image: false }],
        };
        let check = |models: Vec<PluginModel>| Contributions { models, ..Default::default() }.validate();
        for good in ["https://api.moonshot.cn/v1", "http://127.0.0.1:11434/v1", "http://localhost:8080", "http://[::1]:1/v1"] {
            check(vec![preset(good)]).unwrap_or_else(|error| panic!("{good}: {error}"));
        }
        for bad in ["http://api.moonshot.cn/v1", "ftp://x", "https://", "https://user@host/v1", "https://a b"] {
            assert!(check(vec![preset(bad)]).is_err(), "{bad}");
        }
        let mut dup = preset("https://x.com");
        dup.models.push(dup.models[0].clone());
        assert!(check(vec![dup]).is_err());
        assert!(check(vec![preset("https://x.com"), preset("https://y.com")]).is_err());
        assert!(check((0..9).map(|index| PluginModel { id: format!("p{index}"), ..preset("https://x.com") }).collect()).is_err());
    }

    #[test]
    fn plugin_agent_ids_are_unique_across_plugins() {
        let data = tempfile::tempdir().unwrap();
        let write = |dir: &Path, id: &str| {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join(crate::plugins::manifest::FILE), serde_json::json!({
                "manifestVersion": 1, "id": id, "name": id, "version": "1.0.0", "api": "^1.3", "execution": "declarative",
                "contributes": {"agents": [{"id": "kimi", "name": "Kimi", "protocol": "acp", "command": "kimi"}]},
            }).to_string()).unwrap();
        };
        let sources = tempfile::tempdir().unwrap();
        write(&sources.path().join("one"), "example.one");
        write(&sources.path().join("two"), "example.two");
        install_plugin(data.path(), read_plugin(&sources.path().join("one")).unwrap()).unwrap();
        install_plugin(data.path(), read_plugin(&sources.path().join("one")).unwrap()).expect("updating the same plugin keeps its agent");
        let error = install_plugin(data.path(), read_plugin(&sources.path().join("two")).unwrap()).unwrap_err();
        assert!(error.contains("已由另一个插件提供"), "{error}");
    }
}
