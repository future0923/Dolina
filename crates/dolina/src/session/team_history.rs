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
            || if p.delegated {
                p.initial_count != n || p.resumed.is_some() || p.job_id.is_some()
            } else {
                (p.initial_count == 1) != p.resumed.is_some()
            }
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

// Read the most recent public update of this turn. A development response may
// include an entire patch; only show its human-readable message.
fn member_note<'a>(
    items: impl Iterator<Item = &'a ItemKind>,
    delegated: bool,
    failed: bool,
) -> String {
    let mut reply = None;
    let mut preparing = false;
    for item in items {
        match item {
            ItemKind::User { .. } => break,
            ItemKind::Notice {
                level: Level::Error,
                text,
            } if failed => return compact(text),
            ItemKind::Assistant { text, streaming }
                if reply.is_none() && !text.trim().is_empty() =>
            {
                let (progress, text) = crate::crew::call::split_progress(text);
                let structured = !delegated && (text.starts_with('{') || text.starts_with("```"));
                // Keep the last public update while the patch streams. On failure
                // leave room for the error instead of showing an unfinished update.
                preparing |= structured && *streaming;
                if preparing || text.is_empty() {
                    if !failed {
                        reply = progress.map(compact);
                    }
                } else if structured {
                    reply = Some(match crate::crew::development::Proposal::parse(text) {
                        Ok(report) => match report.ask {
                            Some(ask) => compact(&ask.question),
                            None => compact(report.message.trim().lines().next().unwrap_or_default()),
                        },
                        Err(reason) => compact(&reason),
                    });
                } else if let Some(result) = text
                    .strip_prefix("结论：")
                    .or_else(|| text.strip_prefix("结论:"))
                {
                    reply = result.trim().lines().next().map(compact);
                } else {
                    reply = Some(compact(text));
                }
                if reply.is_some() && !failed {
                    break;
                }
            }
            _ => {}
        }
    }
    match reply {
        Some(note) => note,
        None if preparing && !failed => "正在整理修改".into(),
        None => String::new(),
    }
}

fn compact(text: &str) -> String {
    let mut chars = text
        .split_whitespace()
        .flat_map(|word| word.chars().chain([' ']));
    let mut note = chars.by_ref().take(512).collect::<String>();
    if chars.next().is_some() {
        note.push('…');
    }
    note.truncate(note.trim_end().len());
    note
}

