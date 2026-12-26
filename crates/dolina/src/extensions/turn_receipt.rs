//! An optional local cross-check for operations a plugin reports as finished.
//! No response body, free-form plugin text or user data is stored or sent.
use agent_core::{ChatItem, ItemKind, Level, ModelInfo, ToolStatus};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};
use uuid::Uuid;

fn digest(value: Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
}

pub(crate) fn route(agent: &str, model: Option<ModelInfo>) -> Option<String> {
    model
        .filter(|m| !m.id.is_empty())
        .map(|m| digest(json!([agent, m.provider, m.id])))
}

#[derive(Default)]
pub(crate) struct Tracker {
    pub(super) route: Option<String>,
    pub(super) intervened: bool,
    entries: BTreeMap<String, BTreeMap<Uuid, bool>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    phase: String,
    ids: Vec<Uuid>,
}

impl Tracker {
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn observe(
        &mut self,
        plugin: &str,
        owner: Uuid,
        turn: Uuid,
        read: bool,
        body: Value,
    ) {
        let Ok(Request { phase, ids }) = serde_json::from_value(body) else {
            return;
        };
        if ids.is_empty() || ids.len() > 32 || ids.iter().any(Uuid::is_nil) {
            return;
        }
        let key = digest(json!([plugin, owner, turn]));
        // A read cannot enroll already completed work from another turn.
        if read && phase == "result" {
            if let Some(entries) = self.entries.get_mut(&key) {
                for id in ids {
                    if let Some(done) = entries.get_mut(&id) {
                        *done = true;
                    }
                }
            }
        } else if !read && phase == "start" && ids.len() == 1 && self.entries.len() < 32 {
            let entries = self.entries.entry(key).or_default();
            if entries.len() < 32 {
                entries.entry(ids[0]).or_default();
            }
        }
    }

    pub(crate) fn finish(self, items: &[ChatItem], route: Option<String>) -> Receipts {
        let mut manual = self.intervened;
        let mut clean = true;
        let mut text = String::new();
        let mut after_tools = true;
        let mut user = false;
        for item in items.iter().rev() {
            match &item.kind {
                ItemKind::User { .. } => {
                    user = true;
                    break;
                }
                ItemKind::Question(_) => manual = true,
                ItemKind::Notice {
                    level: Level::Error,
                    ..
                } => clean = false,
                ItemKind::Tool(t) => {
                    after_tools = false;
                    manual |= t.approval.is_some();
                    clean &= !matches!(
                        t.status,
                        ToolStatus::Pending
                            | ToolStatus::Running
                            | ToolStatus::AwaitingApproval
                            | ToolStatus::Stopped
                    );
                }
                ItemKind::Assistant {
                    text: content,
                    streaming,
                } if after_tools => {
                    clean &= !*streaming;
                    text.push_str(content);
                    text.push('\n');
                }
                _ => {}
            }
        }
        let answer = user && !text.trim().is_empty();
        let same_route = self.route.is_some() && self.route == route;
        let tokens: std::collections::HashSet<_> = text
            .split(|c: char| !c.is_ascii_hexdigit() && c != '-')
            .filter(|s| s.len() >= 8)
            .map(str::to_ascii_lowercase)
            .collect();
        let mut records = Vec::new();
        for (key, entries) in self.entries {
            let results: Vec<_> = entries
                .iter()
                .map(|(id, reported)| {
                    let full = id.to_string();
                    let short = &full[..8];
                    let referenced = tokens.contains(&full)
                        || tokens.contains(short)
                            && entries
                                .keys()
                                .filter(|other| other.to_string().starts_with(short))
                                .count()
                                == 1;
                    json!({"id":id,"reported":reported,"referenced":referenced})
                })
                .collect();
            records.push((
                key.clone(),
                json!({"key":key,"clean":clean,"answer":answer,
                "sameRoute":same_route,"intervened":manual,"results":results}),
            ));
        }
        Receipts(records)
    }
}

pub(crate) struct Receipts(Vec<(String, Value)>);

impl Receipts {
    pub(crate) fn save(self, root: &Path) {
        let dir = root.join("turn-receipts");
        for (key, body) in self.0 {
            if super::write_json(&dir.join(format!("{key}.json")), &body).is_err() {
                log::warn!("could not persist turn receipt");
            }
        }
        // Best effort only. Missing receipts can never imply delivery.
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if name
                    .to_str()
                    .and_then(|s| s.strip_suffix(".json"))
                    .is_some_and(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
                    && entry.metadata().is_ok_and(|m| {
                        m.is_file()
                            && m.modified()
                                .ok()
                                .and_then(|t| t.elapsed().ok())
                                .is_some_and(|age| age.as_secs() > 365 * 86400)
                    })
                {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn item(kind: ItemKind) -> ChatItem {
        ChatItem {
            id: 1,
            revision: 0,
            sent_at: None,
            kind,
        }
    }
    #[test]
    fn result_needs_the_same_plugin_owner_turn_and_a_real_start() {
        let mut tracker = Tracker::default();
        let (owner, turn, id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let start = json!({"phase":"start","ids":[id]});
        let result = json!({"phase":"result","ids":[id]});
        tracker.observe("demo", owner, turn, true, start.clone());
        tracker.observe("demo", owner, turn, true, result.clone());
        assert!(tracker.is_empty());
        tracker.observe("demo", owner, turn, false, start);
        for (plugin, c, t, reads) in [
            ("other", owner, turn, true),
            ("demo", Uuid::new_v4(), turn, true),
            ("demo", owner, Uuid::new_v4(), true),
            ("demo", owner, turn, false),
        ] {
            tracker.observe(plugin, c, t, reads, result.clone());
        }
        assert!(!tracker.entries.values().next().unwrap()[&id]);
        tracker.observe("demo", owner, turn, true, result);
        assert!(tracker.entries.values().next().unwrap()[&id]);
    }

    #[test]
    fn only_final_references_count_and_no_content_is_saved() {
        let id = Uuid::new_v4();
        let (owner, turn) = (Uuid::new_v4(), Uuid::new_v4());
        let check = |manual: bool, streaming: bool, route: &str, answer: &str| {
            let mut t = Tracker {
                route: Some("stable".into()),
                intervened: manual,
                ..Default::default()
            };
            t.observe(
                "demo",
                owner,
                turn,
                false,
                json!({"phase":"start","ids":[id]}),
            );
            let data = [
                item(ItemKind::Assistant {
                    text: id.to_string(),
                    streaming: false,
                }),
                item(ItemKind::User {
                    text: "private".into(),
                }),
                item(ItemKind::Assistant {
                    text: answer.into(),
                    streaming,
                }),
            ];
            t.finish(&data, Some(route.into())).0.remove(0).1
        };
        let v = check(
            false,
            false,
            "stable",
            &format!("private {}", &id.to_string()[..8]),
        );
        assert_eq!(v["results"][0]["referenced"], true);
        assert_eq!(v["sameRoute"], true);
        assert!(!v.to_string().contains("private"));
        let v = check(true, true, "different", "");
        assert_eq!(v["results"][0]["referenced"], false);
        assert_eq!(v["answer"], false);
        assert_eq!(v["clean"], false);
        assert_eq!(v["sameRoute"], false);
        assert_eq!(v["intervened"], true);
    }
}
