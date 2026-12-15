use super::*;
use agent_core::{ModelInfo, NativeResume};

fn history(s: &Session, cx: &App) -> Vec<(String, u64, usize)> {
    let mut rows = vec![];
    for (&turn, team) in s.development_log.iter().rev() {
        if Some(turn) == user_id(s) {
            continue;
        }
        for (i, m) in team.members.iter().enumerate() {
            let m = m.read(cx);
            if team.progress.last(i) == Some("已完成")
                && let Some(id) = m.conversation_id()
            {
                rows.push((id.to_string(), turn, i));
            }
        }
    }
    rows
}

pub(in crate::workspace::crew::calls) fn roster(
    s: &Session,
    roles: &[data::Role],
    cx: &App,
) -> Result<String, String> {
    if !s.may_continue_development() {
        return Err("当前会话不支持开发".into());
    }
    let prior=history(s,cx).into_iter().take(48).map(|(key,turn,i)|{
        let p=&s.development_log[&turn].progress;
        serde_json::json!({"key":key,"name":p.name(i),"task":p.tasks[i].chars().take(200).collect::<String>(),
            "files":p.owners.iter().filter(|(_,owner)|**owner==i).map(|(path,_)|path).collect::<Vec<_>>()})
    }).collect::<Vec<_>>();
    let available=roles.iter().filter(|r|call::developer(r)).map(|r|
        serde_json::json!({"name":r.name,"purpose":r.desc,"engine":r.engine,"model":r.model})
    ).collect::<Vec<_>>();
    Ok(serde_json::json!({"roles":available,"previous_newest_first":prior}).to_string())
}

pub(super) struct Choice {
    pub agent: AgentKind,
    pub model: Option<ModelInfo>,
    pub role: Option<data::Role>,
    pub reference: Option<NativeResume>,
}

impl Choice {
    pub fn resolve(s: &Session, role: Option<&data::Role>, cx: &App) -> Result<Self, String> {
        let Some(role) = role else {
            return Ok(Self {
                agent: s.agent,
                model: s.model(cx),
                role: None,
                reference: None,
            });
        };
        let agent = AgentKind::from_id(&role.engine)
            .filter(|a| call::developer(role) && cx.global::<AgentHost>().usable(*a))
            .ok_or_else(|| format!("{} 需要允许自动调用、读取项目和可用的只读引擎", role.name))?;
        let model = if role.model.is_empty() {
            cx.global::<AgentHost>().default_choice(agent)
        } else {
            Some(
                Group::models_for(agent, cx)
                    .into_iter()
                    .find(|m| {
                        m.id == role.model
                            && (role.provider.is_empty() || m.provider == role.provider)
                    })
                    .ok_or_else(|| format!("{} 指定的模型 {} 不可用", role.name, role.model))?,
            )
        };
        Ok(Self {
            agent,
            model,
            role: Some(role.clone()),
            reference: None,
        })
    }
    pub fn resume(
        s: &Session,
        roles: &[&data::Role],
        key: &str,
        cx: &App,
    ) -> Result<(Self, String, String), String> {
        let (_, turn, i) = history(s, cx)
            .into_iter()
            .find(|(id, _, _)| id == key)
            .ok_or("找不到本对话的已完成成员，请用 list_developers 获取准确 key")?;
        let team = &s.development_log[&turn];
        let old = team.members[i].read(cx);
        let p = &team.progress;
        let pinned = p.roles.get(i).and_then(Option::as_ref);
        let role = pinned
            .map(|pin| {
                roles
                    .iter()
                    .copied()
                    .find(|r| r.pin() == *pin)
                    .ok_or("原智能体授权或版本已变化，请重新分工")
            })
            .transpose()?;
        let mut choice = Self::resolve(s, role, cx)?;
        choice.agent = old.agent;
        if !dev::supported(old.agent) || !cx.global::<AgentHost>().usable(old.agent) {
            return Err("原成员引擎不可用".into());
        }
        choice.model = old.model(cx).or(choice.model.filter(|_| role.is_some()));
        let name = p.name(i);
        if old.agent == AgentKind::Pi {
            choice.reference = Some(old.fork_source().ok_or("原成员缺少可续接的 Pi 历史")?);
        }
        // Providers without native branching receive only the selected member's
        // own conversation. Never forward an unrelated member's private log.
        let context = if choice.reference.is_none() {
            let mut lines = vec![];
            let mut remaining = 24000;
            for item in old.items.iter().rev() {
                let (speaker, text) = match &item.kind {
                    ItemKind::Assistant { text, .. } => ("成员", text),
                    ItemKind::User { text } => ("任务", text),
                    _ => continue,
                };
                let part = text.chars().take(remaining.min(6000)).collect::<String>();
                remaining -= part.chars().count();
                lines.push(format!("{speaker}：{part}"));
                if remaining == 0 {
                    break;
                }
            }
            lines.reverse();
            lines.join("\n")
        } else {
            String::new()
        };
        Ok((choice, name, context))
    }

    pub fn create(
        self,
        root: dev::scratch::Root,
        room: agent_core::ConversationId,
        cx: &mut Context<Workspace>,
    ) -> Result<Entity<Session>, String> {
        let dir = root.path().join("source");
        let reference = if let Some(reference) = self.reference {
            let id = uuid::Uuid::new_v4().to_string();
            let path = crate::store::conversation_store()
                .stages(room)
                .with_file_name(format!("member-{id}.jsonl"));
            agent_pi::fork_member(
                &reference,
                &path,
                &id,
                &chrono::Utc::now().to_rfc3339(),
                &dir,
            )
            .map_err(|e| format!("续接原成员失败：{e}"))?;
            Some(NativeResume::Provider {
                id,
                path: Some(path),
            })
        } else {
            None
        };
        let member = cx.new(|cx| {
            let mut member = Session::member(dir, self.agent, Some(room), cx);
            member.development_root = Some(root);
            member.extension_overrides.memory_off = !self.role.as_ref().is_some_and(|r| r.memory);
            member
        });
        member.update(cx, |m, cx| {
            if let Some(model) = self.model {
                m.apply_route(model, cx)?;
            }
            if let Some(reference) = reference {
                m.inherit_member(reference);
            }
            Ok::<_, String>(())
        })?;
        Ok(member)
    }
}
