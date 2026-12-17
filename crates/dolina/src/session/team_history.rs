//! Persist only the links and events missing from the members' own stage logs.
//! Row ids are local to a driver replay. The parent's MCP call id survives it.
mod legacy;
use super::*;
use crate::{crew::development::Progress, workspace::subagents::Team};
use agent_core::{ConversationId, ConversationStore, GroupLink, Record};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, BufReader},
    rc::Rc,
};

#[derive(Serialize, Deserialize)]
struct Archive {
    call: String,
    members: Vec<ConversationId>,
    progress: Progress,
}

impl Archive {
    fn save(&self, store: &ConversationStore, room: ConversationId) -> io::Result<()> {
        let dir = directory(store, room);
        fs::create_dir_all(&dir)?;
        let file = tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer(file.as_file(), self)?;
        file.as_file().sync_all()?;
        file.persist(dir.join(format!("{:x}.json", Sha256::digest(self.call.as_bytes()))))?;
        Ok(())
    }

    fn validate(&mut self) -> io::Result<()> {
        let n = self.members.len();
        let p = &mut self.progress;
        if self.call.is_empty()
            || !(1..=crate::crew::STAGE_MAX).contains(&n)
            || (!p.roles.is_empty() && p.roles.len() != n)
            || p.owners.values().any(|i| *i >= n)
            || p.checks.iter().any(|(i, _)| *i >= n)
            || self.members.iter().collect::<BTreeSet<_>>().len() != n
            || p.tasks.len() != n
            || p.inbox.len() != n
            || !(1..=n).contains(&p.initial_count)
            || (p.initial_count == 1) != p.resumed.is_some()
            || p.events.iter().any(|(i, _, _)| *i >= n)
            || p.inbox
                .iter()
                .flatten()
                .flatten()
                .any(|d| d.from.is_some_and(|i| i >= n))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "子智能体记录不完整",
            ));
        }
        // An interrupted call has no workers after restart.
        for i in 0..n {
            if !matches!(p.last(i), Some("已完成" | "未完成" | "已停止")) {
                p.phase(i, "已停止");
                p.failed = true;
            }
        }
        Ok(())
    }
}

fn directory(store: &ConversationStore, room: ConversationId) -> PathBuf {
    store.root().join(room.to_string()).join("subagents")
}

struct History {
    meta: ConversationMeta,
    agent: AgentKind,
    stages: Vec<Vec<Record>>,
}

pub(super) struct SavedTeam {
    call: String,
    progress: Progress,
    members: Vec<History>,
}

fn read(store: &ConversationStore, room: ConversationId, path: &Path) -> io::Result<SavedTeam> {
    let mut archive: Archive = serde_json::from_reader(BufReader::new(fs::File::open(path)?))?;
    archive.validate()?;
    let mut members = Vec::new();
    for id in archive.members {
        let meta = store.load(id)?;
        if meta.group != Some(GroupLink::Member { room }) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "子智能体所属会话不匹配",
            ));
        }
        let agent = AgentKind::from_id(&meta.agent).ok_or(io::ErrorKind::InvalidData)?;
        let stages = Vec::new(); // Indexed members load only when opened or resumed.
        members.push(History {
            meta,
            agent,
            stages,
        });
    }
    Ok(SavedTeam {
        call: archive.call,
        progress: archive.progress,
        members,
    })
}

pub(super) fn load(
    store: &ConversationStore,
    room: ConversationId,
    stages: &[Vec<Record>],
) -> Vec<SavedTeam> {
    let mut teams = read_index(store, room);
    legacy::recover(store, room, stages, &mut teams);
    teams
}

fn read_index(store: &ConversationStore, room: ConversationId) -> Vec<SavedTeam> {
    let files = match fs::read_dir(directory(store, room)) {
        Ok(files) => files,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            log::warn!("读取子智能体目录失败：{e}");
            return Vec::new();
        }
    };
    files
        .flatten()
        .filter_map(|file| {
            let path = file.path();
            if path.extension()? != "json" {
                return None;
            }
            read(store, room, &path)
                .inspect_err(|e| log::warn!("读取子智能体记录失败：{e}"))
                .ok()
        })
        .collect()
}

impl Session {
    fn team_call(&self, user: u64) -> Option<&str> {
        let row = crate::timeline::team_row(self, user)?;
        let ItemKind::Tool(tool) = &self.items[row].kind else {
            return None;
        };
        (!tool.call_id.is_empty()).then_some(tool.call_id.as_str())
    }

    pub(super) fn team_turns(&self) -> HashMap<String, u64> {
        self.items
            .iter()
            .filter(|item| matches!(item.kind, ItemKind::User { .. }))
            .filter_map(|item| Some((self.team_call(item.id)?.to_owned(), item.id)))
            .collect()
    }

    pub(crate) fn save_team(&self, user: u64, cx: &mut Context<Self>) -> bool {
        let (Some(room), Some(call), Some(team)) = (
            self.conversation_id(),
            self.team_call(user),
            self.development_log.get(&user),
        ) else {
            return false;
        };
        let Some(members) = team
            .members
            .iter()
            .map(|m| m.read(cx).conversation_id())
            .collect::<Option<Vec<_>>>()
        else {
            return false;
        };
        let archive = Archive {
            call: call.into(),
            members,
            progress: (*team.progress).clone(),
        };
        if let Err(e) = archive.save(&store::conversation_store(), room) {
            cx.emit(SessionEvent::Notify(
                format!("保存子智能体记录失败：{e}").into(),
            ));
        }
        true
    }

