//! One hidden, read-only question to an agent, for 用 AI 起草 and 试跑样例.
//! It runs in an empty folder with memory off, takes a slot like a delegated
//! member, and stops when the dialog that asked is closed.

use super::*;
use super::runs::reply;
use crate::session::Submission;
use agent_core::{ApprovalChoice, ModelInfo, QuestionAnswer};

pub(super) struct Ask {
    session: Entity<Session>,
    users_before: usize,
    seen_busy: bool,
    _observe: Subscription,
}

/// A view that may be waiting on an [`Ask`].
pub(super) trait Asking: 'static + Sized {
    fn asking(&mut self) -> &mut Option<Ask>;
}

/// Where hidden questions run: an empty folder, so no project file is in reach.
fn scratch() -> PathBuf {
    let dir = crate::host::data_dir().join("crew-scratch");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// The current conversation's agent and model, else the first usable agent.
pub(super) fn current_agent(owner: &Entity<Workspace>, cx: &App) -> (AgentKind, Option<ModelInfo>) {
    let host = cx.global::<AgentHost>();
    let session = owner.read(cx).focused_session(cx).map(|session| session.read(cx))
        .filter(|session| session.group.is_none() && host.usable(session.agent));
    match session {
        Some(session) => (session.agent, session.model(cx)),
        None => (AgentKind::all().iter().copied().find(|agent| host.usable(*agent)).unwrap_or(AgentKind::Pi), None),
    }
}

impl Ask {
    /// Sends `prompt`; `done` gets the whole reply, or why there is none.
    pub(super) fn start<V: Asking>(owner: &WeakEntity<Workspace>, agent: AgentKind, model: Option<ModelInfo>, prompt: String,
        window: &mut Window, cx: &mut Context<V>,
        done: impl Fn(&mut V, Result<String, String>, &mut Window, &mut Context<V>) + 'static,
    ) -> Result<Ask, String> {
        let owner = owner.upgrade().ok_or_else(|| "窗口已关闭".to_owned())?;
        if !cx.global::<AgentHost>().usable(agent) { return Err(format!("{} 当前不可用", agent.setup().name)); }
        if !owner.read(cx).crew_slot(agent, cx) { return Err("可用名额已满，请等正在执行的任务结束后再试。".into()); }
        let cwd = scratch();
        let session = cx.new(|cx| Session::delegate(cwd.clone(), agent, Some(uuid::Uuid::new_v4()), cx));
        session.update(cx, |session, cx| {
            if let Some(model) = model { session.set_model(model, cx); }
            session.extension_overrides.memory_off = true;
        });
        let users_before = session.read(cx).turns();
        let weak_owner = owner.downgrade();
        let observe = cx.observe_in(&session, window, move |view: &mut V, session, window, cx| {
            let Some(ask) = view.asking().as_mut().filter(|ask| ask.session == session) else { return };
            let pending = session.read(cx).pending().map(|pending| match pending {
                Pending::Approval { item_id, .. } => (item_id, true),
                Pending::Dialog { item_id, .. } => (item_id, false),
            });
            if let Some((item_id, approval)) = pending {
                session.update(cx, |session, cx| if approval {
                    session.answer_approval(item_id, ApprovalChoice::Deny, None, "这是只读的起草或试跑，不能改动任何东西；请直接回答。".into(), cx);
                } else {
                    session.answer_dialog(item_id, QuestionAnswer::Cancelled, cx);
                });
            }
            let state = session.read(cx);
            let status = state.status();
            if status != Status::Idle { ask.seen_busy = true; }
            let (text, _) = reply(state, ask.users_before);
            if status != Status::Idle || state.loading || !(ask.seen_busy || !text.is_empty()) { return; }
            let error = state.last_error().unwrap_or_else(|| "没有给出回答".into());
            view.asking().take();
            session.update(cx, |session, cx| session.release_if_idle(cx));
            weak_owner.update(cx, |workspace, cx| { workspace.crew.runs.asks.retain(|(_, other)| other.upgrade().is_some_and(|other| other != session)); cx.notify(); }).ok();
            done(view, if text.trim().is_empty() { Err(error) } else { Ok(text) }, window, cx);
        });
        owner.update(cx, |workspace, _| {
            workspace.crew.runs.asks.retain(|(_, other)| other.upgrade().is_some());
            workspace.crew.runs.asks.push((agent, session.downgrade()));
        });
        let sent = session.update(cx, |session, cx| session.submit(prompt, Submission::Send, cwd, false, cx));
        if !sent {
            return Err(session.read(cx).last_error().unwrap_or_else(|| "没有发出去".into()));
        }
        Ok(Ask { session, users_before, seen_busy: false, _observe: observe })
    }
}

/// The first `{…}` object in a reply, so a fenced or explained answer still parses.
pub(super) fn object(text: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    match serde_json::from_str(text.get(start..=end)?).ok()? {
        serde_json::Value::Object(map) => Some(map),
        _ => None,
    }
}

/// `text` cut to `max` characters.
pub(super) fn clip(text: &str, max: usize) -> String { text.trim().chars().take(max).collect::<String>().trim().to_owned() }
