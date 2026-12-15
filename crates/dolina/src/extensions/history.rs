use std::collections::{BTreeMap, HashSet};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::path::Path;

use agent_core::{ConversationMeta, ConversationStore, DriverOptions, ItemKind, StageLog};
use serde::{Deserialize, Serialize};

use super::{
    Base, Library, Result, Scope, canonical, err, knowledge, read_json, write_json, write_private,
};
use crate::agents::AgentKind;

pub(crate) fn base(root: &Path, project: &Path) -> Base {
    let project = canonical(project);
    let mut seed = DefaultHasher::new();
    project.hash(&mut seed);
    let id = format!("history-{:016x}", seed.finish());
    Base {
        id: id.clone(),
        dir: root.join("kb/history").join(&id),
        name: "以前的对话".into(),
        owner: None,
        scope: Scope::Project { root: project },
        on: true,
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Stamp {
    updated: u64,
    revision: Option<agent_core::ConversationId>,
    phases: usize,
    base: String,
}

/// A conversation's last messages as shown, the user's and the agent's,
/// oldest first, with whatever looks like a secret left out.
fn visible(store: &ConversationStore, record: &ConversationMeta) -> Vec<(bool, String)> {
    let mut out = Vec::new();
    let phase_count = record.handoffs.len();
    for phase in 0..=phase_count {
        let handoff = record.handoffs.get(phase);
        let Some(agent) =
            AgentKind::from_id(handoff.map_or(record.agent.as_str(), |phase| &phase.from))
        else {
            continue;
        };
        let dir = store.revision_phase(record, phase);
        let mut logs = std::fs::read_dir(dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(std::result::Result::ok)
            .filter(|entry| {
                entry.file_type().is_ok_and(|kind| kind.is_file())
                    && entry.path().extension().is_some_and(|ext| ext == "jsonl")
                    && entry
                        .metadata()
                        .is_ok_and(|metadata| metadata.len() <= 16 * 1024 * 1024)
            })
            .map(|entry| entry.path())
            .collect::<Vec<_>>();
        logs.sort();
        let offset = logs.len().saturating_sub(16);
        let logs = logs[offset..]
            .iter()
            .filter_map(|path| StageLog::read(path).ok())
            .collect::<Vec<_>>();
        if logs.is_empty() {
            continue;
        }
        let adapter = agent.adapter();
        let mut driver = adapter.create_driver(DriverOptions {
            title: None,
            resume: None,
            mode: adapter.descriptor().default_mode,
        });
        driver.restore(None, &logs);
        let recent = driver
            .items()
            .iter()
            .rev()
            .filter(|item| {
                matches!(
                    item.kind,
                    ItemKind::User { .. } | ItemKind::Assistant { .. }
                )
            })
            .take(80)
            .collect::<Vec<_>>();
        for item in recent.into_iter().rev() {
            let (user, visible) = match &item.kind {
                ItemKind::User { text } => (true, knowledge::split_context(text).0),
                ItemKind::Assistant {
                    text,
                    streaming: false,
                } => (false, text.as_str()),
                _ => continue,
            };
            let visible = crate::group::display_text(visible);
            let (visible, _) = crate::attachments::split(visible);
            if visible.trim().is_empty() {
                continue;
            }
            let low = visible.to_ascii_lowercase();
            if [
                "api_key",
                "api key",
                "bearer ",
                "passwd",
                "password",
                "-----begin ",
                "密钥",
                "密码",
                "令牌",
            ]
            .iter()
            .any(|key| low.contains(key))
            {
                continue;
            }
            out.push((user, visible.to_owned()));
        }
    }
    out
}

fn transcript(store: &ConversationStore, record: &ConversationMeta) -> Option<String> {
    let mut text = format!("# {}\n", record.title.replace(['\n', '\r'], " "));
    let mut count = 0;
    for (user, visible) in visible(store, record) {
        text.push_str(&format!("\n## {}\n", if user { "用户" } else { "Agent" }));
        text.extend(visible.chars().take(3200));
        text.push('\n');
        count += 1;
        if text.len() >= 180 * 1024 {
            return Some(text);
        }
    }
    (count > 0).then_some(text)
}

/// The conversations changed in the last `days` days that learning from
/// conversations may read, newest first: one person's, not an automation's.
pub(crate) fn recent(root: &Path, days: u32) -> Result<Vec<super::distill::Snapshot>> {
    let store = ConversationStore::new(root);
    let since = agent_core::now_ms().saturating_sub(u64::from(days) * 24 * 60 * 60 * 1000);
    let mut records = store.list().map_err(err)?.conversations;
    records.retain(|record| {
        !record.awaiting_first_prompt
            && record.automation.is_none()
            && record.group.is_none()
            && record.from_group.is_none()
            && record.updated_at >= since
    });
    records.sort_by_key(|record| std::cmp::Reverse(record.updated_at));
    records.truncate(200);
    Ok(records
        .iter()
        .map(|record| super::distill::Snapshot {
            id: record.id.to_string(),
            project: record.project.clone(),
            agent: record.agent.clone(),
            user: visible(&store, record)
                .into_iter()
                .filter_map(|(user, text)| user.then_some(text))
                .collect(),
        })
        .collect())
}

pub(crate) fn refresh(root: &Path) -> Result<()> {
    let state = Library::load(root)?;
    if !state.history {
        return Ok(());
    }
    let store = ConversationStore::new(root);
    let mut records = store.list().map_err(err)?.conversations;
    records.retain(|record| {
        !record.awaiting_first_prompt
            && record.automation.is_none()
            && record.group.is_none()
            && record.from_group.is_none()
    });
    records.sort_by_key(|record| std::cmp::Reverse(record.updated_at));
    records.truncate(240);
    let stamp_path = root.join("kb/history-index.json");
    let previous = read_json::<BTreeMap<String, Stamp>>(&stamp_path)?.unwrap_or_default();
    let mut result = BTreeMap::new();
    let mut bases = BTreeMap::<String, Base>::new();
    let mut changed = HashSet::new();
    for record in records {
        let source = base(root, &record.project);
        let id = record.id.to_string();
        let stamp = Stamp {
            updated: record.updated_at,
            revision: record.history_revision,
            phases: record.handoffs.len(),
            base: source.id.clone(),
        };
        let path = source.dir.join(format!("{id}.md"));
        if !previous.get(&id).is_some_and(|old| old == &stamp) || !path.is_file() {
            let Some(text) = transcript(&store, &record) else {
                continue;
            };
            write_private(&path, text.as_bytes())?;
            changed.insert(source.id.clone());
        }
        result.insert(id, stamp);
        bases.insert(source.id.clone(), source);
    }
    for source in bases.values() {
        if knowledge::summary(root, &source.id)
            .ok()
            .flatten()
            .is_none_or(|summary| summary.semantic != state.embedding.enabled()
                || summary.retry_at.is_some_and(|at| at <= agent_core::now_ms()))
        {
            changed.insert(source.id.clone());
        }
    }
    for (id, stamp) in &previous {
        if result
            .get(id)
            .is_none_or(|updated| updated.base != stamp.base)
            && super::valid_id(&stamp.base)
            && id.parse::<agent_core::ConversationId>().is_ok()
        {
            let old = root
                .join("kb/history")
                .join(&stamp.base)
                .join(format!("{id}.md"));
            let _ = std::fs::remove_file(old);
            changed.insert(stamp.base.clone());
        }
    }
    for id in changed {
        if let Some(source) = bases.get(&id) {
            knowledge::index(root, source, state.embedding.enabled())?;
        } else {
            let _ = std::fs::remove_file(root.join("kb").join(format!("{id}.sqlite")));
        }
    }
    if result != previous {
        write_json(&stamp_path, &result)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::embedding::{Mode, Remote};

    #[test]
    fn unchanged_history_retries_missing_vectors_after_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let project = root.join("project");
        std::fs::create_dir(&project).unwrap();
        let record = ConversationMeta::new("Fixture".into(), project.clone(), project.clone(), "pi".into(), 1);
        ConversationStore::new(root).create(&record).unwrap();
        let source = base(root, &project);
        let id = record.id.to_string();
        let stamp = Stamp { updated: record.updated_at, revision: None, phases: 0, base: source.id.clone() };
        write_json(&root.join("kb/history-index.json"), &BTreeMap::from([(id.clone(), stamp)])).unwrap();
        std::fs::create_dir_all(&source.dir).unwrap();
        std::fs::write(source.dir.join(format!("{id}.md")), "isolated retrieval fixture").unwrap();
        Library::update(root, |state| {
            state.history = true;
            state.embedding = Mode::Provider(Remote {
                provider: format!("removed-{}",record.id), model: "test".into(),
                endpoint: "http://127.0.0.1:1/v1/embeddings".into(), dim: 2,
            });
            Ok(())
        }).unwrap();

        refresh(root).unwrap();
        let summary = || knowledge::summary(root, &source.id).unwrap().unwrap();
        let first = summary();
        assert_eq!(first.pending_vectors, 1);
        let deadline = first.retry_at.unwrap();
        assert!(deadline > agent_core::now_ms());
        refresh(root).unwrap();
        assert_eq!(summary().retry_at, Some(deadline));
        assert_eq!(knowledge::search(root, Some(&project), "retrieval", Some(&source.id), None).unwrap().len(), 1);

        // Only the retry deadline changes. There is no new message or phase.
        let db = rusqlite::Connection::open(root.join("kb").join(format!("{}.sqlite",source.id))).unwrap();
        db.execute("UPDATE generation SET stamp=substr(stamp,1,instr(stamp,':retry:')-1)||':retry:0'", []).unwrap();
        drop(db);
        refresh(root).unwrap();
        assert!(summary().retry_at.unwrap() > agent_core::now_ms());
    }
}
