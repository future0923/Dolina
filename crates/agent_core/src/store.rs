//! Dolina's index, independent of any agent's native history.

use std::fs::{self, File};
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

const FORMAT_VERSION: u32 = 1;

pub type ConversationId = Uuid;

/// The provider ID survives a native file move; the optional path lets an
/// adapter open the file directly. File-only providers use a canonical path
/// as their fallback identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NativeResume {
    Provider { id: String, path: Option<PathBuf> },
    File { path: PathBuf },
}

impl NativeResume {
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Provider { path, .. } => path.as_deref(),
            Self::File { path } => Some(path),
        }
    }

    /// A provider ID is authoritative when both sides have one. A legacy
    /// file-only reference may be promoted to a provider ID at the same path.
    pub fn same_session(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Provider { id, .. }, Self::Provider { id: other, .. }) => id == other,
            _ => self.path().is_some_and(|path| other.path() == Some(path)),
        }
    }

    /// Give imports a stable slot, including if that slot is no longer readable.
    /// The adapter must supply a canonical path for a file-only reference.
    pub fn import_id(&self, agent: &str) -> ConversationId {
        const NAMESPACE: Uuid = Uuid::from_u128(0x61f3703c_8877_4a37_a200_67e65f20eb5a);
        let namespace = Uuid::new_v5(&NAMESPACE, agent.as_bytes());
        match self {
            Self::Provider { id, .. } => {
                Uuid::new_v5(&namespace, &[b"id:", id.as_bytes()].concat())
            }
            Self::File { path } => Uuid::new_v5(
                &namespace,
                &[b"file:", path.as_os_str().as_encoded_bytes()].concat(),
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkOrigin {
    pub source: Option<ConversationId>,
    pub title: String,
    pub inherited_turns: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_message: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffDelivery {
    /// Correlates the first ordinary request, never a credential or raw prompt.
    pub request_hash: String,
    pub accepted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffCheckpoint {
    pub revision: Option<ConversationId>,
    pub tokens: Option<u64>,
    pub window: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handoff {
    /// Source session was confirmed on this revision when the snapshot was made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<HandoffCheckpoint>,
    /// One-based phase whose native thread the destination continues.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_from: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<HandoffDelivery>,
    pub from: String,
    pub to: String,
    pub resume: Option<NativeResume>,
    pub note: String,
    pub at: u64,
    pub mode: crate::PermissionMode,
}

/// A group chat asks several members; each member keeps its own record so its
/// native session can continue, but only the room appears in the sidebar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum GroupLink {
    Room,
    Member { room: ConversationId },
}

/// A single chat started from a group chat's summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupOrigin {
    pub room: ConversationId,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationMeta {
    version: u32,
    pub id: ConversationId,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    custom_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archived_at: Option<u64>,
    /// The owning project's key in projects.json, not necessarily its original cwd.
    pub project: PathBuf,
    /// The working directory at creation time, even if the project changes roots.
    pub cwd: PathBuf,
    /// The agent descriptor's stable ID. An unregistered agent is still readable.
    pub agent: String,
    /// A new conversation may be registered before the agent has saved a session.
    pub resume: Option<NativeResume>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_origin: Option<ForkOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_mode: Option<crate::PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_revision: Option<ConversationId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub awaiting_first_prompt: bool,
    /// OpenCode has no persistent instruction snapshot. Missing on legacy chats.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub opencode_runtime: bool,
    /// Explicit Dolina route. Older records continue through their native agent.
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub model_route: Option<(String,String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handoffs: Vec<Handoff>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<GroupLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_group: Option<GroupOrigin>,
    /// Unix milliseconds; reading the metadata does not change these.
    pub created_at: u64,
    pub updated_at: u64,
}

impl ConversationMeta {
    pub fn new(
        title: String,
        project: PathBuf,
        cwd: PathBuf,
        agent: String,
        created_at: u64,
    ) -> Self {
        Self {
            version: FORMAT_VERSION,
            id: Uuid::new_v4(),
            title,
            custom_title: None,
            archived_at: None,
            project,
            cwd,
            agent,
            resume: None,
            fork_origin: None,
            fork_mode: None,
            history_revision: None,
            automation: None,
            awaiting_first_prompt: false,
            opencode_runtime: false,
            model_route: None,
            handoffs: Vec::new(),
            group: None,
            from_group: None,
            created_at,
            updated_at: created_at,
        }
    }

    pub fn display_title(&self) -> &str {
        self.custom_title.as_deref().unwrap_or(&self.title)
    }

    pub fn custom_title(&self) -> Option<&str> { self.custom_title.as_deref() }

    pub fn archived_at(&self) -> Option<u64> {
        self.archived_at
    }

    pub fn is_room(&self) -> bool { self.group == Some(GroupLink::Room) }

    pub fn is_member(&self) -> bool { matches!(self.group, Some(GroupLink::Member { .. })) }

    fn validate(&self, id: ConversationId) -> io::Result<()> {
        let error = if self.version != FORMAT_VERSION {
            format!("unsupported conversation metadata version {}", self.version)
        } else if self.id != id {
            format!(
                "conversation metadata ID {} does not match directory {id}",
                self.id
            )
        } else if self.agent.trim().is_empty()
            || self.project.as_os_str().is_empty()
            || self.cwd.as_os_str().is_empty()
        {
            "conversation metadata is missing an agent, project, or working directory".into()
        } else if match &self.resume {
            Some(NativeResume::Provider { id, path }) => {
                id.trim().is_empty()
                    || path
                        .as_ref()
                        .is_some_and(|path| path.as_os_str().is_empty())
            }
            Some(NativeResume::File { path }) => path.as_os_str().is_empty(),
            None => false,
        } {
            "conversation metadata has an empty native recovery reference".into()
        } else {
            return Ok(());
        };
        Err(io::Error::new(io::ErrorKind::InvalidData, error))
    }
}

#[derive(Debug)]
pub struct ConversationReadError {
    pub path: PathBuf,
    pub error: io::Error,
}

#[derive(Debug, Default)]
pub struct ConversationIndex {
    /// Newest update first, with the ID as a deterministic tie-breaker.
    pub conversations: Vec<ConversationMeta>,
    pub errors: Vec<ConversationReadError>,
}

#[derive(Debug, Clone)]
pub struct ConversationStore {
    root: PathBuf,
}

impl ConversationStore {
    /// Pass the application's existing data directory (not the conversations
    /// subdirectory). Tests can supply a temp directory without changing env vars.
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("conversations"),
        }
    }

    fn metadata_path(&self, id: ConversationId) -> PathBuf {
        self.root.join(id.to_string()).join("meta.json")
    }

    /// The conversations directory inside the application's data directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn stages(&self, id: ConversationId) -> PathBuf {
        self.root.join(id.to_string()).join("stages")
    }

    pub fn phase(&self, id: ConversationId, phase: usize) -> PathBuf {
        if phase == 0 { return self.stages(id); }
        self.root.join(id.to_string()).join("phases").join(phase.to_string())
    }

    pub fn active_stages(&self, meta: &ConversationMeta) -> PathBuf {
        self.revision_phase(meta, meta.handoffs.len())
    }

    pub fn revision_phase(&self, meta: &ConversationMeta, phase: usize) -> PathBuf {
        if let Some(revision) = meta.history_revision {
            return self.root.join(meta.id.to_string()).join("revisions").join(revision.to_string()).join(phase.to_string());
        }
        self.phase(meta.id, phase)
    }

    pub fn handoff_file(&self, id: ConversationId, number: usize) -> PathBuf {
        self.root.join(id.to_string()).join("handoffs").join(format!("{number}.md"))
    }

    /// A group chat's rounds, summaries, and private messages.
    pub fn group_file(&self, id: ConversationId) -> PathBuf {
        self.root.join(id.to_string()).join("group.json")
    }

    pub fn load(&self, id: ConversationId) -> io::Result<ConversationMeta> {
        let reader = BufReader::new(File::open(self.metadata_path(id))?);
        let meta: ConversationMeta = serde_json::from_reader(reader).map_err(|error| {
            io::Error::new(
                error.io_error_kind().unwrap_or(io::ErrorKind::InvalidData),
                error,
            )
        })?;
        meta.validate(id)?;
        Ok(meta)
    }

    pub fn list(&self) -> io::Result<ConversationIndex> {
        let mut index = ConversationIndex::default();
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(index),
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    index.errors.push(ConversationReadError {
                        path: self.root.clone(),
                        error,
                    });
                    continue;
                }
            };
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|name| name.parse::<Uuid>().ok()) else {
                continue;
            };
            if name != id.to_string().as_str() {
                continue;
            }
            match self.load(id) {
                Ok(meta) => index.conversations.push(meta),
                Err(error) => index.errors.push(ConversationReadError {
                    path: self.metadata_path(id),
                    error,
                }),
            }
        }
        index
            .conversations
            .sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
        Ok(index)
    }

    /// Create a record; even an unreadable file at the same ID is not replaced.
    pub fn create(&self, meta: &ConversationMeta) -> io::Result<()> {
        self.write(meta, false)
    }

    /// Replace only an existing readable record. Store writes are owned by
    /// the application's single process; the temporary file keeps reads atomic.
    pub fn update(&self, meta: &ConversationMeta) -> io::Result<()> {
        let saved = self.load(meta.id)?;
        let mut updated = meta.clone();
        updated.custom_title = saved.custom_title;
        updated.archived_at = saved.archived_at;
        self.write(&updated, true)
    }

    pub fn rename(&self, id: ConversationId, title: &str) -> io::Result<ConversationMeta> {
        let title = title.trim();
        if title.is_empty() || title.chars().count() > 100 || title.chars().any(char::is_control) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid conversation title"));
        }
        let mut meta = self.load(id)?;
        meta.custom_title = Some(title.to_owned());
        self.write(&meta, true)?;
        Ok(meta)
    }

    pub fn set_archived_at(&self, id: ConversationId, at: Option<u64>) -> io::Result<ConversationMeta> {
        let mut meta = self.load(id)?;
        meta.archived_at = at;
        self.write(&meta, true)?;
        Ok(meta)
    }

    /// Roll back a fresh registration if its first transport write failed.
    /// Never remove a record that gained a native reference or was changed.
    pub fn discard_unsubmitted(&self, meta: &ConversationMeta) -> io::Result<()> {
        if self.load(meta.id)? != *meta {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "conversation changed during first send",
            ));
        }
        let path = self.metadata_path(meta.id);
        fs::remove_file(&path)?;
        // No durable stage starts before a successful transport write.
        let _ = fs::remove_dir(
            path.parent()
                .expect("metadata path has a conversation directory"),
        );
        Ok(())
    }

    fn write(&self, meta: &ConversationMeta, replace: bool) -> io::Result<()> {
        meta.validate(meta.id)?;
        let path = self.metadata_path(meta.id);
        let directory = path
            .parent()
            .expect("metadata path has a conversation directory");
        fs::create_dir_all(directory)?;
        let mut temp = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer_pretty(&mut temp, meta)?;
        temp.write_all(b"\n")?;
        temp.as_file().sync_all()?;
        if replace {
            temp.persist(path)?;
        } else {
            temp.persist_noclobber(path)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(root: &Path) -> ConversationMeta {
        ConversationMeta::new(
            "同一个标题".into(),
            root.join("project"),
            root.join("original"),
            "pi".into(),
            123,
        )
    }

    #[test]
    fn rename_and_archive_survive_agent_updates_without_touching_history() {
        let data = tempfile::tempdir().unwrap();
        let store = ConversationStore::new(data.path());
        let mut original = sample(data.path());
        let path = data.path().join("native.jsonl");
        fs::write(&path, b"original native history").unwrap();
        original.resume = Some(NativeResume::File { path: path.clone() });
        store.create(&original).unwrap();
        assert_eq!(store.rename(original.id, " \n ").unwrap_err().kind(), io::ErrorKind::InvalidInput);
        store.rename(original.id, "  名称改过了  ").unwrap();
        store.set_archived_at(original.id, Some(456)).unwrap();
        original.title = "Agent 刚更新的标题".into();
        original.updated_at = 789;
        store.update(&original).unwrap();

        let reopened = ConversationStore::new(data.path());
        let listed = reopened.list().unwrap().conversations;
        assert_eq!(listed[0].display_title(), "名称改过了");
        assert_eq!(listed[0].archived_at(), Some(456));
        assert_eq!(listed[0].resume, original.resume);
        assert_eq!(listed[0].updated_at, 789);
        assert_eq!(fs::read(&path).unwrap(), b"original native history");
        let restored = reopened.set_archived_at(original.id, None).unwrap();
        assert_eq!(restored.archived_at(), None);
        assert_eq!(restored.display_title(), "名称改过了");
    }

    #[test]
    fn copy_preserves_its_source_identity_without_replacing_the_original() {
        let data = tempfile::tempdir().unwrap();
        let store = ConversationStore::new(data.path());
        let original = sample(data.path());
        store.create(&original).unwrap();
        let mut copy = sample(data.path());
        copy.fork_origin = Some(ForkOrigin { source: Some(original.id), title: original.title.clone(), inherited_turns: 3, from_message: false });
        store.create(&copy).unwrap();
        let list = store.list().unwrap();
        assert_ne!(original.id, copy.id);
        assert!(list.conversations.contains(&original));
        assert!(list.conversations.contains(&copy));
    }

    #[test]
    fn pruning_temporary_stages_cannot_remove_conversation_logs() {
        use crate::{Record, StageLog};
        let data = tempfile::tempdir().unwrap();
        let store = ConversationStore::new(data.path());
        let meta = sample(data.path());
        store.create(&meta).unwrap();
        let scratch = data.path().join("stages");
        let mut old = StageLog::create(&scratch).unwrap();
        old.append(&Record::Start { at: 1 }).unwrap();
        let mut saved = StageLog::create(&store.stages(meta.id)).unwrap();
        saved.append(&Record::Start { at: 2 }).unwrap();
        StageLog::prune(&scratch, std::time::Duration::ZERO, 0);
        assert!(!old.path().exists());
        assert_eq!(
            StageLog::read_stages(&store.stages(meta.id)),
            [vec![Record::Start { at: 2 }]]
        );
    }

    #[test]
    fn rollback_only_removes_the_unchanged_unsent_record() {
        let data = tempfile::tempdir().unwrap();
        let store = ConversationStore::new(data.path());
        let record = sample(data.path());
        store.create(&record).unwrap();
        store.discard_unsubmitted(&record).unwrap();
        assert!(store.list().unwrap().conversations.is_empty());
        store.create(&record).unwrap();
        let mut changed = record.clone();
        changed.resume = Some(NativeResume::File {
            path: data.path().join("native.jsonl"),
        });
        store.update(&changed).unwrap();
        assert!(store.discard_unsubmitted(&record).is_err());
        assert_eq!(store.load(record.id).unwrap(), changed);
    }

    #[test]
    fn creates_updates_and_reopens_one_stable_record() {
        let data = tempfile::tempdir().unwrap();
        let store = ConversationStore::new(data.path());
        let empty = store.list().unwrap();
        assert!(empty.conversations.is_empty() && empty.errors.is_empty());
        assert!(!data.path().join("conversations").exists());
        let mut meta = sample(data.path());
        store.create(&meta).unwrap();
        let path = data
            .path()
            .join("conversations")
            .join(meta.id.to_string())
            .join("meta.json");
        assert_eq!(store.metadata_path(meta.id), path);
        assert_eq!(store.load(meta.id).unwrap(), meta);
        assert_eq!(
            store.create(&meta).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );

        meta.resume = Some(NativeResume::Provider {
            id: "native-id".into(),
            path: Some(data.path().join("session.jsonl")),
        });
        meta.updated_at = 234;
        store.update(&meta).unwrap();
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        let reopened = ConversationStore::new(data.path());
        let before_browsing = fs::read(&path).unwrap();
        let index = reopened.list().unwrap();
        assert!(index.errors.is_empty());
        assert_eq!(index.conversations, [meta]);
        assert_eq!(fs::read(path).unwrap(), before_browsing);
        assert!(!data.path().join("projects.json").exists());
    }

    #[test]
    fn handoff_keeps_its_conversation_id_and_separates_phase_paths() {
        let data = tempfile::tempdir().unwrap();
        let store = ConversationStore::new(data.path());
        let mut meta = sample(data.path());
        let id = meta.id;
        let resume = NativeResume::Provider { id: "previous-phase".into(), path: None };
        meta.resume = Some(resume.clone());
        store.create(&meta).unwrap();
        let from = meta.agent.clone();
        meta.handoffs.push(Handoff { checkpoint: None, resumed_from: None, archive_hash: None, delivery: None,
            from, to: "pi".into(), note: "目标：继续验收".into(), resume: meta.resume.take(),
            at: meta.updated_at + 1, mode: crate::PermissionMode::ReadOnly,
        });
        meta.agent = "pi".into();
        store.update(&meta).unwrap();
        let reopened = store.load(id).unwrap();
        assert_eq!(reopened, meta);
        assert_eq!(reopened.handoffs[0].resume, Some(resume));
        assert_eq!(reopened.resume, None);
        assert_eq!(store.phase(id, 0), store.stages(id));
        assert!(store.phase(id, 1).ends_with("phases/1"));
        assert!(store.handoff_file(id, 1).ends_with("handoffs/1.md"));
        assert_eq!(store.list().unwrap().conversations.len(), 1);
    }

    #[test]
    fn skips_bad_records_without_overwriting_them_or_blocking_healthy_history() {
        let data = tempfile::tempdir().unwrap();
        let store = ConversationStore::new(data.path());
        let corrupt = sample(data.path());
        store.create(&corrupt).unwrap();
        let corrupt_path = store.metadata_path(corrupt.id);
        let broken = b"{ incomplete";
        fs::write(&corrupt_path, broken).unwrap();

        let incompatible = sample(data.path());
        store.create(&incompatible).unwrap();
        let incompatible_path = store.metadata_path(incompatible.id);
        let mut future = serde_json::to_value(&incompatible).unwrap();
        future["version"] = (FORMAT_VERSION + 1).into();
        let future = serde_json::to_vec(&future).unwrap();
        fs::write(&incompatible_path, &future).unwrap();

        let mismatched = sample(data.path());
        store.create(&mismatched).unwrap();
        let mismatched_path = store.metadata_path(mismatched.id);
        fs::write(&mismatched_path, serde_json::to_vec(&corrupt).unwrap()).unwrap();

        let first = sample(data.path());
        store.create(&first).unwrap();
        let mut latest = sample(data.path());
        latest.updated_at += 1;
        latest.agent = "other-agent".into();
        store.create(&latest).unwrap();

        let index = store.list().unwrap();
        assert_eq!(index.conversations, [latest, first]);
        assert_eq!(index.errors.len(), 3);
        for (meta, path) in [
            (&corrupt, &corrupt_path),
            (&incompatible, &incompatible_path),
            (&mismatched, &mismatched_path),
        ] {
            assert!(
                index
                    .errors
                    .iter()
                    .any(|e| &e.path == path && e.error.kind() == io::ErrorKind::InvalidData)
            );
            assert_eq!(
                store.update(meta).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(
                store.create(meta).unwrap_err().kind(),
                io::ErrorKind::AlreadyExists
            );
        }
        assert_eq!(fs::read(corrupt_path).unwrap(), broken);
        assert_eq!(fs::read(incompatible_path).unwrap(), future);
        assert_eq!(
            fs::read(mismatched_path).unwrap(),
            serde_json::to_vec(&corrupt).unwrap()
        );
    }

    #[test]
    fn failed_update_leaves_the_old_metadata_intact() {
        let data = tempfile::tempdir().unwrap();
        let store = ConversationStore::new(data.path());
        let mut meta = sample(data.path());
        assert_eq!(
            store.update(&meta).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        store.create(&meta).unwrap();
        let path = store.metadata_path(meta.id);
        let original = fs::read(&path).unwrap();
        meta.resume = Some(NativeResume::File {
            path: PathBuf::new(),
        });
        assert_eq!(
            store.update(&meta).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(fs::read(path).unwrap(), original);
    }
}
