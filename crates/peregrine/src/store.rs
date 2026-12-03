//! Reads pi's session files directly, so browsing history needs no pi process.
//!
//! Layout: `<sessions dir>/--<encoded cwd>--/<timestamp>_<id>.jsonl`. The first
//! line is the session header. Entries form a tree through `id`/`parentId`, and
//! the last appended entry is the current leaf.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use pi_rpc::AgentMessage;
use serde::Deserialize;

/// How many of the most recent session files get their titles read at startup.
const MAX_INDEXED_SESSIONS: usize = 300;
/// Titles come from the first user message, which is near the top of the file.
const TITLE_SCAN_LINES: usize = 40;

#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub path: PathBuf,
    pub cwd: PathBuf,
    pub title: String,
    pub modified: SystemTime,
}

#[derive(Debug, Clone)]
pub struct Project {
    pub cwd: PathBuf,
    pub sessions: Vec<SessionSummary>,
}

impl Project {
    pub fn name(&self) -> String {
        project_name(&self.cwd)
    }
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

/// Group the most recent sessions by working directory, newest project first.
pub fn scan_projects() -> Vec<Project> {
    let mut files: Vec<(PathBuf, SystemTime)> = Vec::new();
    let Ok(project_dirs) = std::fs::read_dir(sessions_dir()) else {
        return Vec::new();
    };
    for project_dir in project_dirs.flatten() {
        let Ok(entries) = std::fs::read_dir(project_dir.path()) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "jsonl") {
                let modified = entry.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
                files.push((path, modified));
            }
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
        .map(|(cwd, sessions)| Project { cwd, sessions })
        .collect();
    projects.sort_by(|a, b| b.sessions[0].modified.cmp(&a.sessions[0].modified));
    projects
}

#[derive(Deserialize)]
struct RawEntry {
    #[serde(rename = "type")]
    kind: String,
    id: Option<String>,
    #[serde(rename = "parentId")]
    parent_id: Option<String>,
    cwd: Option<PathBuf>,
    name: Option<String>,
    message: Option<serde_json::Value>,
}

/// Header cwd plus a title: the session name if set, else the first user message.
/// Sessions without any user message are skipped.
fn read_summary(path: &Path, modified: SystemTime) -> Option<SessionSummary> {
    let reader = BufReader::new(File::open(path).ok()?);
    let mut cwd = None;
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
            "session" => cwd = entry.cwd,
            "session_info" if entry.name.is_some() => {
                return Some(SessionSummary { path: path.to_path_buf(), cwd: cwd?, title: entry.name?, modified });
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
    Some(SessionSummary { path: path.to_path_buf(), cwd: cwd?, title: first_prompt?, modified })
}

pub fn first_line(text: &str) -> String {
    let line = text.lines().find(|line| !line.trim().is_empty()).unwrap_or_default().trim();
    let mut title: String = line.chars().take(60).collect();
    if line.chars().count() > 60 {
        title.push('…');
    }
    title
}

/// Messages on the active branch, oldest first, excluding system messages.
pub fn load_history(path: &Path) -> std::io::Result<Vec<AgentMessage>> {
    let reader = BufReader::new(File::open(path)?);
    let mut parents: HashMap<String, Option<String>> = HashMap::new();
    let mut messages: HashMap<String, AgentMessage> = HashMap::new();
    let mut leaf = None;
    for line in reader.lines() {
        let line = line?;
        let Ok(entry) = serde_json::from_str::<RawEntry>(&line) else {
            continue;
        };
        let Some(id) = entry.id else {
            continue;
        };
        if entry.kind == "message"
            && let Some(message) = entry.message.and_then(|m| serde_json::from_value::<AgentMessage>(m).ok())
            && message.role != "system"
        {
            messages.insert(id.clone(), message);
        }
        parents.insert(id.clone(), entry.parent_id);
        leaf = Some(id);
    }

    let mut branch = Vec::new();
    let mut cursor = leaf;
    while let Some(id) = cursor {
        if let Some(message) = messages.remove(&id) {
            branch.push(message);
        }
        cursor = parents.remove(&id).flatten();
    }
    branch.reverse();
    Ok(branch)
}
