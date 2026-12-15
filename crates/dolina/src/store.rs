//! Reads pi's session files directly, so browsing history needs no pi process.
//!
//! Layout: `<sessions dir>/--<encoded cwd>--/<timestamp>_<id>.jsonl`. The first
//! line is the session header. Entries form a tree through `id`/`parentId`, and
//! the last appended entry is the current leaf.

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use agent_core::{AgentAdapter as _, ConversationId, ConversationMeta, ConversationStore, NativeResume};
use agent_pi::AgentMessage;
use serde::{Deserialize, Serialize};

/// How many of the most recent session files get their titles read at startup.
const MAX_INDEXED_SESSIONS: usize = 300;
/// Titles come from the first user message, which is near the top of the file.
const TITLE_SCAN_LINES: usize = 40;

#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub cwd: PathBuf,
    pub title: String,
    pub modified: SystemTime,
    pub record: Option<ConversationMeta>,
    pub resume: Option<NativeResume>,
    created_at: u64,
}

impl SessionSummary {
    pub fn from_record(record: ConversationMeta) -> Self {
        let modified = SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::from_millis(record.updated_at))
            .unwrap_or(SystemTime::UNIX_EPOCH);
        Self { cwd: record.cwd.clone(), title: record.display_title().to_owned(), modified,
            resume: record.resume.clone(), created_at: record.created_at, record: Some(record) }
    }

    pub fn legacy(cwd: PathBuf, title: String, modified: SystemTime, resume: NativeResume) -> Self {
        Self { cwd, title, modified, resume: Some(resume), created_at: unix_ms(modified), record: None }
    }

    pub fn id(&self) -> Option<ConversationId> {
        self.record.as_ref().map(|record| record.id)
    }

    pub fn archived(&self) -> bool { self.record.as_ref().and_then(ConversationMeta::archived_at).is_some() }

    pub fn path(&self) -> Option<&Path> {
        self.resume.as_ref().and_then(NativeResume::path)
    }

    pub fn agent(&self) -> &str {
        self.record.as_ref().map_or(agent_pi::PI.descriptor().id, |record| &record.agent)
    }

    pub fn matches(&self, id: Option<ConversationId>, agent: &str, resume: Option<&NativeResume>) -> bool {
        if self.id().zip(id).is_some_and(|(a, b)| a == b) {
            return true;
        }
        self.agent() == agent && self.resume.as_ref().zip(resume).is_some_and(|(a, b)| a.same_session(b))
    }

    pub fn same_conversation(&self, other: &Self) -> bool {
        self.matches(other.id(), other.agent(), other.resume.as_ref())
    }
}

#[derive(Debug, Clone)]
pub struct Project {
    pub cwd: PathBuf,
    pub sessions: Vec<SessionSummary>,
    pub config: ProjectConfig,
}

impl Project {
    pub fn new(cwd: PathBuf) -> Self {
        Self { cwd, sessions: Vec::new(), config: ProjectConfig::default() }
    }

    pub fn name(&self) -> String {
        self.config.name.clone().unwrap_or_else(|| if self.cwd == chats_root() { "聊天".to_owned() } else { project_name(&self.cwd) })
    }

    pub fn directories(&self) -> Vec<PathBuf> {
        std::iter::once(self.cwd.clone()).chain(self.config.extra_dirs.iter().cloned()).collect()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectConfig {
    pub name: Option<String>,
    pub extra_dirs: Vec<PathBuf>,
    pub previous_roots: Vec<PathBuf>,
    pub pinned: bool,
    pub hidden: bool,
}

pub fn owning_project<'a>(projects: &'a [Project], cwd: &Path) -> Option<&'a Project> {
    let bucket = is_chat_dir(cwd).then(chats_root);
    let cwd = bucket.as_deref().unwrap_or(cwd);
    projects.iter().find(|p| p.cwd == cwd)
        .or_else(|| projects.iter().find(|p| p.config.previous_roots.iter().any(|root| root == cwd)))
}

