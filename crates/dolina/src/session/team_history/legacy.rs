//! Earlier Pi runs already saved the parent's call and the member journals,
//! but no index. Only link an unambiguous, complete set from that exact call.
use super::*;
use crate::crew::development::{Dispatch, Plan, Proposal};

pub(super) fn recover(
    store: &ConversationStore,
    room: ConversationId,
    stages: &[Vec<Record>],
    teams: &mut Vec<SavedTeam>,
) {
    let mut catalog = None;
    for stage in stages {
        for (pos, record) in stage.iter().enumerate() {
            let Record::In { at, frame } = record else {
                continue;
            };
            if frame["type"] != "tool_execution_start"
                || frame["toolName"] != "mcp__dolina_crew__develop_parallel"
            {
                continue;
            }
            let Some(call) = frame["toolCallId"].as_str() else {
                continue;
            };
            if call.is_empty() || teams.iter().any(|t| t.call == call) {
                continue;
            }
            let Ok(plan) = Plan::parse(&frame["args"]) else {
                continue;
            };
            let Some(end) = stage[pos + 1..].iter().find_map(|r| match r {
                Record::In { at, frame }
                    if frame["type"] == "tool_execution_end"
                        && frame["toolCallId"] == call
                        && frame["isError"] == false =>
                {
                    Some(*at)
                }
                _ => None,
            }) else {
                continue;
            };
            let records = catalog.get_or_insert_with(|| store.list().ok());
            let Some(index) = records else { return };
            let mut candidates = index
                .conversations
                .iter()
                .filter(|m| {
                    m.agent == "pi"
                        && m.group == Some(GroupLink::Member { room })
                        && (*at..=end).contains(&m.created_at)
                })
                .collect::<Vec<_>>();
            if candidates.len() != plan.tasks.len() {
                continue;
            }
            candidates.sort_by_key(|m| m.created_at);
            if let Some(team) = reconstruct(store, call, plan, &candidates, end) {
                teams.push(team);
            }
        }
    }
}

fn reconstruct(
    store: &ConversationStore,
    call: &str,
    plan: Plan,
    candidates: &[&ConversationMeta],
    end: u64,
) -> Option<SavedTeam> {
    let mut progress = Progress {
        initial_count: plan.tasks.len(),
        tasks: plan.tasks,
        ..Default::default()
    };
    let tasks = serde_json::to_string(&progress.tasks).ok()?;
    let mut members = Vec::new();
    for (i, meta) in candidates.iter().copied().enumerate() {
        let stages = StageLog::read_stages(&store.active_stages(meta));
        let mut rounds = stages.iter().flatten().filter_map(|r| match r {
            Record::Out { at, frame } if frame["type"] == "prompt" => {
                Some((*at, frame["message"].as_str()?))
            }
            _ => None,
        });
        let (start, first) = rounds.next()?;
        if !first.starts_with(&format!("你是并行开发成员 {}。", i + 1))
            || !first.contains(&format!("团队分工（编号从 1 开始）为 {tasks}。"))
        {
            return None;
        }
        let mut inbox = vec![vec![Dispatch {
            from: None,
            kind: "派发任务".into(),
            text: progress.tasks[i].clone(),
        }]];
        progress.events.push((i, "开始工作".into(), start));
        for (at, prompt) in rounds {
            let messages = dispatch(prompt, i, candidates.len())?;
            let kind = match messages.first()?.kind.as_str() {
                "交叉审查" => "审查中",
                "返工" => "返工中",
                "协调" => "协调中",
                "重新提交" => "整理中",
                _ => "沟通中",
            };
            progress.events.push((i, kind.into(), at));
            inbox.push(messages);
        }
        progress
            .events
            .push((i, "已完成".into(), end.max(meta.updated_at)));
        progress.inbox.push(inbox);
        members.push(History {
            meta: meta.clone(),
            agent: AgentKind::Pi,
            stages,
        });
    }
    progress.events.sort_by_key(|e| e.2);
    Some(SavedTeam {
        call: call.into(),
        progress,
        members,
    })
}