    pub(crate) fn load_member_history(&mut self, cx: &mut Context<Self>) {
        if self.loading { return; }
        let Some(dir) = self.member_history.clone() else { return };
        self.loading = true;
        cx.spawn(async move |this,cx| {
            let stages = cx.background_spawn(async move { StageLog::read_stages(&dir) }).await;
            let _ = this.update(cx, |member,cx| {
                member.loading = false;
                member.member_history = None;
                member.runner.driver_mut().restore(None, &stages);
                if stages.is_empty() {
                    member.runner.note(Level::Warning, "子智能体的本地对话记录不可用".into());
                }
                member.sync_rows(None, cx);
                cx.notify();
            });
        }).detach();
    }

    pub(crate) fn member_dialogue(&self) -> Vec<(String,String)> {
        let line = |kind: &ItemKind| match kind {
            ItemKind::Assistant { text, .. } => Some(("成员".into(), text.clone())),
            ItemKind::User { text } => Some(("任务".into(), text.clone())),
            _ => None,
        };
        if let Some(dir) = &self.member_history {
            let mut driver = self.agent.adapter().create_driver(DriverOptions {
                title: None, resume: None, mode: PermissionMode::ReadOnly,
            });
            driver.restore(None, &StageLog::read_stages(dir));
            driver.items().iter().rev().filter_map(|item| line(&item.kind)).collect()
        } else {
            self.items.iter().rev().filter_map(|item| line(&item.kind)).collect()
        }
    }

    pub(super) fn restore_teams(&mut self, mut teams: Vec<SavedTeam>, cx: &mut Context<Self>) {
        if teams.is_empty() {
            return;
        }
        let turns = self.team_turns();
        // Directory enumeration is unordered. Recover the original member
        // before its continuations when replaying pre-icon archives.
        teams.sort_by_key(|saved| turns.get(&saved.call).copied());
        let mut palette = crate::workspace::subagents::Palette::default();
        for mut saved in teams {
            let Some(&user) = turns.get(&saved.call) else {
                continue;
            };
            palette.assign(&mut saved.progress);
            for (i, history) in saved.members.iter().enumerate() {
                palette.remember(&saved.progress, i, history.meta.id);
            }
            let members = saved
                .members
                .into_iter()
                .map(|history| {
                    cx.new(|cx| {
                        // No resume, process, queue, extension or native provider lookup.
                        let mut member = Session::member(
                            history.meta.cwd.clone(),
                            history.agent,
                            self.conversation_id(),
                            cx,
                        );
                        if history.stages.is_empty() {
                            member.member_history = Some(store::conversation_store().active_stages(&history.meta));
                        } else {
                            member.runner.driver_mut().restore(None, &history.stages);
                        }
                        member.resume.clone_from(&history.meta.resume);
                        member.record = Some(history.meta.clone());
                        member.route = history.meta.model_route.map(|(provider, id)| {
                            cx.global::<AgentHost>()
                                .choices(history.agent, Some(&(provider.clone(), id.clone())))
                                .into_iter()
                                .find(|m| m.provider == provider && m.id == id)
                                .unwrap_or(ModelInfo {
                                    provider,
                                    id,
                                    ..Default::default()
                                })
                        });
                        member.sync_rows(None, cx);
                        member
                    })
                })
                .collect();
            self.development_log.insert(
                user,
                Team {
                    members,
                    progress: Rc::new(saved.progress),
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crew::development::Dispatch;
    #[test]
    fn interrupted_team_replays_without_foreign_or_invalid_members() {
        let root = tempfile::tempdir().unwrap();
        let store = ConversationStore::new(root.path());
        let room = ConversationId::new_v4();
        assert!(load(&store, room, &[]).is_empty());
        let mut members = vec![];
        for _ in 0..2 {
            let mut meta = ConversationMeta::new(
                "member".into(),
                root.path().into(),
                root.path().into(),
                "pi".into(),
                1,
            );
            meta.group = Some(GroupLink::Member { room });
            store.create(&meta).unwrap();
            members.push(meta.id);
        }
        let mut progress = Progress {
            initial_count: 2,
            tasks: vec!["one".into(), "two".into()],
            inbox: vec![
                vec![],
                vec![vec![Dispatch {
                    from: Some(0),
                    kind: "提问".into(),
                    text: "name?".into(),
                }]],
            ],
            ..Default::default()
        };
        progress.phase(0, "已完成");
        progress.phase(1, "沟通中");
        let mut saved = Archive {
            call: "../tool/1".into(),
            members,
            progress,
        };
        saved.save(&store, room).unwrap();
        let foreign = ConversationId::new_v4();
        saved.save(&store, foreign).unwrap();
        assert!(load(&store, foreign, &[]).is_empty());
        saved.call = "bad".into();
        saved.progress.inbox[1][0][0].from = Some(999);
        saved.save(&store, room).unwrap();
        fs::write(directory(&store, room).join("broken.json"), "{").unwrap();
        let results = load(&store, room, &[]);
        assert_eq!(results.len(), 1);
        let p = &results[0].progress;
        assert_eq!(p.last(0), Some("已完成"));
        assert_eq!(p.last(1), Some("已停止"));
        assert_eq!(p.inbox[1][0][0].text, "name?");
        assert!(p.failed && p.active.is_empty());
    }
}