pub fn load_projects_at(path: &Path) -> std::io::Result<Vec<Project>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let entries: Vec<(PathBuf, ProjectConfig)> = serde_json::from_reader(BufReader::new(file))?;
    Ok(entries.into_iter().map(|(cwd, config)| Project { cwd, config, sessions: Vec::new() }).collect())
}

pub fn save_projects_at(path: &Path, projects: &[Project]) -> std::io::Result<()> {
    // Don't overwrite a configuration we couldn't read.
    load_projects_at(path)?;
    let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(dir)?;
    let entries: Vec<_> = projects.iter()
        .filter(|p| p.config.name.is_some() || p.config.hidden || p.config.pinned
            || !p.config.extra_dirs.is_empty() || !p.config.previous_roots.is_empty())
        .map(|p| (&p.cwd, &p.config)).collect();
    let mut temporary = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(temporary.as_file_mut(), &entries)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}

pub fn project_name(cwd: &Path) -> String {
    cwd.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| cwd.display().to_string())
}

/// pi's config directory, honoring the same overrides pi does.
pub fn agent_dir() -> PathBuf {
    std::env::var_os("PI_CODING_AGENT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".pi").join("agent"))
}

pub fn sessions_dir() -> PathBuf {
    std::env::var_os("PI_CODING_AGENT_SESSION_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| agent_dir().join("sessions"))
}

pub fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

pub fn conversation_store() -> ConversationStore {
    ConversationStore::new(&crate::host::data_dir())
}

/// Chats without a project each run in their own empty folder under here.
pub fn chats_root() -> PathBuf {
    crate::host::data_dir().join("chats")
}

pub fn is_chat_dir(path: &Path) -> bool {
    is_chat_dir_in(&chats_root(), path)
}

fn is_chat_dir_in(root: &Path, path: &Path) -> bool {
    path.starts_with(root)
}

/// A fresh folder for a chat. It is created when the chat first sends.
pub fn new_chat_dir() -> PathBuf {
    chats_root().join(ConversationId::new_v4().to_string())
}

pub fn history_projects(configured: &[Project]) -> Vec<Project> {
    let import = std::env::var_os("DOLINA_IMPORT_PI_HISTORY").as_deref() == Some(std::ffi::OsStr::new("1"));
    let root = import.then(sessions_dir);
    indexed_projects(root.as_deref(), &conversation_store(), configured)
}

#[cfg(test)]
fn import_pi_projects_at(root: &Path, index: &ConversationStore, configured: &[Project]) -> Vec<Project> {
    indexed_projects(Some(root), index, configured)
}

fn indexed_projects(root: Option<&Path>, index: &ConversationStore, configured: &[Project]) -> Vec<Project> {
    let agent = agent_pi::PI.descriptor().id;
    let mut legacy: Vec<_> = root.into_iter().flat_map(scan_projects_at).flat_map(|p| p.sessions).collect();
    legacy.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.path().cmp(&b.path())));
    let mut records = match index.list() {
        Ok(list) => {
            for error in list.errors {
                log::warn!("cannot read {}: {}", error.path.display(), error.error);
            }
            list.conversations
        }
        Err(error) => {
            log::warn!("cannot list conversation index: {error}");
            Vec::new()
        }
    };
    let mut seen = HashSet::new();
    let mut fallback = Vec::new();
    for row in legacy {
        let Some(resume) = row.resume.as_ref() else { continue };
        let import_id = resume.import_id(agent);
        if !seen.insert(import_id) { continue; }
        if records.iter().any(|meta| meta.handoffs.iter().any(|stage| stage.from == agent
            && stage.resume.as_ref().is_some_and(|reference| reference.same_session(resume)))) { continue; }
        let existing = records.iter_mut().find(|meta| meta.agent == agent
            && meta.resume.as_ref().is_some_and(|reference| reference.same_session(resume)));
        if let Some(meta) = existing {
            if let Some(previous) = &meta.resume
                && previous.path() != resume.path()
                && agent_pi::PI.resume_argument(previous).is_ok()
            {
                // A scan can see copies of the same native ID. Do not
                // redirect a working recovery reference to a different file.
                continue;
            }
            let mut updated = meta.clone();
            updated.resume = Some(resume.clone());
            let modified = unix_ms(row.modified);
            if modified > updated.updated_at {
                updated.updated_at = modified;
                updated.title.clone_from(&row.title);
            }
            if updated != *meta {
                match index.update(&updated) {
                    Ok(()) => *meta = updated,
                    Err(error) => {
                        log::warn!("cannot update imported session {}: {error}", meta.id);
                        // Still use the native path found by this scan.
                        *meta = updated;
                    }
                }
            }
            continue;
        }
        let owner = owning_project(configured, &row.cwd).map_or(&row.cwd, |p| &p.cwd).clone();
        let mut meta = ConversationMeta::new(
            row.title.clone(), owner, row.cwd.clone(), agent.to_string(), row.created_at,
        );
        meta.id = import_id;
        meta.resume = Some(resume.clone());
        meta.updated_at = unix_ms(row.modified);
        match index.create(&meta) {
            Ok(()) => records.push(meta),
            Err(error) => {
                log::warn!("could not index Pi history {:?}: {error}", row.path());
                fallback.push(row);
            }
        }
    }
    let mut by_project: BTreeMap<PathBuf, Vec<SessionSummary>> = BTreeMap::new();
    let chats = index.root().parent().map(|data| data.join("chats"));
    for row in records.into_iter().filter(|meta| !meta.is_member()).map(SessionSummary::from_record).chain(fallback) {
        let key = row.record.as_ref().map_or(&row.cwd, |meta| &meta.project);
        let owner = match &chats {
            Some(root) if is_chat_dir_in(root, key) => root.clone(),
            _ => owning_project(configured, key).map_or(key, |p| &p.cwd).clone(),
        };
        by_project.entry(owner).or_default().push(row);
    }
    for rows in by_project.values_mut() {
        rows.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.id().cmp(&b.id())).then(a.path().cmp(&b.path())));
    }
    let mut projects: Vec<_> = by_project.into_iter()
        .map(|(cwd, sessions)| Project { sessions, ..Project::new(cwd) }).collect();
    projects.sort_by(|a, b| b.sessions[0].modified.cmp(&a.sessions[0].modified));
    projects
}