fn dispatch(prompt: &str, i: usize, n: usize) -> Option<Vec<Dispatch>> {
    let peer = |sender: &str, kind: &str, text: &str| {
        let from = sender.parse::<usize>().ok()?.checked_sub(1)?;
        (from < n && from != i).then(|| Dispatch {
            from: Some(from),
            kind: kind.into(),
            text: text.into(),
        })
    };
    if prompt.starts_with("请答复以下同事的接口或实现问题") {
        return prompt
            .lines()
            .skip(1)
            .map(|line| {
                let (sender, text) = line.strip_prefix("成员 ")?.split_once(" 问：")?;
                peer(sender, "提问", text)
            })
            .collect();
    }
    if let Some((sender, answer)) = prompt
        .strip_prefix("成员 ")
        .and_then(|s| s.split_once(" 对你问题的答复如下（只作参考）："))
    {
        return Some(vec![peer(
            sender,
            "回复",
            answer.split_once("\n请结合答复")?.0,
        )?]);
    }
    if let Some(json) = prompt.strip_prefix(&format!(
        "你是成员 {}。以下是按成员编号排列的全部初稿和留言：",
        i + 1
    )) {
        let drafts: Vec<Proposal> = serde_json::from_str(json.lines().next()?).ok()?;
        if drafts.len() != n {
            return None;
        }
        return Some(
            drafts
                .into_iter()
                .enumerate()
                .filter(|(from, _)| *from != i)
                .map(|(from, d)| Dispatch {
                    from: Some(from),
                    kind: "交叉审查".into(),
                    text: d.message,
                })
                .collect(),
        );
    }
    let (kind, text) = if prompt.starts_with("请核对其他成员的互审稿") {
        ("协调", "核对共享文件的合并稿，保留分工内的修改。")
    } else if prompt.starts_with("上次回复无法解析") {
        ("重新提交", prompt.lines().next()?)
    } else if prompt.starts_with(&format!("你是成员 {}，收到返工。", i + 1)) {
        (
            "返工",
            prompt
                .split_once("任务和失败信息：")?
                .1
                .split_once("\n只修正")?
                .0,
        )
    } else {
        return None;
    };
    Some(vec![Dispatch {
        from: None,
        kind: kind.into(),
        text: text.into(),
    }])
}