impl Session {
    // A restored transcript may be large. Only replay visible members on a
    // background thread and retain the excerpt, not a second transcript.
    pub(crate) fn member_preview(
        member: &Entity<Session>,
        parent: &Entity<Session>,
        anchor: u64,
        delegated: bool,
        failed: bool,
        cx: &mut App,
    ) -> String {
        let current = member.read(cx);
        if current.member_history.is_none() {
            return member_note(
                current.items.iter().rev().map(|item| &item.kind),
                delegated,
                failed,
            );
        }
        if let Some(note) = &current.archived_preview {
            return note.clone();
        }
        let owner = parent.downgrade();
        let target = member.downgrade();
        cx.defer(move |cx| {
            let _ = target.update(cx, |session, cx| {
                let Some(dir) = session.member_history.clone() else {
                    return;
                };
                if session.archived_preview.is_some() {
                    return;
                }
                session.archived_preview = Some(String::new());
                let agent = session.agent;
                cx.spawn(async move |this, cx| {
                    let note = cx
                        .background_spawn(async move {
                            let mut driver = agent.adapter().create_driver(DriverOptions {
                                title: None,
                                resume: None,
                                mode: PermissionMode::ReadOnly,
                            });
                            driver.restore(None, &StageLog::read_stages(&dir));
                            member_note(
                                driver.items().iter().rev().map(|item| &item.kind),
                                delegated,
                                failed,
                            )
                        })
                        .await;
                    let _ = this.update(cx, |member, _| member.archived_preview = Some(note));
                    let _ = owner.update(cx, |parent, cx| parent.refresh_team(anchor, cx));
                })
                .detach();
            });
        });
        String::new()
    }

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
            .filter(|item| matches!(item.kind, ItemKind::User { .. }) || crate::timeline::delegation(item).is_some())
            .filter_map(|item| Some((self.team_call(item.id)?.to_owned(), item.id)))
            .collect()
    }

    pub(crate) fn publish_team(&self, anchor: u64, cx: &mut Context<Self>) -> bool {
        let saved = self.save_team(anchor, cx);
        self.refresh_team(anchor, cx);
        saved
    }

    pub(crate) fn refresh_team(&self, anchor: u64, cx: &mut Context<Self>) {
        if let Some(index) = crate::timeline::team_row(self, anchor) {
            self.scroller.update(cx, |scroll, cx| scroll.remeasure_items(index..index + 1, cx));
        }
        cx.notify();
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

    pub(super) fn restore_teams(&mut self, teams: Vec<SavedTeam>, cx: &mut Context<Self>) {
        self.install_teams(teams, cx);
        let Some(room) = self.conversation_id() else { return };
        let calls = self.items.iter().filter_map(|item| {
            if self.development_log.contains_key(&item.id) { return None; }
            let ItemKind::Tool(tool) = &item.kind else { return None };
            if tool.status != ToolStatus::Done || tool.call_id.is_empty() { return None; }
            let tasks = crate::timeline::delegation(item)?["tasks"].as_array()?;
            if !(1..=crate::crew::STAGE_MAX).contains(&tasks.len()) { return None; }
            let tasks = tasks.iter().map(|t| Some(t.as_str()?.trim().to_owned())).collect::<Option<Vec<_>>>()?;
            Some((tool.call_id.clone(), tasks))
        }).collect::<Vec<_>>();
        if calls.is_empty() { return; }
        let linked = self.development_log.values().flat_map(|team| &team.members)
            .filter_map(|m| m.read(cx).conversation_id()).collect();
        cx.spawn(async move |this, cx| {
            let teams = cx.background_spawn(async move {
                legacy::delegates(&store::conversation_store(), room, calls, linked)
            }).await;
            let _ = this.update(cx, |s, cx| {
                if s.conversation_id() == Some(room) && !teams.is_empty() {
                    s.install_teams(teams, cx);
                    cx.notify();
                }
            });
        }).detach();
    }

    fn install_teams(&mut self, mut teams: Vec<SavedTeam>, cx: &mut Context<Self>) {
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
            if self.development_log.contains_key(&user)
                || self.row(user).is_none_or(|item| crate::timeline::delegation(item).is_some() != saved.progress.delegated)
            {
                continue;
            }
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
            if let Some(index) = crate::timeline::team_row(self, user) {
                self.scroller.update(cx, |scroll, cx| scroll.remeasure_items(index..index + 1, cx));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crew::development::Dispatch;

    #[test]
    fn preview_uses_public_text_from_this_turn_and_hides_proposal_payloads() {
        let reply = |s: &str| ItemKind::Assistant {
            text: s.into(),
            streaming: false,
        };
        let mut items = vec![
            reply("上一轮"),
            ItemKind::User {
                text: "新任务".into(),
            },
            ItemKind::Reasoning {
                text: "思考内容".into(),
                streaming: true,
            },
        ];
        assert!(member_note(items.iter().rev(), true, false).is_empty());
        items.push(reply("进度"));
        items.push(reply("已完成\n检查"));
        assert_eq!(member_note(items.iter().rev(), true, false), "已完成 检查");
        items.push(ItemKind::Notice {
            level: Level::Error,
            text: "构建失败".into(),
        });
        assert_eq!(member_note(items.iter().rev(), true, true), "构建失败");
        items.push(reply(
            r#"{"message":"修复边界","edits":[{"path":"a","before":"x","after":"y"}]}"#,
        ));
        assert_eq!(member_note(items.iter().rev(), false, false), "修复边界");
        items.push(ItemKind::Assistant {
            text: r#"{"message":"草稿"#.into(),
            streaming: true,
        });
        assert_eq!(
            member_note(items.iter().rev(), false, false),
            "正在整理修改"
        );
    }

    #[test]
    fn member_reports_use_the_latest_progress_then_only_the_conclusion() {
        let reply = |text: &str| ItemKind::Assistant { text: text.into(), streaming: false };
        let mut items = vec![reply("进展：已找到入口。"), reply("进展：正在核对保存位置。")];
        assert_eq!(member_note(items.iter().rev(), true, false), "正在核对保存位置。");
        items.push(reply("结论：返回设置页才能保存。\n\n证据位置和复核步骤。"));
        assert_eq!(member_note(items.iter().rev(), true, false), "返回设置页才能保存。");
        let joined = reply("进展：正在核对。\r\n\r\n结论: 已核实。\n附录\n结论：示例");
        assert_eq!(member_note([&joined].into_iter(), true, false), "已核实。");
        let exact = reply(r#"{"value":"结论：全文保留"}"#);
        assert_eq!(member_note([&exact].into_iter(), true, false), r#"{"value":"结论：全文保留"}"#);
    }

    #[test]
    fn development_updates_survive_streaming_and_preserve_the_full_proposal() {
        let progress = ItemKind::Assistant { text: "进展：已定位空值分支。".into(), streaming: false };
        let pending = ItemKind::Assistant { text: r#"{"message":"修正"#.into(), streaming: true };
        assert_eq!(member_note([&pending, &progress].into_iter(), false, false), "已定位空值分支。");
        let text = concat!("进展：已定位空值分支。\n\n",
            r#"{"message":"已提出空值修复。\n建议补测空字符串。","edits":[{"path":"a","before":"x","after":"y"}]}"#);
        let proposal = crate::crew::development::Proposal::parse(text).unwrap();
        assert!(proposal.message.contains("建议补测"));
        assert_eq!(proposal.edits().count(), 1);
        let done = ItemKind::Assistant { text: text.into(), streaming: false };
        assert_eq!(member_note([&done].into_iter(), false, false), "已提出空值修复。");
        assert!(member_note([&progress].into_iter(), true, true).is_empty());
        let error = ItemKind::Notice { level: Level::Error, text: "连接中断".into() };
        assert_eq!(member_note([&error, &progress].into_iter(), false, true), "连接中断");
    }

    #[test]
    fn single_delegation_does_not_require_a_development_resume() {
        let mut archive = Archive {
            call: "solo".into(),
            members: vec![ConversationId::new_v4()],
            progress: Progress {
                delegated: true,
                initial_count: 1,
                tasks: vec!["检查接口".into()],
                inbox: vec![vec![]],
                ..Default::default()
            },
        };
        archive.progress.phase(0, "等待确认");
        archive.validate().unwrap();
        assert_eq!(archive.progress.last(0), Some("已停止"));
        assert!(archive.progress.failed);
        archive.progress.delegated = false;
        assert!(archive.validate().is_err());
    }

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
