use super::{Result, canonical, err, read_json, write_json};
use agent_core::{ConversationId, ConversationMeta, ExtensionSet, PermissionMode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[cfg(test)]
#[path = "instruction_tests.rs"]
mod tests;

pub(crate) const INTERACTION: &str = include_str!("prompts/interaction.md");
pub(crate) const EXECUTION: &str = concat!(
    include_str!("prompts/interaction.md"),
    include_str!("prompts/execution.md"),
    include_str!("prompts/diagnosis.md")
);
pub(crate) const BASE: &str = concat!(
    include_str!("prompts/base.md"),
    include_str!("prompts/interaction.md"),
    include_str!("prompts/execution.md"),
    include_str!("prompts/diagnosis.md")
);
pub(crate) const ENGINES: &[(&str, &str, &str)] = &[
    ("pi", "pi", include_str!("prompts/pi.md")),
    ("codex", "Codex", include_str!("prompts/codex.md")),
    ("claude", "Claude Code", include_str!("prompts/claude.md")),
    (
        "opencode",
        "OpenCode",
        "先确认当前模式允许的操作和已启用的工具。规划期间只调查和整理方案，获准执行后再修改文件。",
    ),
    ("acp", "其他 ACP 引擎", include_str!("prompts/acp.md")),
];
pub(crate) const TASKS: &[(&str, &str)] = &[
    ("编程开发", include_str!("prompts/coding.md")),
    ("方案设计", include_str!("prompts/design.md")),
    ("代码审查", include_str!("prompts/review.md")),
    ("问题排查", include_str!("prompts/diagnosis.md")),
    ("计划模式", include_str!("prompts/plan.md")),
    ("多智能体协作", include_str!("prompts/crew.md")),
    ("自动化", include_str!("prompts/automation.md")),
];
pub(crate) const VERSION: &str = "v1.3";
pub(crate) const SOURCES: [&str; 7] = [
    "基础指令",
    "引擎适配指令",
    "运行环境",
    "任务专项指令",
    "全局指令",
    "项目指令",
    "扩展指令",
];

pub(crate) fn supported(agent: &str) -> bool {
    matches!(agent, "pi" | "codex" | "claude")
}

pub(crate) fn tokens(text: &str) -> usize {
    text.chars()
        .map(|c| if c.is_ascii() { 1usize } else { 4 })
        .sum::<usize>()
        .div_ceil(4)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Preference {
    schema: u8,
    pub revision: u64,
    pub text: String,
    updated_at: u64,
}

fn location(root: &Path, project: Option<&Path>, create: bool) -> Result<Option<PathBuf>> {
    let dir = root.join("instructions");
    let Some(project) = project else {
        return Ok(Some(dir.join("global.json")));
    };
    let registry = dir.join("projects.json");
    let mut ids: BTreeMap<PathBuf, Uuid> = read_json(&registry)?.unwrap_or_default();
    let key = canonical(project);
    let previous = || {
        let projects = crate::store::load_projects_at(&root.join("projects.json")).ok()?;
        // The project list preserves the user's path, including symlinks (e.g. /tmp on macOS).
        let owner = crate::store::owning_project(&projects, project)
            .or_else(|| projects.iter().find(|p| canonical(&p.cwd) == key))?;
        std::iter::once(&owner.cwd)
            .chain(&owner.config.previous_roots)
            .find_map(|path| ids.get(&canonical(path)).copied())
    };
    let id = match ids.get(&key).copied().or_else(previous) {
        Some(id) => id,
        None if create => Uuid::new_v4(),
        None => return Ok(None),
    };
    if create && ids.get(&key) != Some(&id) {
        ids.insert(key, id);
        write_json(&registry, &ids)?;
    }
    Ok(Some(dir.join("projects").join(format!("{id}.json"))))
}

pub(crate) fn read(root: &Path, project: Option<&Path>) -> Result<Preference> {
    let Some(path) = location(root, project, false)? else {
        return Ok(Preference::default());
    };
    match read_json::<Preference>(&path)? {
        Some(pref) if pref.schema == 1 => Ok(pref),
        Some(_) => Err("指令版本不受支持".into()),
        None => Ok(Preference::default()),
    }
}

pub(crate) fn save(root: &Path, project: Option<&Path>, revision: u64, text: &str) -> Result<Preference> {
    let dir = root.join("instructions");
    std::fs::create_dir_all(&dir).map_err(err)?;
    let lock = std::fs::File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.join(".lock"))
        .map_err(err)?;
    lock.try_lock().map_err(|_| "正在保存指令，请稍后再试".to_string())?;
    let current = read(root, project)?;
    if current.revision != revision {
        return Err("指令已在其他窗口修改。请先复制草稿，再点撤销更改读取最新内容".into());
    }
    let text = text.trim();
    if text.len() > 32768 || text.contains('\0') {
        return Err("指令包含空字符或超过 32 KiB，请精简后重试".into());
    }
    let pref = Preference {
        schema: 1,
        revision: revision.checked_add(1).ok_or("版本超出范围")?,
        text: text.into(),
        updated_at: agent_core::now_ms(),
    };
    write_json(&location(root, project, true)?.ok_or("找不到所属项目")?, &pref)?;
    Ok(pref)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) enum Delivery {
    Pending,
    Sent,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Source {
    id: String,
    role: String,
    version: String,
    sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    schema: u8,
    version: String,
    pub agent: String,
    pub parts: [String; 7],
    sources: Vec<Source>,
    revisions: [u64; 2],
    pub delivery: Delivery,
    pub task: String,
    pub at: u64,
    hash: String,
}

pub(crate) fn eligible(agent: &str, linked: bool, record: Option<&ConversationMeta>) -> bool {
    supported(agent) && ordinary_chat(linked, record)
}

pub(crate) fn execution_chat(linked:bool, record:Option<&ConversationMeta>) -> bool {
    !linked && record.is_none_or(|r|r.group.is_none() && r.automation.is_none() && r.from_group.is_none())
}

pub(crate) fn ordinary_chat(linked: bool, record: Option<&ConversationMeta>) -> bool {
    execution_chat(linked,record) && record.is_none_or(|r|r.handoffs.is_empty())
}

impl Snapshot {
    pub(crate) fn build(
        root: &Path,
        agent: &str,
        project: Option<&Path>,
        mode: PermissionMode,
        extensions: &ExtensionSet,
    ) -> Result<Self> {
        if !supported(agent) {
            return Err("引擎不支持".into());
        }
        let global = read(root, None)?;
        let local = project
            .map(|path| read(root, Some(path)))
            .transpose()?
            .unwrap_or_default();
        let engine = ENGINES.iter().find(|row| row.0 == agent).ok_or("引擎不支持")?;
        let runtime = serde_json::json!({"agent":agent,"os":std::env::consts::OS,"arch":std::env::consts::ARCH,
            "workspace":if project.is_some(){"project"}else{"chat"}});
        let extension = [
            extensions.instructions.as_deref(),
            extensions.skill_instructions.as_deref().filter(|_| agent != "claude"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n\n");
        let (task, task_text) = if mode == PermissionMode::Plan {
            (
                TASKS[4].0,
                "仅在计划模式下遵循下列要求。\n".to_string() + TASKS[4].1.trim(),
            )
        } else {
            ("", String::new())
        };
        Ok(Self {
            schema: 1,
            version: VERSION.into(),
            agent: agent.into(),
            sources: Vec::new(),
            parts: [
                BASE.trim().into(),
                engine.2.trim().into(),
                runtime.to_string(),
                task_text,
                global.text,
                local.text,
                extension,
            ],
            revisions: [global.revision, local.revision],
            delivery: Delivery::Pending,
            task: task.into(),
            at: agent_core::now_ms(),
            hash: String::new(),
        })
    }

    pub(crate) fn apply(&self, ext: &mut ExtensionSet, fresh: bool) {
        ext.runtime_search = !self.parts[0].is_empty() && ((matches!(self.version.as_str(), VERSION | "v1.2") && supported(&self.agent))
            || (self.agent == "pi" && self.version == "v1.1"));
        let mut parts: Vec<&str> = self.parts[..4]
            .iter()
            .map(String::as_str)
            .filter(|text| !text.is_empty())
            .collect();
        if let Some(plugin) = ext.instructions.as_deref().filter(|p| !p.is_empty()) {
            parts.push(plugin);
        }
        ext.instructions = (!parts.is_empty()).then(|| parts.join("\n\n"));
        if (fresh || self.agent == "pi") && self.parts[4..6].iter().any(|s| !s.is_empty()) {
            let preferences = serde_json::json!({
                "global":self.parts[4],"project":self.parts[5],
                "scope":"项目偏好比全局偏好更具体，冲突时优先采用项目偏好。"
            });
            ext.user_preferences = Some(format!("{}{preferences}", agent_core::PREFERENCE_HEADER));
        }
    }

    fn digest(&self) -> String {
        let payload = serde_json::to_vec(&(
            &self.version,
            &self.agent,
            &self.parts,
            &self.sources,
            &self.revisions,
            &self.delivery,
            &self.task,
            self.at,
        ))
        .unwrap();
        format!("{:x}", Sha256::digest(payload))
    }

    pub(crate) fn store(&mut self, root: &Path, id: ConversationId, delivery: Delivery) -> Result<()> {
        self.delivery = delivery;
        // Record the final selection after adapter fallback. Native engine configuration is excluded.
        let ids = ["base", "engine", "runtime", "task", "global", "project", "extensions"];
        self.sources = self
            .parts
            .iter()
            .enumerate()
            .filter(|(_, text)| !text.is_empty())
            .map(|(i, text)| {
                let role = match i {
                    4 | 5 => "user",
                    _ if self.agent == "codex" => "developer",
                    _ => "system",
                };
                let version = match i {
                    4 | 5 => self.revisions[i - 4].to_string(),
                    _ => self.version.clone(),
                };
                Source {
                    id: ids[i].into(),
                    role: role.into(),
                    version,
                    sha256: format!("{:x}", Sha256::digest(text.as_bytes())),
                }
            })
            .collect();
        self.hash = self.digest();
        write_json(&snapshot_path(root, id), self)
    }
}

fn snapshot_path(root: &Path, id: ConversationId) -> PathBuf {
    root.join("conversations")
        .join(id.to_string())
        .join("instructions.json")
}

pub(crate) fn load(root: &Path, id: ConversationId) -> Result<Option<Snapshot>> {
    let Some(snapshot) = read_json::<Snapshot>(&snapshot_path(root, id))? else {
        return Ok(None);
    };
    if snapshot.schema != 1 || snapshot.hash != snapshot.digest() {
        return Err("对话指令记录损坏或版本不受支持".into());
    }
    Ok(Some(snapshot))
}

/// The store only rolls back metadata. Do not leave private preferences in an orphaned folder.
pub(crate) fn discard_unsent(root: &Path, id: ConversationId) {
    let path = snapshot_path(root, id);
    if std::fs::remove_file(&path).is_ok() && let Some(directory) = path.parent() {
        let _ = std::fs::remove_dir(directory);
    }
}

pub(crate) fn inherit(root: &Path, record: &ConversationMeta) -> Result<()> {
    if let Some(source) = record.fork_origin.as_ref().and_then(|origin| origin.source)
        && let Some(mut snap) = load(root, source)?
        && snap.delivery == Delivery::Sent
        && snap.agent == record.agent
    {
        snap.store(root, record.id, Delivery::Sent)?;
    }
    Ok(())
}