pub fn unix_ms(time: SystemTime) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}

fn scan_projects_at(root: &Path) -> Vec<Project> {
    let mut files: Vec<(PathBuf, SystemTime)> = Vec::new();
    let Ok(project_dirs) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut record = |entry: std::fs::DirEntry| {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "jsonl") && entry.file_type().is_ok_and(|t| t.is_file()) {
                let modified = entry.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
                files.push((path, modified));
            }
    };
    for entry in project_dirs.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            if let Ok(entries) = std::fs::read_dir(entry.path()) {
                entries.flatten().for_each(&mut record);
            }
        } else {
            record(entry);
        }
    }
    files.sort_by(|a, b| b.1.cmp(&a.1));
    files.truncate(MAX_INDEXED_SESSIONS);

    let mut by_cwd: BTreeMap<PathBuf, Vec<SessionSummary>> = BTreeMap::new();
    for (path, modified) in files {
        if let Some(summary) = read_summary(&path, modified) {
            by_cwd.entry(summary.cwd.clone()).or_default().push(summary);
        }
    }
    let mut projects: Vec<Project> = by_cwd
        .into_iter()
        .map(|(cwd, sessions)| Project { sessions, ..Project::new(cwd) })
        .collect();
    projects.sort_by(|a, b| b.sessions[0].modified.cmp(&a.sessions[0].modified));
    projects
}

#[derive(Deserialize)]
struct RawEntry {
    #[serde(rename = "type")]
    kind: String,
    id: Option<String>,
    timestamp: Option<String>,
    cwd: Option<PathBuf>,
    name: Option<String>,
    message: Option<serde_json::Value>,
}

