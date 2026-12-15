//! 主 Agent 自动调用: runs the agent a conversation's main agent called through
//! `peregrine-crew` and answers the call with the agent's reply. Each call is a
//! hidden read-only member `Session` sharing the desktop's agent slots; the
//! call itself shows as a step in the calling conversation's timeline.

mod development;

use super::*;
use super::runs::reply;
use crate::crew::call::{self, Request, Shown};
use crate::group::Group;
use crate::session::Submission;
use agent_core::{ApprovalChoice, QuestionAnswer};

pub(in crate::workspace) struct Calls {
    live: Vec<Live>,
    teams: Vec<development::Batch>,
}

struct Live {
    origin: WeakEntity<Session>,
    agent: AgentKind,
    session: Entity<Session>,
    reply: std::sync::mpsc::Sender<Result<String, String>>,
    users_before: usize,
    started: Instant,
    seen_busy: bool,
    notice: Option<String>,
    _subscriptions: [Subscription; 2],
}

impl Calls {
    /// Listens for calls when `on_disk`; tests start without the socket.
    pub(super) fn new(on_disk: bool, cx: &mut Context<Workspace>) -> Self {
        if on_disk {
            match call::serve() {
                Ok(requests) => cx.spawn(async move |this, cx| {
                    while let Ok(request) = requests.recv().await {
                        if this.update(cx, |workspace, cx| workspace.crew_call(request, cx)).is_err() { break; }
                    }
                }).detach(),
                Err(error) => log::warn!("agent calls are unavailable: {error}"),
            }
        }
        Self { live: vec![], teams: vec![] }
    }

    /// Agents running a call right now.
    pub(in crate::workspace) fn holding(&self) -> impl Iterator<Item = AgentKind> + '_ {
        self.live.iter().map(|live| live.agent).chain(self.teams.iter().flat_map(|team| team.holding()))
    }
}

impl Workspace {
    pub(in crate::workspace) fn crew_call(&mut self, request: Request, cx: &mut Context<Self>) {
        let answer = self.crew_call_start(&request, cx);
        if let Some(answer) = answer { let _ = request.reply.send(answer); }
    }

    /// Starts a call, or answers it right away.
    fn crew_call_start(&mut self, request: &Request, cx: &mut Context<Self>) -> Option<Result<String, String>> {
        let Some(origin) = self.open_sessions.iter().find(|session| format!("{:?}", session.entity_id()) == request.conversation).cloned() else {
            return Some(Err("找不到发起调用的对话。".into()));
        };
        if matches!(request.tool.as_str(), crate::crew::development::TOOL | crate::crew::development::FOLLOW_UP) {
            return self.start_development(origin, request, cx).err().map(Err);
        }
        let project = crate::extensions::canonical(origin.read(cx).project());
        let roles: Vec<data::Role> = self.crew.library.as_ref()
            .map(|library| call::callable(library.roles(), &project).into_iter().cloned().collect()).unwrap_or_default();
        let refs: Vec<&data::Role> = roles.iter().collect();
        if request.tool == crate::crew::development::HISTORY {
            return Some(development::roster(origin.read(cx), &roles, cx));
        }
        match request.tool.as_str() {
            "list_agents" => return Some(Ok(if roles.is_empty() { "没有可以调用的智能体。".into() } else { call::roster(&refs) })),
            "call_agent" => {}
            other => return Some(Err(format!("不支持 {other}"))),
        }
        let name = request.args["name"].as_str().unwrap_or_default().trim();
        let task = request.args["task"].as_str().unwrap_or_default().trim().to_owned();
        let Some(role) = roles.iter().find(|role| role.name == name).cloned() else {
            return Some(Err(format!("没有名为「{name}」的可调用智能体。可以调用：\n{}", call::roster(&refs))));
        };
        if task.is_empty() { return Some(Err("请在 task 里写明要它做什么。".into())); }
        let Some(agent) = AgentKind::from_id(&role.engine).filter(|agent| cx.global::<AgentHost>().usable(*agent)) else {
            return Some(Err(format!("{} 当前不可用。", engine_name(&role.engine))));
        };
        if !self.crew_slot(agent, cx) { return Some(Err("现在没有空闲的 Agent 名额，请稍后再调用或自己完成。".into())); }
        let model = if role.model.is_empty() { None } else {
            match Group::models_for(agent, cx).into_iter().find(|model| model.id == role.model && (role.provider.is_empty() || model.provider == role.provider)) {
                Some(model) => Some(model),
                None => return Some(Err(format!("找不到「{}」指定的模型 {}。", role.name, role.model))),
            }
        };
        let label = model.as_ref().map_or_else(|| "默认模型".to_owned(),
            |model| if model.name.trim().is_empty() { model.id.clone() } else { model.name.clone() });
        call::remember(Shown { name: role.name.clone(), task: task.clone(),
            source: format!("{} · {} · {label}", role.revision_name(), engine_name(&role.engine)) });
        let cwd = origin.read(cx).cwd.clone();
        let room = origin.read(cx).conversation_id();
        let session = cx.new(|cx| Session::member(cwd.clone(), agent, room, cx));
        session.update(cx, |session, cx| {
            if let Some(model) = model { session.set_model(model, cx); }
            session.extension_overrides.memory_off = !role.memory;
        });
        let users_before = session.read(cx).turns();
        let observe = cx.observe(&session, |this, member, cx| this.crew_call_changed(member, cx));
        let events = cx.subscribe(&session, |this, member, event: &SessionEvent, _| {
            if let SessionEvent::Notify(text) = event && let Some(live) = this.crew.calls.live.iter_mut().find(|live| live.session == member) {
                live.notice = Some(text.to_string());
            }
        });
        self.crew.calls.live.push(Live { origin: origin.downgrade(), agent, session: session.clone(), reply: request.reply.clone(), users_before,
            started: Instant::now(), seen_busy: false, notice: None, _subscriptions: [observe, events] });
        let prompt = crate::crew_run::call_prompt(&role, &task);
        let sent = session.update(cx, |session, cx| session.submit(prompt, Submission::Send, cwd, false, cx));
        if !sent {
            let index = self.crew.calls.live.iter().position(|live| live.session == session)?;
            let live = self.crew.calls.live.remove(index);
            let note = live.notice.or_else(|| session.read(cx).last_error()).unwrap_or_else(|| "没有发出去".into());
            return Some(Err(format!("「{}」没有启动：{note}", role.name)));
        }
        None
    }

