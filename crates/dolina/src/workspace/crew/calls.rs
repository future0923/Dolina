//! 主 Agent 自动调用: runs the agent a conversation's main agent called through
//! `dolina-crew` and answers the call with the agent's reply. Each call is a
//! hidden member `Session` sharing the desktop's agent slots; the
//! call itself shows as a step in the calling conversation's timeline.

mod development;
mod dispatch;

use super::*;
use super::runs::reply;
use crate::crew::call::{self, Request, Shown};
use crate::group::Group;
use crate::session::Submission;
use agent_core::PermissionMode;

pub(in crate::workspace) struct Calls {
    live: Vec<Live>,
    teams: Vec<development::Batch>,
    dispatches: Vec<dispatch::Batch>,
}

struct Live {
    origin: WeakEntity<Session>,
    agent: AgentKind,
    name: String,
    scope: dispatch::Scope,
    temporary: bool,
    session: Entity<Session>,
    reply: std::sync::mpsc::Sender<Result<String, String>>,
    users_before: usize,
    started: Instant,
    seen_busy: bool,
    notice: Option<String>,
    _subscriptions: [Subscription; 3],
    _deadline: Task<()>,
}

impl Live {
    fn valid(&self, parent: &Session, cx: &App) -> bool {
        self.scope.valid(parent, self.temporary)
            && parent.cwd == self.session.read(cx).cwd
    }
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
        Self { live: vec![], teams: vec![], dispatches: vec![] }
    }

    /// Agents running a call right now.
    pub(in crate::workspace) fn holding(&self) -> impl Iterator<Item = AgentKind> + '_ {
        self.live.iter().map(|live| live.agent).chain(self.teams.iter().flat_map(|team| team.holding()))
    }
}

impl Workspace {
    pub(in crate::workspace) fn crew_call(&mut self, request: Request, cx: &mut Context<Self>) {
        let Some(origin) = self.open_sessions.iter().find(|session| format!("{:?}", session.entity_id()) == request.conversation).cloned() else {
            let _ = request.reply.send(Err("找不到发起调用的对话。".into()));
            return;
        };
        if request.tool == call::STATUS || (request.tool == call::DELEGATE && request.args.get("tasks").is_some()) {
            self.dispatch_request(origin, request, cx);
            return;
        }
        if let Some(answer) = self.crew_call_start(origin.clone(), &request, cx) {
            if request.tool == call::DELEGATE {
                origin.update(cx, |s, cx| s.track_delegate(&request.args, None, cx));
            }
            let _ = request.reply.send(answer);
        }
    }