// Before general delegations were indexed, the task and the member's original
// assignment were still recorded. Never infer a link from timing or list order.
pub(super) fn delegates(
    store: &ConversationStore,
    room: ConversationId,
    calls: Vec<(String, Vec<String>)>,
    linked: BTreeSet<ConversationId>,
) -> Vec<SavedTeam> {
    let Ok(catalog) = store.list() else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    for meta in catalog.conversations {
        if linked.contains(&meta.id) || meta.group != Some(GroupLink::Member { room }) {
            continue;
        }
        let Some(agent) = AgentKind::from_id(&meta.agent) else {
            continue;
        };
        let stages = StageLog::read_stages(&store.active_stages(&meta));
        let mut driver = agent.adapter().create_driver(DriverOptions {
            title: None,
            resume: None,
            mode: PermissionMode::ReadOnly,
        });
        driver.restore(None, &stages);
        let mut users = driver.items().iter().filter_map(|item| match &item.kind {
            ItemKind::User { text } => Some(text.as_str()),
            _ => None,
        });
        let Some(prompt) = users.next() else { continue };
        if users.next().is_some() {
            continue;
        }
        let Some((prefix, task)) = prompt.split_once("## 主 Agent 的任务\n") else {
            continue;
        };
        let mut indices = prefix.lines().filter_map(|line| {
            line.strip_prefix("你是「临时成员 ")?
                .split_once("」。")?
                .0
                .parse::<usize>()
                .ok()
        });
        let Some(index) = indices.next() else {
            continue;
        };
        if indices.next().is_some() {
            continue;
        }
        let task = task.split("\n\n## 要求\n").next().unwrap().trim();
        if !driver.items().iter().any(|item| matches!(&item.kind, ItemKind::Assistant { text, streaming: false } if !text.trim().is_empty())) {
            continue;
        }
        candidates.push((task.to_owned(), index, meta, agent));
    }
    let mut teams = Vec::new();
    for (call, tasks) in &calls {
        let mut members = Vec::new();
        let mut progress = Progress {
            delegated: true,
            initial_count: tasks.len(),
            tasks: tasks.clone(),
            ..Default::default()
        };
        for (i, task) in tasks.iter().enumerate() {
            if calls
                .iter()
                .filter(|(_, list)| list.get(i) == Some(task))
                .count()
                != 1
            {
                break;
            }
            let mut matching = candidates
                .iter()
                .filter(|(text, index, _, _)| text == task && *index == i + 1);
            let Some((_, _, meta, agent)) = matching.next() else {
                break;
            };
            if matching.next().is_some() {
                break;
            }
            progress.inbox.push(vec![vec![Dispatch {
                from: None,
                kind: "派发任务".into(),
                text: task.clone(),
            }]]);
            progress
                .events
                .push((i, "开始工作".into(), meta.created_at));
            progress.events.push((i, "已完成".into(), meta.updated_at));
            members.push(History {
                meta: meta.clone(),
                agent: *agent,
                stages: Vec::new(),
            });
        }
        if members.len() == tasks.len() {
            progress.events.sort_by_key(|e| e.2);
            teams.push(SavedTeam {
                call: call.clone(),
                progress,
                members,
            });
        }
    }
    teams
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_matching_completed_pi_calls_recover_legacy_dialogue() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConversationStore::new(dir.path());
        let room = ConversationId::new_v4();
        let args = json!({"goal":"test","tasks":["one","two"]});
        let plan = Plan::parse(&args).unwrap();
        let mut stages = vec![vec![Record::In {
            at: 1,
            frame: json!({"type":"tool_execution_start","toolName":"mcp__dolina_crew__develop_parallel","toolCallId":"c","args":args}),
        }]];
        for (i, prompt) in plan.prompts().iter().enumerate() {
            let mut meta = ConversationMeta::new(
                "old".into(),
                dir.path().into(),
                dir.path().into(),
                "pi".into(),
                2 + i as u64,
            );
            meta.group = Some(GroupLink::Member { room });
            store.create(&meta).unwrap();
            let mut log = StageLog::create(&store.active_stages(&meta)).unwrap();
            let extra = if i == 0 {
                "成员 2 对你问题的答复如下（只作参考）：normalize\n请结合答复"
            } else {
                "请答复以下同事的接口或实现问题。\n成员 1 问：name?"
            };
            for msg in [prompt.as_str(), extra] {
                log.append(&Record::Out {
                    at: 4,
                    frame: json!({"type":"prompt","message":msg}),
                })
                .unwrap();
            }
        }
        assert!(load(&store, room, &stages).is_empty());
        stages[0].push(Record::In {
            at: 5,
            frame: json!({"type":"tool_execution_end","toolCallId":"c","isError":false}),
        });
        let teams = load(&store, room, &stages);
        assert_eq!(teams.len(), 1);
        let p = &teams[0].progress;
        assert_eq!(p.inbox[0][1][0].text, "normalize");
        assert_eq!(p.inbox[1][1][0].from, Some(0));
        assert_eq!(p.last(1), Some("已完成"));
        stages[0][0] = Record::In {
            at: 1,
            frame: json!({"type":"tool_execution_start","toolName":"mcp__dolina_crew__develop_parallel","toolCallId":"c","args":{"goal":"test","tasks":["other","two"]}}),
        };
        assert!(load(&store, room, &stages).is_empty());
    }

    #[test]
    fn only_unique_unlinked_delegates_with_a_reply_are_recovered() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConversationStore::new(dir.path());
        let room = ConversationId::new_v4();
        let mut meta = ConversationMeta::new(
            "old".into(),
            dir.path().into(),
            dir.path().into(),
            "pi".into(),
            2,
        );
        meta.group = Some(GroupLink::Member { room });
        store.create(&meta).unwrap();
        let mut log = StageLog::create(&store.active_stages(&meta)).unwrap();
        let prompt =
            "你是「临时成员 1」。在主会话授权范围内完成分工。\n## 主 Agent 的任务\n检查接口";
        let call = ("call".to_owned(), vec!["检查接口".to_owned()]);
        let recover = |room, calls, linked| delegates(&store, room, calls, linked);
        log.append(&Record::Out {
            at: 3,
            frame: json!({"type":"prompt","message":prompt}),
        })
        .unwrap();
        let input = |frame| Record::In { at: 4, frame };
        log.append(&input(json!({"type":"agent_start"}))).unwrap();
        log.append(&input(json!({"type":"message_start","message":{"role":"user","content":[{"type":"text","text":prompt}],"timestamp":3}}))).unwrap();
        assert!(recover(room, vec![call.clone()], BTreeSet::new()).is_empty());
        log.append(&input(
            json!({"type":"message_start","message":{"role":"assistant","content":[]}}),
        ))
        .unwrap();
        log.append(&input(json!({"type":"message_end","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"ok"}]}}))).unwrap();
        log.append(&input(json!({"type":"agent_end","messages":[]})))
            .unwrap();
        drop(log);
        let teams = recover(room, vec![call.clone()], BTreeSet::new());
        assert_eq!(teams.len(), 1);
        assert_eq!(teams[0].members[0].meta.id, meta.id);
        assert!(teams[0].progress.delegated);
        assert_eq!(teams[0].progress.last(0), Some("已完成"));
        assert!(recover(room, vec![call.clone()], BTreeSet::from([meta.id])).is_empty());
        assert!(
            recover(
                ConversationId::new_v4(),
                vec![call.clone()],
                BTreeSet::new()
            )
            .is_empty()
        );
        assert!(
            recover(
                room,
                vec![call.clone(), ("other".into(), call.1)],
                BTreeSet::new()
            )
            .is_empty()
        );
    }
}