    fn crew_call_changed(&mut self, member: Entity<Session>, cx: &mut Context<Self>) {
        let Some(index) = self.crew.calls.live.iter().position(|live| live.session == member) else { return };
        let pending = member.read(cx).pending().map(|pending| match pending {
            Pending::Approval { item_id, .. } => (item_id, true),
            Pending::Dialog { item_id, .. } => (item_id, false),
        });
        if let Some((item_id, approval)) = pending {
            member.update(cx, |session, cx| {
                if approval {
                    session.answer_approval(item_id, ApprovalChoice::Deny, None, "这次调用只读，不能改动任何东西；请直接回答。".into(), cx);
                } else {
                    session.answer_dialog(item_id, QuestionAnswer::Cancelled, cx);
                }
            });
        }
        let live = &mut self.crew.calls.live[index];
        // The main agent stopped waiting: its turn ended or the window closed it.
        let abandoned = live.origin.upgrade().is_none_or(|origin| origin.read(cx).status() == Status::Idle)
            || live.started.elapsed() > call::LIMIT;
        let session = member.read(cx);
        let status = session.status();
        if status != Status::Idle { live.seen_busy = true; }
        let (text, _) = reply(session, live.users_before);
        let settled = status == Status::Idle && !session.loading && (live.seen_busy || !text.is_empty());
        if !settled && !abandoned { return; }
        let error = live.notice.take().or_else(|| session.last_error()).unwrap_or_else(|| "没有给出回答".into());
        let live = self.crew.calls.live.remove(index);
        if !settled { live.session.update(cx, |session, cx| session.stop(cx)); }
        live.session.update(cx, |session, cx| session.release_if_idle(cx));
        let answer = if !settled { Err("调用已停止。".into()) } else if text.trim().is_empty() { Err(error) } else { Ok(text) };
        let _ = live.reply.send(answer);
        self.drain_schedule(cx);
        cx.notify();
    }
}

impl Workspace {
    /// The newest revision of the role named `name`, for a call's step in the timeline.
    pub(crate) fn crew_role_named(name: &str, cx: &App) -> Option<data::Role> {
        let workspace = cx.try_global::<CurrentWorkspace>()?.0.upgrade()?;
        workspace.read(cx).crew.library.as_ref()?.roles().into_iter().find(|role| role.name == name).cloned()
    }
}

/// The `.ca-mark.sm` of a role, for its call step.
pub(crate) fn crew_role_mark(role: Option<&data::Role>) -> AnyElement {
    let (icon, tint) = role.map_or((data::Glyph::Bot, data::Hue::Slate), |role| (role.glyph, role.hue));
    super::delegate::crew_mark(&super::delegate::CrewMark::Role(icon, tint))
}