/// Header cwd plus a title: the session name if set, else the first user message.
/// Sessions without any user message are skipped.
fn read_summary(path: &Path, modified: SystemTime) -> Option<SessionSummary> {
    let reader = BufReader::new(File::open(path).ok()?);
    let mut cwd = None;
    let mut native_id = None;
    let mut created_at = None;
    let mut title = None;
    let mut first_prompt = None;
    for line in reader.lines().take(TITLE_SCAN_LINES).map_while(Result::ok) {
        // Skip the large system-prompt lines without parsing them.
        let interesting = line.contains("\"type\":\"session\"")
            || line.contains("\"type\":\"session_info\"")
            || line.contains("\"role\":\"user\"");
        if !interesting {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<RawEntry>(&line) else {
            continue;
        };
        match entry.kind.as_str() {
            "session" => {
                cwd = entry.cwd.map(|cwd| cwd.canonicalize().unwrap_or(cwd));
                native_id = entry.id.filter(|id| !id.trim().is_empty());
                created_at = entry.timestamp
                    .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
                    .and_then(|time| u64::try_from(time.timestamp_millis()).ok());
            }
            "session_info" if entry.name.is_some() => {
                title = entry.name;
                break;
            }
            "message" if first_prompt.is_none() => {
                first_prompt = entry
                    .message
                    .and_then(|message| serde_json::from_value::<AgentMessage>(message).ok())
                    .filter(|message| message.role == "user")
                    .map(|message| first_line(&message.content.plain_text()));
            }
            _ => {}
        }
    }
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let resume = match native_id {
        Some(id) => NativeResume::Provider { id, path: Some(canonical) },
        None => NativeResume::File { path: canonical },
    };
    let mut summary = SessionSummary::legacy(cwd?, title.or(first_prompt)?, modified, resume);
    summary.created_at = created_at.unwrap_or_else(|| unix_ms(modified));
    Some(summary)
}

pub use agent_core::text::first_line;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_named_projects_without_chats_and_remembers_old_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("projects.json");
        let cwd = tmp.path().join("main");
        let extra = tmp.path().join("other");
        let old = tmp.path().join("old");
        let mut configured = Project::new(cwd.clone());
        configured.config.name = Some("多目录项目".into());
        configured.config.extra_dirs.push(extra.clone());
        configured.config.previous_roots.push(old.clone());
        save_projects_at(&path, &[configured, Project::new(tmp.path().join("implicit"))]).unwrap();
        let projects = load_projects_at(&path).unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].name(), "多目录项目");
        assert_eq!(projects[0].directories(), [cwd.clone(), extra]);
        assert_eq!(owning_project(&projects, &old).unwrap().cwd, cwd);
    }

    #[test]
    fn scans_both_pi_session_layouts() {
        let tmp = tempfile::tempdir().unwrap();
        let nested = tmp.path().join("--repo--");
        std::fs::create_dir(&nested).unwrap();
        let payload = concat!(
            "{\"type\":\"session\",\"cwd\":\"/repo\"}\n",
            "{\"type\":\"session_info\",\"name\":\"标题\"}\n"
        );
        std::fs::write(tmp.path().join("flat.jsonl"), payload).unwrap();
        std::fs::write(nested.join("nested.jsonl"), payload).unwrap();
        let projects = scan_projects_at(tmp.path());
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].sessions.len(), 2);
        assert!(projects[0].sessions.iter().all(|row| row.title == "标题"));
    }

    #[test]
    fn imports_both_layouts_once_without_touching_native_history() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("pi");
        let nested = root.join("--old--");
        std::fs::create_dir_all(&nested).unwrap();
        let old = tmp.path().join("old");
        let cwd = tmp.path().join("current");
        let mut project = Project::new(cwd.clone());
        project.config.name = Some("多目录演示".into());
        project.config.hidden = true;
        project.config.previous_roots.push(old.clone());
        let config = [project];
        let payload = |id: Option<&str>| {
            let mut header = serde_json::json!({
                "type": "session", "cwd": old, "timestamp": "2026-01-01T00:00:00Z",
            });
            if let Some(id) = id { header["id"] = id.into(); }
            format!("{header}\n{{\"type\":\"session_info\",\"name\":\"同一个标题\"}}\n")
        };
        let flat = root.join("flat.jsonl");
        let duplicate = nested.join("duplicate.jsonl");
        let path_only = nested.join("path-only.jsonl");
        std::fs::write(&flat, payload(Some("stable-id"))).unwrap();
        std::fs::write(&duplicate, payload(Some("stable-id"))).unwrap();
        std::fs::write(&path_only, payload(None)).unwrap();

        let data = tmp.path().join("data");
        let index = ConversationStore::new(&data);
        let before = [&flat, &duplicate, &path_only].map(|path| (
            std::fs::read(path).unwrap(), path.metadata().unwrap().modified().unwrap(),
        ));
        assert!(indexed_projects(None, &index, &config).is_empty());
        let first = import_pi_projects_at(&root, &index, &config);
        assert_eq!(indexed_projects(None, &index, &config)[0].sessions.len(), 2);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].cwd, cwd);
        assert_eq!(first[0].sessions.len(), 2);
        assert!(first[0].sessions.iter().all(|s| s.cwd == old && s.id().is_some()));
        assert!(config[0].config.hidden);
        let metas = index.list().unwrap().conversations;
        assert_eq!(metas.len(), 2);
        assert!(metas.iter().all(|meta| meta.project == cwd && meta.cwd == old && meta.created_at == 1_767_225_600_000));
        assert!(metas.iter().any(|meta| meta.resume == Some(NativeResume::File { path: path_only.canonicalize().unwrap() })));

        let restarted = ConversationStore::new(&data);
        let second = import_pi_projects_at(&root, &restarted, &config);
        assert_eq!(second[0].sessions.len(), 2);
        assert_eq!(restarted.list().unwrap().conversations, metas);
        let after = [&flat, &duplicate, &path_only].map(|path| (
            std::fs::read(path).unwrap(), path.metadata().unwrap().modified().unwrap(),
        ));
        assert_eq!(before, after);
        assert!(!data.join("projects.json").exists());

        let native = metas.iter().find(|meta| matches!(meta.resume, Some(NativeResume::Provider { .. }))).unwrap();
        let relocated = nested.join("renamed.jsonl");
        std::fs::rename(flat, &relocated).unwrap();
        std::fs::remove_file(duplicate).unwrap();
        let moved = import_pi_projects_at(&root, &restarted, &config);
        assert_eq!(moved[0].sessions.len(), 2);
        let relocated_meta = restarted.load(native.id).unwrap();
        assert_eq!(relocated_meta.updated_at, native.updated_at);
        assert_eq!(relocated_meta.resume, Some(NativeResume::Provider {
            id: "stable-id".into(), path: Some(relocated.canonicalize().unwrap()),
        }));

        let broken = data.join("conversations").join(native.id.to_string()).join("meta.json");
        std::fs::write(&broken, b"broken").unwrap();
        let fallback = import_pi_projects_at(&root, &restarted, &config);
        assert_eq!(fallback[0].sessions.len(), 2);
        let legacy = fallback[0].sessions.iter().find(|row| row.id().is_none()).unwrap();
        assert_eq!(legacy.path(), Some(relocated.canonicalize().unwrap().as_path()));
        assert!(agent_pi::PI.load_history(legacy.resume.as_ref().unwrap()).is_ok());
        assert_eq!(std::fs::read(broken).unwrap(), b"broken");
    }

    #[test]
    fn invalid_project_file_is_not_overwritten() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("projects.json");
        std::fs::write(&path, b"broken").unwrap();
        assert!(save_projects_at(&path, &[]).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"broken");
    }

    #[test]
    fn agents_in_one_project_do_not_share_native_identity() {
        use crate::agents::AgentKind;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("pi");
        std::fs::create_dir(&root).unwrap();
        let cwd = temp.path().join("project");
        let index = ConversationStore::new(temp.path());
        let id = "791d5867-b5f4-4682-948d-bfc5cf75c173";
        let project = Project::new(cwd.clone());

        let pi = root.join("original.jsonl");
        let header = serde_json::json!({"type":"session", "id":id, "cwd":cwd});
        std::fs::write(&pi, format!("{header}\n{{\"type\":\"session_info\",\"name\":\"同名\"}}\n")).unwrap();
        let mut codex = ConversationMeta::new("同名".into(), cwd.clone(), cwd.clone(), AgentKind::Codex.descriptor().id.into(), 1);
        codex.resume = Some(NativeResume::Provider { id:id.into(), path:None });
        index.create(&codex).unwrap();

        let projects = import_pi_projects_at(&root, &index, &[project.clone()]);
        let records = &projects[0].sessions;
        assert_eq!(records.len(), 2);
        let pi_summary = records.iter().find(|row| AgentKind::from_id(row.agent()) == Some(AgentKind::Pi)).unwrap();
        let codex_summary = records.iter().find(|row| AgentKind::from_id(row.agent()) == Some(AgentKind::Codex)).unwrap();
        assert!(!pi_summary.same_conversation(codex_summary));
        assert_eq!(codex_summary.id(), Some(codex.id));
        assert_eq!(AgentKind::Codex.adapter().resume_argument(codex_summary.resume.as_ref().unwrap()).unwrap(), id);
        assert!(AgentKind::Pi.adapter().resume_argument(codex_summary.resume.as_ref().unwrap()).is_err());
        assert!(AgentKind::Pi.adapter().resume_argument(pi_summary.resume.as_ref().unwrap()).is_ok());

        let reopened = import_pi_projects_at(&root, &index, &[project]);
        assert_eq!(reopened[0].sessions.len(), 2);
    }

    #[test]
    fn lists_new_records_once_and_keeps_missing_native_sessions_visible() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("sessions");
        std::fs::create_dir(&root).unwrap();
        let native = root.join("real.jsonl");
        let original = temp.path().join("original");
        let owner = temp.path().join("moved");
        let mut project = Project::new(owner.clone());
        project.config.previous_roots.push(original.clone());
        let agent = agent_pi::PI.descriptor().id;
        let index = ConversationStore::new(temp.path());
        let mut created = ConversationMeta::new("new".into(), original.clone(), original.clone(), agent.into(), 1);
        let pending_id = created.id;
        index.create(&created).unwrap();
        let first = import_pi_projects_at(&root, &index, &[project.clone()]);
        assert_eq!(first[0].sessions[0].id(), Some(pending_id));
        assert!(first[0].sessions[0].resume.is_none());

        let header = serde_json::json!({"type": "session", "id": "native-real", "cwd": original});
        std::fs::write(&native, format!("{header}\n{{\"type\":\"session_info\",\"name\":\"new\"}}\n")).unwrap();
        created.resume = Some(NativeResume::Provider { id: "native-real".into(), path: Some(native.canonicalize().unwrap()) });
        index.update(&created).unwrap();
        let reopened = import_pi_projects_at(&root, &index, &[project.clone()]);
        assert_eq!(reopened[0].cwd, owner);
        assert_eq!(reopened[0].sessions.len(), 1);
        assert_eq!(reopened[0].sessions[0].id(), Some(pending_id));
        assert_eq!(reopened[0].sessions[0].cwd, original);
        assert!(agent_pi::PI.resume_argument(reopened[0].sessions[0].resume.as_ref().unwrap()).is_ok());

        std::fs::remove_file(native).unwrap();
        let missing = import_pi_projects_at(&root, &index, &[project]);
        assert_eq!(missing[0].sessions[0].id(), Some(pending_id));
        assert_eq!(missing[0].sessions.len(), 1);
        assert_eq!(agent_pi::PI.resume_argument(missing[0].sessions[0].resume.as_ref().unwrap()).unwrap_err().kind(),
            std::io::ErrorKind::NotFound);
    }
}