    /// Starts a call, or answers it right away.
    fn crew_call_start(&mut self, origin: Entity<Session>, request: &Request, cx: &mut Context<Self>) -> Option<Result<String, String>> {
        if matches!(request.tool.as_str(), crate::crew::development::TOOL | crate::crew::development::FOLLOW_UP) {
            return Some(self.start_development(origin, request, cx));
        }
        if request.tool == crate::crew::development::STATUS {
            return self.development_status(origin, request, cx);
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
            "call_agent" | call::DELEGATE => {}
            other => return Some(Err(format!("不支持 {other}"))),
        }
        let name = request.args["name"].as_str().unwrap_or_default().trim();
        let task = request.args["task"].as_str().unwrap_or_default().trim().to_owned();
        let parent = origin.read(cx);
        let Some(room) = parent.conversation_id() else {
            return Some(Err("发起调用的对话尚未建立。".into()));
        };
        let temporary = request.tool == call::DELEGATE;
        let mut role = if temporary {
            if !parent.may_delegate() { return Some(Err("当前会话无法委派。".into())); }
            let Some(index @ 1..=3) = request.args["index"].as_u64() else {
                return Some(Err("子任务编号无效。".into()));
            };
            data::Role {
                name: format!("临时成员 {index}"), engine: parent.descriptor().id.into(),
                temp: true, memory: true,
                task: "在当前项目中只处理分配的任务，避免干扰其他成员。".into(),
                ..data::Role::following()
            }
        } else if let Some(role) = roles.iter().find(|role| role.name == name) {
            role.clone()
        } else {
            return Some(Err(format!("没有名为「{name}」的可调用智能体。可以调用：\n{}", call::roster(&refs))));
        };
        if task.is_empty() { return Some(Err("请在 task 里写明要它做什么。".into())); }
        let Some(agent) = AgentKind::from_id(&role.engine).filter(|agent| cx.global::<AgentHost>().usable(*agent)) else {
            return Some(Err(format!("{} 当前不可用。", engine_name(&role.engine))));
        };
        if temporary && !std::ptr::eq(agent.descriptor(), parent.descriptor()) {
            return Some(Err("智能体来源已更换，请核实原会话与成员状态".into()));
        }
        if !self.crew_slot(agent, cx) { return Some(Err("现在没有空闲的 Agent 名额，请稍后再调用或自己完成。".into())); }
        let model = if temporary { parent.model(cx) } else if role.model.is_empty() { None } else {
            match Group::models_for(agent, cx).into_iter().find(|model| model.id == role.model && (role.provider.is_empty() || model.provider == role.provider)) {
                Some(model) => Some(model),
                None => return Some(Err(format!("找不到「{}」指定的模型 {}。", role.name, role.model))),
            }
        };
        if !temporary {
            let label = model.as_ref().map_or_else(|| "默认模型".to_owned(),
                |model| if model.name.trim().is_empty() { model.id.clone() } else { model.name.clone() });
            call::remember(Shown { name: role.name.clone(), task: task.clone(),
                source: format!("{} · {} · {label}", role.revision_name(), engine_name(&role.engine)) });
        }
        if matches!(parent.mode(), PermissionMode::ReadOnly | PermissionMode::Plan)
            && role.access == data::Access::Inherit {
            role.access = data::Access::Snapshot;
        }
        let scope = dispatch::Scope::new(parent, room);
        let cwd = parent.cwd.clone();
        let session = cx.new(|cx| Session::delegate(cwd, agent, Some(room), cx));
        if let Err(error) = session.update(cx, |session, cx| {
            session.configure_delegate(&origin, &role, cx);
            if let Some(model) = model { session.apply_route(model, cx)?; }
            Ok::<_, String>(())
        }) {
            return Some(Err(error));
        }
        let users_before = session.read(cx).turns();
        let observe = cx.observe(&session, |this, member, cx| this.crew_call_changed(member, cx));
        let events = cx.subscribe(&session, |this, member, event: &SessionEvent, _| {
            if let SessionEvent::Notify(text) = event && let Some(live) = this.crew.calls.live.iter_mut().find(|live| live.session == member) {
                live.notice = Some(text.to_string());
            }
        });
        let mut prompt = crate::crew_run::call_prompt(&role, &task);
        if let Some(binding) = &origin.read(cx).extension_overrides.task {
            prompt = format!("{}\n{prompt}", binding.member_rules());
        }
        let watch = cx.observe(&origin, |this, parent, cx| {
            let invalid: Vec<_> = this.crew.calls.live.iter().filter(|call|
                call.origin.entity_id() == parent.entity_id() && !call.valid(parent.read(cx), cx))
                .map(|call| call.session.clone()).collect();
            for child in invalid { this.crew_call_changed(child, cx); }
        });
        // An idle provider may never notify the session again. Wake the
        // workspace at the deadline even when the bridge already returned.
        let started = Instant::now();
        let member = session.downgrade();
        let deadline = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(call::LIMIT).await;
            if let Some(member) = member.upgrade() {
                let _ = this.update(cx, |w, cx| w.crew_call_changed(member, cx));
            }
        });
        self.crew.calls.live.push(Live { origin: origin.downgrade(), agent, name: role.name.clone(), scope, temporary, session: session.clone(), reply: request.reply.clone(), users_before,
            started, seen_busy: false, notice: None, _subscriptions: [observe, events, watch], _deadline: deadline });
        let sent = session.update(cx, |session, cx| session.submit(prompt, Submission::Send, project, false, cx));
        if !sent {
            let index = self.crew.calls.live.iter().position(|live| live.session == session)?;
            let live = self.crew.calls.live.remove(index);
            let note = live.notice.or_else(|| session.read(cx).last_error()).unwrap_or_else(|| "没有发出去".into());
            return Some(Err(format!("「{}」没有启动：{note}", role.name)));
        }
        origin.read(cx).member_started();
        if temporary {
            origin.update(cx, |s, cx| s.track_delegate(&request.args, Some(session), cx));
            cx.notify();
        }
        None
    }

    /// Registry changes need not produce any provider or parent session event.
    pub(in crate::workspace) fn refresh_plugin_delegates(&mut self, cx: &mut Context<Self>) {
        let stale: Vec<_> = self.crew.calls.live.iter()
            .filter(|live| live.temporary && !live.agent.delegation_available())
            .map(|live| live.session.clone()).collect();
        for member in stale { self.crew_call_changed(member, cx); }
        self.refresh_dispatches(cx);
    }

    fn crew_call_changed(&mut self, member: Entity<Session>, cx: &mut Context<Self>) {
        let Some(index) = self.crew.calls.live.iter().position(|live| live.session == member) else { return };
        let live = &mut self.crew.calls.live[index];
        let origin = live.origin.upgrade();
        let abandoned = origin.as_ref().is_none_or(|origin| !live.valid(origin.read(cx), cx))
            || live.started.elapsed() >= call::LIMIT;
        if let Some(parent) = &origin {
            let pending = !abandoned && member.read(cx).has_request();
            parent.update(cx, |s, cx| s.relay_request(&member, &live.name, pending, cx));
        }
        let session = member.read(cx);
        let status = session.status();
        if status != Status::Idle { live.seen_busy = true; }
        let (mut text, activity) = reply(session, live.users_before);
        let settled = status == Status::Idle && !session.loading && (live.seen_busy || !text.is_empty());
        // A public progress update followed by an interrupted tool is not a result.
        if live.temporary && settled && call::split_progress(&text).1.is_empty()
            && (live.notice.is_some() || session.last_error_for_turn().is_some()
                || matches!(session.items.last().map(|item| &item.kind), Some(ItemKind::Tool(_))))
        {
            text.clear();
        }
        if live.temporary && let Some(parent) = origin {
            let phase = if abandoned { "已停止" }
                else if settled && text.trim().is_empty() { "未完成" }
                else if settled { "已完成" }
                else if session.has_request() { "等待确认" }
                else { activity };
            parent.update(cx, |s, cx| s.delegate_phase(&member, phase, cx));
        }
        if !settled && !abandoned { return; }
        let error = live.notice.take().or_else(|| member.read(cx).last_error()).unwrap_or_else(|| "没有给出回答".into());
        let live = self.crew.calls.live.remove(index);
        if !settled { live.session.update(cx, |session, cx| session.stop(cx)); }
        live.session.update(cx, |session, cx| session.release_if_idle(cx));
        let answer = if abandoned || !settled { Err("调用已停止。".into()) } else if text.trim().is_empty() { Err(error) } else { Ok(text) };
        let _ = live.reply.send(answer);
        self.refresh_dispatches(cx);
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
