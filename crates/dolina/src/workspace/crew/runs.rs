//! Running delegations. Each member is a hidden `Session` that shares
//! the desktop's agent slots. Runs and each attempt's session lease are saved to
//! the `agent_orchestration` database after each change, and shown as `.ma-run`
//! cards in their conversation and in 运行中心.

use super::*;
use super::editor::details;
use crate::crew_run::{self as plan, Job, Journal, Mode, Plan, ReportRef, Run, State as JobState, Status as RunStatus};
use agent_orchestration::HostReportState;
use crate::group::Group;
use crate::session::Submission;
use agent_core::{ApprovalChoice, QuestionAnswer};
use agent_orchestration::{Error as QueueError, Limits, SessionEvent as Lease, SessionTicket};

/// Marks the main agent's row in `Runs::open`.
pub(super) const LEAD: usize = usize::MAX;

pub(in crate::workspace) struct Runs {
    pub(super) journal: Journal,
    notified: HashMap<String, (RunStatus, usize, u8)>,
    members: Vec<Member>,
    /// The conversation each run started from, while it is open in this window.
    origins: HashMap<String, WeakEntity<Session>>,
    /// Member rows the user expanded, per run.
    pub(super) open: HashSet<(String, usize)>,
    /// The run expanded in 运行中心.
    pub(super) expanded: Option<String>,
    /// What each composer will delegate on its next send.
    pub(super) drafts: HashMap<EntityId, Draft>,
    pub(super) problem: Option<String>,
    /// Hidden one-off questions (用 AI 起草, 试跑样例); they hold slots too.
    pub(super) asks: Vec<(AgentKind, WeakEntity<Session>)>,
    /// Result versions handed to a conversation in this window and not yet sent.
    handed: HashMap<(String, u32), WeakEntity<Session>>,
}

#[derive(Clone)]
pub(in crate::workspace) struct Draft {
    pub plan: Plan,
    pub trial: bool,
}

struct Member {
    run: String,
    /// `None` is the main agent choosing members.
    job: Option<String>,
    attempt: u32,
    agent: AgentKind,
    session: Entity<Session>,
    name: String,
    users_before: usize,
    started: Instant,
    seen_busy: bool,
    /// Asked to stop; whatever it says is not used.
    cancel: bool,
    /// The database lease this attempt holds until its exit is confirmed.
    lease: Option<SessionTicket>,
    phase: String,
    notice: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl Runs {
    /// `None` keeps runs in an in-memory database, for tests.
    pub(super) fn new(folder: Option<PathBuf>) -> Self {
        let (journal, problem) = match folder {
            Some(dir) => match Journal::open(&dir) {
                Ok(journal) => (journal, None),
                Err(error) => (Journal::default(), Some(format!("无法读取运行记录：{error}。为保护已有记录，本次不会保存运行。"))),
            },
            None => (Journal::memory(), None),
        };
        // Seed from disk so restoring history never reposts an old result.
        let notified = journal.runs.iter().map(|r| (r.id.clone(), (r.status(), r.step, r.round))).collect();
        Self { notified, journal, members: vec![], origins: HashMap::new(), open: HashSet::new(), expanded: None, drafts: HashMap::new(), problem, asks: vec![],
            handed: HashMap::new() }
    }

    #[cfg(all(test, feature = "ui-test"))]
    pub(super) fn test_members(&self) -> impl Iterator<Item = &Entity<Session>> {
        self.members.iter().map(|m| &m.session)
    }

    /// Runs waiting on the user: approvals, checks and failures.
    /// Whether a conversation's key holds a lease, for tests.
    #[cfg(test)]
    pub(in crate::workspace) fn holds_chat(&self, key: &str) -> bool { self.journal.chat_holding(key) }

    pub(super) fn pending(&self) -> usize { self.journal.runs.iter().filter(|run| attention(run.status())).count() }

    /// Member slots held by delegations, including ones waiting to be checked.
    pub(super) fn busy(&self) -> usize { self.journal.runs.iter().map(Run::busy).sum() }

    /// Agents that hold a slot for delegations right now.
    pub(in crate::workspace) fn holding(&self, cx: &App) -> Vec<AgentKind> {
        let running = self.members.iter().filter(|member| member.session.read(cx).occupies_slot() || !member.cancel).map(|member| member.agent);
        let unknown = self.journal.runs.iter().flat_map(|run| run.jobs.iter().chain(run.lead.iter()))
            .filter(|job| job.state == JobState::Unknown).filter_map(|job| AgentKind::from_id(&job.seat.role.engine));
        let asks = self.asks.iter().filter(|(_, session)| session.upgrade().is_some_and(|session| session.read(cx).occupies_slot()))
            .map(|(agent, _)| *agent);
        running.chain(unknown).chain(asks).collect()
    }

    pub(in crate::workspace) fn live(&self) -> bool { !self.members.is_empty() || self.journal.runs.iter().any(|run| run.status() == RunStatus::Live) }

    pub(super) fn phase(&self, run: &str, job: Option<usize>) -> Option<&str> {
        let key = job.and_then(|index| self.journal.run(run)?.jobs.get(index)).map(|job| job.id.as_str());
        self.members.iter().find(|member| member.run == run && member.job.as_deref() == key && !member.cancel).map(|member| member.phase.as_str())
    }

    fn belongs(&self, run: &Run, session: &Entity<Session>, cx: &App) -> bool {
        self.origins.get(&run.id).is_some_and(|origin| origin.entity_id() == session.entity_id())
            || run.conversation.is_some() && run.conversation == session.read(cx).conversation_id()
    }
}

/// What the run center lists as 待处理.
pub(super) fn attention(status: RunStatus) -> bool { matches!(status, RunStatus::Wait | RunStatus::Unknown | RunStatus::Error | RunStatus::Partial) }

/// What a member has said since its `users_before`-th prompt, and what it is doing now.
pub(super) fn reply(session: &Session, users_before: usize) -> (String, &'static str) {
    let mut seen = 0;
    let start = session.items.iter().position(|item| {
        if matches!(item.kind, ItemKind::User { .. }) { seen += 1; }
        seen == users_before + 1
    });
    let Some(start) = start else { return (String::new(), "正在启动") };
    let rest = &session.items[start + 1..];
    let text = rest.iter().filter_map(|item| match &item.kind {
        ItemKind::Assistant { text, .. } if !text.trim().is_empty() => Some(text.as_str()),
        _ => None,
    }).collect::<Vec<_>>().join("\n\n");
    let phase = match rest.last().map(|item| &item.kind) {
        Some(ItemKind::Tool(_)) => "正在查看材料",
        Some(ItemKind::Assistant { .. }) => "正在回答",
        _ => "正在思考",
    };
    (text, phase)
}

/// Linked sessions do not select the chat default on submit. An explicit
/// role selection wins, and native models must stay with their own engine.
fn member_model(role: &data::Role, agent: AgentKind, origin: Option<&Entity<Session>>, cx: &App)
    -> Result<Option<agent_core::ModelInfo>, String>
{
    if !role.model.is_empty() {
        return Group::models_for(agent, cx).into_iter()
            .find(|m| m.id == role.model && (role.provider.is_empty() || m.provider == role.provider))
            .map(Some).ok_or_else(|| format!("找不到角色指定的模型 {}", role.model));
    }
    if role.version != 0 || role.access != data::Access::Inherit { return Ok(None); }
    let host = cx.global::<AgentHost>();
    let current = origin.and_then(|parent| {
        let source = parent.read(cx);
        // register_delegation creates history even before the first chat turn.
        // An implicit runtime default there is not a selection by the user.
        source.model(cx).filter(|m| m.provider.starts_with("pg-")
            || source.agent == agent && (source.state().model.is_some() || m.provider.starts_with("native:")))
    });
    Ok(current.filter(|m| host.catalog.why(agent, m).is_none())
        .or_else(|| host.default_choice(agent).filter(|m| host.catalog.why(agent, m).is_none())))
}

impl Workspace {
    /// Delegation slots count with the conversations' own, against the same limits.
    pub(in crate::workspace) fn crew_slot(&self, agent: AgentKind, cx: &App) -> bool {
        self.crew_slots(agent, 1, cx)
    }

    pub(super) fn crew_slots(&self, agent: AgentKind, count: usize, cx: &App) -> bool {
        self.crew_capacity(&vec![agent;count],cx)
    }

    pub(super) fn crew_capacity(&self, agents:&[AgentKind],cx:&App)->bool {
        let running = self.open_sessions.iter().map(|session| session.read(cx)).filter(|session| session.occupies_slot())
            .map(|session| session.agent).chain(self.crew.runs.holding(cx)).chain(self.crew.calls.holding());
        let running = running.collect::<Vec<_>>();
        let limit = cx.global::<AgentHost>().concurrency();
        running.len()+agents.len()<=limit.total && agents.iter().all(|agent|
            running.iter().chain(agents).filter(|each| *each==agent).count()<=limit.per_agent)
    }

    /// Starts a confirmed delegation from `session` and returns the run's id.
    pub(super) fn crew_launch(&mut self, session: &Entity<Session>, plan: Plan, text: String, files: Vec<PathBuf>, cx: &mut Context<Self>) -> String {
        let state = session.read(cx);
        let mut run = Run::new(plan, text, files, state.cwd.clone(), state.conversation_id(), state.items.len(), agent_core::now_ms());
        if let Some(lead) = &mut run.lead {
            lead.seat.role.name = "主 Agent".into();
            lead.seat.role.engine = state.agent.descriptor().id.into();
            if let Some(model) = state.model(cx) {
                lead.seat.role.model = model.id.clone();
                lead.seat.role.provider = model.provider.clone();
            }
        }
        let id = run.id.clone();
        self.crew.runs.origins.insert(id.clone(), session.downgrade());
        if run.plan.mode == Mode::Direct { self.crew.runs.open.insert((id.clone(), 0)); }
        self.crew.runs.journal.runs.push(run);
        self.crew_changed(cx);
        id
    }

    /// Saves, starts what may start, hands finished results back and redraws.
    pub(in crate::workspace) fn crew_changed(&mut self, cx: &mut Context<Self>) {
        self.crew_pump(cx);
        self.crew_deliver(cx);
        self.crew_save();
        self.notify_run_changes(cx);
        if self.crew.runs.live() { self.ensure_ticking(cx); }
        cx.notify();
    }

    fn notify_run_changes(&mut self, cx: &mut Context<Self>) {
        use crate::notifications::Key;
        let runs = &mut self.crew.runs;
        for run in &runs.journal.runs {
            let state = (run.status(), run.step, run.round);
            let previous = runs.notified.insert(run.id.clone(), state);
            if previous == Some(state) { continue; }
            let key = match state.0 {
                RunStatus::Wait => Some(Key::Approval),
                RunStatus::Error | RunStatus::Partial => Some(Key::Failure),
                RunStatus::Done if run.plan.mode == Mode::Direct => Some(Key::Reply),
                RunStatus::Done => Some(Key::Team),
                _ => None,
            };
            if key.is_none() && previous.is_none() { continue; }
            let origin = runs.origins.get(&run.id).and_then(WeakEntity::upgrade).or_else(|| {
                let id = run.conversation?;
                self.open_sessions.iter().find(|s| s.read(cx).conversation_id() == Some(id)).cloned()
            });
            cx.emit(crate::workspace::alerts::RunEvent {
                id: run.id.clone(), key, project: run.project.clone(), origin,
            });
        }
    }

    fn crew_save(&mut self) {
        let runs = &mut self.crew.runs;
        if !runs.journal.kept() { return; }
        runs.problem = runs.journal.save().err().map(|error| format!("无法保存运行记录：{error}"));
    }

    /// Starts every member whose turn has come, while slots are free.
    pub(in crate::workspace) fn crew_pump(&mut self, cx: &mut Context<Self>) {
        let now = agent_core::now_ms();
        self.crew_limits(cx);
        let over: Vec<String> = self.crew.runs.journal.runs.iter().filter(|run| run.status().over() || run.stopping).map(|run| run.id.clone()).collect();
        for id in over { self.crew.runs.journal.leave_queue(&id); }
        let ids: Vec<String> = self.crew.runs.journal.runs.iter().filter(|run| !run.status().over()).map(|run| run.id.clone()).collect();
        for id in ids {
            let origin = self.crew.runs.origins.get(&id).and_then(WeakEntity::upgrade);
            let origin_id = origin.and_then(|origin| origin.read(cx).conversation_id());
            let Some(run) = self.crew.runs.journal.run_mut(&id) else { continue };
            if run.conversation.is_none() { run.conversation = origin_id; }
            if run.expired(now) {
                run.log.push(format!("超过 {} 分钟，已停止", run.plan.timeout));
                self.crew_stop_now(&id, cx);
                continue;
            }
            let lead = run.lead.as_ref().filter(|lead| lead.state == JobState::Later).map(|lead| lead.seat.role.engine.clone());
            if let Some(engine) = lead {
                match AgentKind::from_id(&engine).filter(|agent| cx.global::<AgentHost>().usable(*agent)) {
                    Some(agent) if self.crew_slot(agent, cx) => { self.crew_start(&id, None, agent, cx); }
                    Some(_) => {}
                    None => if let Some(run) = self.crew.runs.journal.run_mut(&id) {
                        run.begin_lead(now);
                        run.lead_failed(format!("{} 当前不可用", engine_name(&engine)));
                    },
                }
                continue;
            }
            while let Some(run) = self.crew.runs.journal.run_mut(&id) {
                let Some(index) = run.advance(1).first().copied() else { break };
                let engine = run.jobs[index].seat.role.engine.clone();
                let attempt = run.jobs[index].attempt + 1;
                let Some(agent) = AgentKind::from_id(&engine).filter(|agent| cx.global::<AgentHost>().usable(*agent)) else {
                    run.begin(index, now);
                    run.fail(index, format!("{} 当前不可用", engine_name(&engine)));
                    continue;
                };
                if !self.crew_slot(agent, cx) {
                    // Full here: keep its place in the shared rotation all the same.
                    if let Err(error) = self.crew.runs.journal.wait(&id, Some(index), attempt) { log::warn!("delegation could not queue: {error}"); }
                    break;
                }
                if !self.crew_start(&id, Some(index), agent, cx) { break; }
            }
        }
    }

    /// Starts one attempt. False means the shared database has no slot yet,
    /// and nothing changed: the member stays queued.
    fn crew_start(&mut self, id: &str, job: Option<usize>, agent: AgentKind, cx: &mut Context<Self>) -> bool {
        let now = agent_core::now_ms();
        let history = self.direct_history(id);
        let origin = self.crew_origin(id, cx);
        let journal = &mut self.crew.runs.journal;
        let Some(next) = journal.run(id).and_then(|run| match job { Some(index) => run.jobs.get(index), None => run.lead.as_ref() })
            .map(|target| target.attempt + 1) else { return true };
        // The lease is taken and saved before the attempt starts, so a crash
        // in between leaves a reservation that reopening can release.
        let permit = match journal.reserve(id, job, next) {
            Ok(permit) => permit,
            Err(QueueError::Capacity) => return false,
            Err(error) => {
                if let Some(run) = journal.run_mut(id) {
                    let note = format!("无法占用名额：{error}");
                    match job { Some(index) => { run.begin(index, now); run.fail(index, note); } None => { run.begin_lead(now); run.lead_failed(note); } }
                }
                return true;
            }
        };
        let lease = permit.as_ref().map(|permit| permit.ticket());
        let Some(run) = journal.run_mut(id) else { return true };
        let (prompt, role, attempt) = match job {
            Some(index) => {
                run.begin(index, now);
                run.jobs[index].lease = lease;
                let mut prompt = plan::prompt(run, index);
                if let Some(history) = history { prompt = format!("{history}\n{prompt}"); }
                (prompt, run.jobs[index].seat.role.clone(), run.jobs[index].attempt)
            }
            None => {
                if !run.begin_lead(now) {
                    if let Some(lease) = lease { journal.observe(id, lease, Lease::Exited); }
                    return true;
                }
                let lead = run.lead.as_mut().expect("lead");
                lead.lease = lease;
                let lead = run.lead.as_ref().expect("lead");
                (plan::lead_prompt(run), lead.seat.role.clone(), lead.attempt)
            }
        };
        if let Some(permit) = permit {
            let admitted = journal.save().and_then(|()| journal.admit(id, permit));
            if let Err(error) = admitted {
                if let Some(lease) = lease { journal.observe(id, lease, Lease::Exited); }
                if let Some(run) = journal.run_mut(id) {
                    let note = format!("无法占用名额：{error}");
                    match job { Some(index) => run.fail(index, note), None => run.lead_failed(note) }
                }
                return true;
            }
        }
        let Some(run) = self.crew.runs.journal.run_mut(id) else { return true };
        let cwd = run.project.clone();
        let room = run.conversation.or_else(|| uuid::Uuid::parse_str(&run.id).ok()).unwrap_or_else(uuid::Uuid::new_v4);
        let session = cx.new(|cx| Session::delegate(cwd.clone(), agent, Some(room), cx));
        if let Err(note) = session.update(cx, |session, cx| {
            if let Some(origin) = &origin {
                session.configure_delegate(origin, &role, cx);
            } else {
                session.extension_overrides.memory_off |= !role.memory;
            }
            if let Some(model) = member_model(&role, agent, origin.as_ref(), cx)? {
                session.apply_route(model, cx)?;
            }
            Ok::<_, String>(())
        }) {
            match job { Some(index) => run.fail(index, note), None => run.lead_failed(note) }
            if let Some(lease) = lease { self.crew.runs.journal.observe(id, lease, Lease::Exited); }
            return true;
        }
        let prompt = match origin.as_ref().and_then(|s| s.read(cx).extension_overrides.task.as_ref()) {
            Some(task) => format!("{}\n{prompt}", task.member_rules()),
            None => prompt,
        };
        let users_before = session.read(cx).turns();
        let observe = cx.observe(&session, |this, member, cx| this.crew_member_changed(member, cx));
        let events = cx.subscribe(&session, |this, member, event: &SessionEvent, _| {
            if let SessionEvent::Notify(text) = event
                && let Some(slot) = this.crew.runs.members.iter_mut().find(|slot| slot.session == member)
            {
                slot.notice = Some(text.to_string());
            }
        });
        let mut subscriptions = vec![observe, events];
        // A member may still be running without a pending approval when
        // the parent switches permissions. Stop the old grant immediately.
        if session.read(cx).inherited && let Some(parent) = &origin {
            let mode = parent.read(cx).mode();
            let engine = parent.read(cx).agent;
            let run_id = id.to_owned();
            subscriptions.push(cx.observe(parent, move |this, parent, cx| {
                let state = parent.read(cx);
                if (state.mode() != mode || state.agent != engine)
                    && this.crew.runs.members.iter().any(|m| m.run == run_id && !m.cancel)
                {
                    this.crew_stop_now(&run_id, cx);
                    this.crew_changed(cx);
                }
            }));
        }
        let job_id = job.map(|index| run.jobs[index].id.clone());
        self.crew.runs.members.push(Member { run: id.to_owned(), name: role.name, job: job_id, attempt, agent, session: session.clone(), users_before,
            started: Instant::now(), seen_busy: false, cancel: false, lease, phase: "正在启动".into(), notice: None, _subscriptions: subscriptions });
        let sent = session.update(cx, |session, cx| session.submit(prompt, Submission::Send, cwd, false, cx));
        if !sent {
            let Some(index) = self.crew.runs.members.iter().position(|member| member.session == session) else { return true };
            let member = self.crew.runs.members.remove(index);
            let note = member.notice.clone().or_else(|| session.read(cx).last_error()).unwrap_or_else(|| "没有发出去".into());
            if let Some(run) = self.crew.runs.journal.run_mut(id) {
                match job { Some(index) => run.fail(index, note), None => run.lead_failed(note) }
            }
            if let Some(lease) = member.lease { self.crew.runs.journal.observe(id, lease, Lease::Exited); }
        }
        true
    }

    /// Earlier exchanges with the same role in a 直接对话, so the role keeps the thread.
    fn direct_history(&self, id: &str) -> Option<String> {
        let run = self.crew.runs.journal.run(id)?;
        if run.plan.mode != Mode::Direct { return None; }
        let role = &run.jobs.first()?.seat.role;
        let origin = self.crew.runs.origins.get(id).map(|origin| origin.entity_id());
        let earlier: Vec<&Run> = self.crew.runs.journal.runs.iter().filter(|other| {
            other.id != run.id && other.plan.mode == Mode::Direct && other.created < run.created
                && other.jobs.first().is_some_and(|job| job.seat.role.id == role.id && job.state == JobState::Done)
                && (run.conversation.is_some() && other.conversation == run.conversation
                    || origin.is_some() && self.crew.runs.origins.get(&other.id).map(|origin| origin.entity_id()) == origin)
        }).collect();
        if earlier.is_empty() { return None; }
        let mut out = String::from("## 之前的对话\n");
        for other in earlier.iter().rev().take(4).rev() {
            let answer: String = other.jobs[0].out.chars().take(2000).collect();
            out.push_str(&format!("用户：{}\n你：{}\n\n", other.text.trim(), answer.trim()));
        }
        Some(out)
    }

    fn crew_member_changed(&mut self, member: Entity<Session>, cx: &mut Context<Self>) {
        let Some(index) = self.crew.runs.members.iter().position(|slot| slot.session == member) else { return };
        let slot = &self.crew.runs.members[index];
        let parent = self.crew_origin(&slot.run, cx);
        if let Some(parent) = &parent {
            let pending = !slot.cancel && member.read(cx).has_request();
            parent.update(cx, |s,cx| s.relay_request(&member, &slot.name, pending, cx));
        }
        // Detached runs have no interactive owner. Never silently allow them.
        let pending = member.read(cx).pending().filter(|_| parent.is_none()).map(|pending| match pending {
            Pending::Approval { item_id, .. } => (item_id, true),
            Pending::Dialog { item_id, .. } => (item_id, false),
        });
        if let Some((item_id, approval)) = pending {
            member.update(cx, |session, cx| {
                if approval {
                    session.answer_approval(item_id, ApprovalChoice::Deny, None, "主会话已关闭，无法取得审批。".into(), cx);
                } else {
                    session.answer_dialog(item_id, QuestionAnswer::Cancelled, cx);
                }
            });
        }
        let conversation = member.read(cx).conversation_id();
        let slot = &self.crew.runs.members[index];
        let (run_id, job_id, attempt) = (slot.run.clone(), slot.job.clone(), slot.attempt);
        let job = match &job_id {
            Some(id) => self.crew.runs.journal.run(&run_id).and_then(|run| run.jobs.iter().position(|job| &job.id == id)),
            None => None,
        };
        let target_exists = job_id.is_none() || job.is_some();
        if target_exists && let Some(id) = conversation && let Some(run) = self.crew.runs.journal.run_mut(&run_id) {
            let target = match job { Some(job) => run.jobs.get_mut(job), None => run.lead.as_mut() };
            if let Some(target) = target && target.attempt == attempt && target.conversation != Some(id) { target.conversation = Some(id); }
        }
        let session = member.read(cx);
        let status = session.status();
        let slot = &mut self.crew.runs.members[index];
        if status != Status::Idle { slot.seen_busy = true; }
        let (text, phase) = reply(session, slot.users_before);
        let settled = status == Status::Idle && !session.loading && (slot.seen_busy || !text.is_empty());
        if !settled {
            if slot.phase != phase { slot.phase = phase.into(); cx.notify(); }
            return;
        }
        let took = slot.started.elapsed().as_millis() as u64;
        let error = slot.notice.take().or_else(|| session.last_error()).unwrap_or_else(|| "没有给出回答".into());
        let slot = self.crew.runs.members.remove(index);
        slot.session.update(cx, |session, cx| session.release_if_idle(cx));
        // The member is idle again: its exit is confirmed and the slot goes back.
        if let Some(lease) = slot.lease { self.crew.runs.journal.observe(&run_id, lease, Lease::Exited); }
        if target_exists && let Some(run) = self.crew.runs.journal.run_mut(&run_id) {
            let current = match job { Some(job) => run.jobs.get(job), None => run.lead.as_ref() }.is_some_and(|target| target.attempt == attempt);
            if current {
                match job {
                    Some(job) if slot.cancel => run.confirm_exit(job),
                    Some(job) if text.is_empty() => run.fail(job, error),
                    Some(job) => run.finish(job, &text, took),
                    None if slot.cancel => run.confirm_lead_exit(),
                    None => match plan::read_choice(run, &text) {
                        Some((names, own)) => {
                            run.log.push(if names.is_empty() { "主 Agent 没有调用成员".into() } else { format!("主 Agent 选择了 {}", names.join("、")) });
                            run.choose(&names, own);
                        }
                        None => run.lead_failed(if text.is_empty() { error } else { "主 Agent 没有给出可用的选择".into() }),
                    },
                }
            }
        }
        self.drain_schedule(cx);
        self.crew_changed(cx);
    }

    /// Puts finished results ahead of the user's next message in the conversation they came from.
    /// Hands each finished run's latest result to its conversation's next
    /// message, through the database inbox so it goes out once. A result that
    /// was handed over before a restart is first checked against what the
    /// conversation sent or queued.
    fn crew_deliver(&mut self, cx: &mut Context<Self>) {
        let ready: Vec<String> = self.crew.runs.journal.runs.iter()
            .filter(|run| run.plan.mode != Mode::Direct).map(|run| run.id.clone()).collect();
        for id in ready {
            if !self.crew.runs.journal.kept() {
                self.crew_deliver_unkept(&id, cx);
                continue;
            }
            // Handed back before results went through the inbox.
            let journal = &mut self.crew.runs.journal;
            if journal.report(&id).is_none() && journal.run(&id).is_some_and(|run| run.delivered) { continue; }
            let report = match journal.post_report(&id) {
                Ok(Some(report)) => report,
                Ok(None) => continue,
                Err(error) => { self.crew.runs.problem = Some(format!("无法记录委派结果：{error}")); continue; }
            };
            let state = journal.report(&id).filter(|known| known.version == report.version).map(|known| known.state);
            let key = (id.clone(), report.version);
            let result = match state {
                Some(HostReportState::Ready) => {
                    let Some(origin) = self.crew_origin(&id, cx) else { continue };
                    if origin.read(cx).loading { continue; }
                    let journal = &mut self.crew.runs.journal;
                    journal.attach(&report).map(|()| {
                        if let Some(run) = journal.run_mut(&id) { run.delivered = true; }
                        self.crew.runs.handed.insert(key, origin.downgrade());
                        origin.update(cx, |session, cx| { session.add_carry_report(report); cx.notify(); });
                    })
                }
                Some(HostReportState::Pending) => match self.crew.runs.handed.get(&key).map(WeakEntity::upgrade) {
                    // Waiting in the conversation for its next message.
                    Some(Some(session)) if session.read(cx).carries(&report) => continue,
                    // Sent; the confirmation is on its way.
                    Some(Some(_)) => continue,
                    // The conversation closed before sending it.
                    Some(None) => {
                        self.crew.runs.handed.remove(&key);
                        self.crew.runs.journal.return_report(&report)
                    }
                    // Handed over before a restart: possibly sent.
                    None => {
                        let Some(origin) = self.crew_origin(&id, cx) else { continue };
                        let origin = origin.read(cx);
                        if origin.loading { continue; }
                        if origin.sent_or_queued(&report.text) { self.crew.runs.journal.confirm(&report) }
                        else { self.crew.runs.journal.return_report(&report) }
                    }
                },
                _ => continue,
            };
            if let Err(error) = result { self.crew.runs.problem = Some(format!("无法记录委派结果：{error}")); }
        }
        for run in &mut self.crew.runs.journal.runs {
            if run.plan.mode == Mode::Direct && run.status().over() { run.delivered = true; }
        }
    }

    /// Without the database, results are handed over once per run in memory.
    fn crew_deliver_unkept(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(text) = self.crew.runs.journal.run(id).filter(|run| !run.delivered).and_then(Run::carry) else { return };
        let Some(origin) = self.crew_origin(id, cx) else { return };
        origin.update(cx, |session, cx| { session.add_carry(text); cx.notify(); });
        if let Some(run) = self.crew.runs.journal.run_mut(id) { run.delivered = true; }
    }

    /// The conversation a run came from, when it is open in this window.
    fn crew_origin(&self, id: &str, cx: &App) -> Option<Entity<Session>> {
        let conversation = self.crew.runs.journal.run(id).and_then(|run| run.conversation);
        self.crew.runs.origins.get(id).and_then(WeakEntity::upgrade).or_else(|| conversation.and_then(|conversation|
            self.open_sessions.iter().find(|session| session.read(cx).conversation_id() == Some(conversation)).cloned()))
    }

    /// A message carrying these results went out.
    pub(in crate::workspace) fn crew_carry_sent(&mut self, reports: &[ReportRef]) {
        for report in reports {
            self.crew.runs.handed.remove(&(report.run.clone(), report.version));
            if let Err(error) = self.crew.runs.journal.confirm(report) {
                self.crew.runs.problem = Some(format!("无法记录委派结果：{error}"));
            }
        }
    }

    fn crew_limits(&mut self, cx: &App) {
        let limits = cx.global::<AgentHost>().concurrency();
        let each = limits.per_agent;
        self.crew.runs.journal.set_limits(Limits { total: limits.total, pi: each, codex: each, claude: each });
    }

    /// Whether `session` may start a turn: a slot in this window, and its turn
    /// in the shared database queue when its agent takes leases.
    pub(in crate::workspace) fn chat_slot(&self, session: &Entity<Session>, cx: &App) -> bool {
        let state = session.read(cx);
        self.crew_slot(state.agent, cx) && self.chat_turn(session.entity_id(), state)
    }

    /// Whether `session` has its turn in the shared database queue. Agents
    /// that take no lease, and group chats, only count in this window.
    pub(in crate::workspace) fn chat_turn(&self, id: EntityId, state: &Session) -> bool {
        let Some(engine) = plan::engine(state.agent.descriptor().id).filter(|_| state.group.is_none()) else { return true };
        let conversation = state.conversation_id().map(|id| id.to_string());
        self.crew.runs.journal.chat_can_start(&id.to_string(), state.project(), conversation, engine)
    }

    /// Brings conversation leases in line with the open conversations: a busy
    /// one holds a slot, a queued one keeps its place, an idle or closed one
    /// lets go.
    pub(in crate::workspace) fn chat_sync(&mut self, cx: &mut Context<Self>) {
        if !self.crew.runs.journal.kept() { return; }
        self.crew_limits(cx);
        let mut seen = HashSet::new();
        for session in &self.open_sessions {
            let state = session.read(cx);
            let Some(engine) = plan::engine(state.agent.descriptor().id).filter(|_| state.group.is_none()) else { continue };
            let busy = state.occupies_slot();
            if !busy && state.scheduled_order().is_none() { continue; }
            let key = session.entity_id().to_string();
            let conversation = state.conversation_id().map(|id| id.to_string());
            let project = state.project().to_path_buf();
            let journal = &mut self.crew.runs.journal;
            let result = if busy {
                match journal.chat_begin(&key, &project, conversation.clone(), engine) {
                    // Started while another window held the slot: count it as soon as one frees.
                    Err(QueueError::Capacity) => journal.chat_wait(&key, &project, conversation, engine),
                    other => other,
                }
            } else {
                journal.chat_wait(&key, &project, conversation, engine)
            };
            if let Err(error) = result { log::warn!("conversation lease: {error}"); }
            seen.insert(key);
        }
        for key in self.crew.runs.journal.chat_keys() {
            if seen.contains(&key) { continue; }
            if let Err(error) = self.crew.runs.journal.chat_end(&key) { log::warn!("conversation lease release: {error}"); }
        }
    }

    /// Stops a run without asking: members get a stop request and hold their slot until they exit.
    fn crew_stop_now(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(run) = self.crew.runs.journal.run_mut(id) else { return };
        run.stop();
        let members: Vec<(Entity<Session>, Option<SessionTicket>)> = self.crew.runs.members.iter_mut().filter(|member| member.run == id)
            .map(|member| { member.cancel = true; (member.session.clone(), member.lease) }).collect();
        for (member, lease) in members {
            if let Some(lease) = lease { self.crew.runs.journal.observe(id, lease, Lease::StopRequested); }
            member.update(cx, |session, cx| session.stop(cx));
        }
    }

    pub(super) fn crew_act(&mut self, id: &str, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        let id = id.to_owned();
        match act {
            Act::Detail(index) => {
                let key = (id, index);
                if !self.crew.runs.open.remove(&key) { self.crew.runs.open.insert(key); }
                cx.notify();
            }
            Act::Center => {
                self.crew.runs.expanded = Some(id);
                self.show_crew(2, window, cx);
            }
            Act::Origin => self.crew_reveal(&id, window, cx),
            Act::Approve => {
                if let Some(run) = self.crew.runs.journal.run_mut(&id) && run.approve() {
                    run.log.push(format!("已允许第 {} 阶段执行一次", run.step + 1));
                }
                self.crew_changed(cx);
            }
            Act::Interrupt(index) => {
                let Some(run) = self.crew.runs.journal.run_mut(&id) else { return };
                if !run.interrupt(index) { return; }
                let job = &run.jobs[index].id;
                let member = self.crew.runs.members.iter_mut().find(|member| member.run == id && member.job.as_ref() == Some(job));
                if let Some(member) = member {
                    member.cancel = true;
                    let (session, lease) = (member.session.clone(), member.lease);
                    if let Some(lease) = lease { self.crew.runs.journal.observe(&id, lease, Lease::StopRequested); }
                    session.update(cx, |session, cx| session.stop(cx));
                }
                self.crew_changed(cx);
            }
            Act::Retry(index) => {
                let Some(run) = self.crew.runs.journal.run_mut(&id) else { return };
                let retried = if index == LEAD { run.retry_lead() } else { run.retry(index) };
                if retried { self.crew.runs.open.remove(&(id.clone(), index)); }
                self.crew_changed(cx);
            }
            Act::Check(index) => self.crew_check(id, index, window, cx),
            Act::Stop => self.crew_ask_stop(id, window, cx),
            Act::Keep => {
                let Some(run) = self.crew.runs.journal.run(&id) else { return };
                let Some(job) = run.jobs.first() else { return };
                let role = job.seat.role.from_temporary(&run.text);
                self.open_role(role, super::editor::Origin::Keep, window, cx);
            }
        }
    }

    /// 核对: nothing is resent; once the user confirms the attempt is over, its slot is released.
    fn crew_check(&mut self, id: String, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = self.crew.runs.journal.run(&id) else { return };
        let job = if index == LEAD { run.lead.as_ref() } else { run.jobs.get(index) };
        let Some(job) = job.filter(|job| job.state == JobState::Unknown) else { return };
        let job_id = (index != LEAD).then_some(job.id.as_str());
        let job_key = job_id.map(str::to_owned);
        let attempt = job.attempt;
        let running = self.crew.runs.members.iter().any(|member| member.run == id && member.job.as_deref() == job_id);
        let name = job.seat.role.name.clone();
        let text = if running {
            format!("{name} 的执行仍在运行。请等待它结束，或停止整组。")
        } else {
            format!("Dolina 重启前，{name} 的执行没有返回退出回执。应用退出时已结束它的进程，未保存完整结果。确认后释放占用的名额，不会自动重试。")
        };
        let owner = cx.entity().downgrade();
        let mut buttons: Vec<(&'static str, Kind, super::flow::Run)> = vec![("取消", Kind::Ghost, Rc::new(|window: &mut Window, cx: &mut App| window.close_dialog(cx)))];
        if !running {
            buttons.push(("确认已退出", Kind::Primary, Rc::new(move |window: &mut Window, cx: &mut App| {
                window.close_dialog(cx);
                let id = id.clone();
                owner.update(cx, |this, cx| {
                    let Some(run) = this.crew.runs.journal.run_mut(&id) else { return; };
                    let index = match job_key.as_ref() {
                        Some(key) => match run.jobs.iter().position(|job| &job.id == key) {
                            Some(index) => Some(index),
                            None => return,
                        },
                        None => None,
                    };
                    let Some(job) = run.job_mut(index).filter(|job| job.attempt == attempt && job.state == JobState::Unknown) else { return; };
                    let lease = job.lease;
                    if let Some(index) = index { run.confirm_exit(index); } else { run.confirm_lead_exit(); }
                    run.log.push(format!("已核对 {name}，确认退出"));
                    if let Some(lease) = lease { this.crew.runs.journal.observe(&id, lease, Lease::Exited); }
                    this.crew_changed(cx);
                }).ok();
            })));
        }
        let text: SharedString = text.into();
        super::flow::ask("核对中断的执行".into(), move || note(text.clone(), false, Lucide::Shield), buttons, window, cx);
    }

    fn crew_ask_stop(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.entity().downgrade();
        super::flow::ask("停止整组执行？".into(), || note("已完成的结果会保留。正在运行的成员将收到中断请求，确认退出后才释放名额。", true, Lucide::Shield), vec![
            ("取消", Kind::Ghost, Rc::new(|window: &mut Window, cx: &mut App| window.close_dialog(cx))),
            ("确认停止", Kind::Risky, Rc::new(move |window: &mut Window, cx: &mut App| {
                window.close_dialog(cx);
                let id = id.clone();
                owner.update(cx, |this, cx| {
                    this.crew_stop_now(&id, cx);
                    this.crew_changed(cx);
                }).ok();
            })),
        ], window, cx);
    }

    /// 回到对话: shows the conversation the run came from, scrolled to its card.
    pub(in crate::workspace) fn open_run_alert(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = self.crew.runs.journal.run(id) else { return self.unavailable_alert(window, cx); };
        let anchor = run.anchor;
        let saved = run.conversation;
        let live = self.crew_origin(id, cx);
        let row = live.as_ref().and_then(|session| {
            let items = &session.read(cx).items;
            items.get(anchor).or_else(|| items.last()).map(|item| item.id)
        });
        let live = live.map(|session| session.downgrade());
        self.open_alert(crate::workspace::alerts::Target::Chat { live, saved, row }, window, cx);
    }

    fn crew_reveal(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = self.crew.runs.journal.run(id) else { return };
        let conversation = run.conversation;
        let origin = self.crew.runs.origins.get(id).and_then(WeakEntity::upgrade).or_else(|| conversation.and_then(|conversation|
            self.open_sessions.iter().find(|session| session.read(cx).conversation_id() == Some(conversation)).cloned()));
        if let Some(origin) = origin {
            self.close_crew(window, cx);
            self.open_session(origin, window, cx);
            self.crew_changed(cx);
            return;
        }
        let record = conversation.and_then(|conversation| store::conversation_store().load(conversation).ok());
        let Some(record) = record else {
            window.push_notification("原对话已不存在", cx);
            return;
        };
        self.close_crew(window, cx);
        self.open_stored(&SessionSummary::from_record(record), window, cx);
        self.crew_changed(cx);
    }
}

#[derive(Clone, Copy)]
pub(super) enum Act { Detail(usize), Center, Origin, Approve, Interrupt(usize), Retry(usize), Check(usize), Stop, Keep }

fn act(id: &str, act: Act) -> impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static {
    let id = id.to_owned();
    move |_, window, cx| {
        let id = id.clone();
        Workspace::with_global(window, cx, move |this, window, cx| this.crew_act(&id, act, window, cx));
    }
}

// ---------------------------------------------------------------------------
// `.ma-run`
// ---------------------------------------------------------------------------

pub(super) fn flow_icon(mode: Mode) -> Lucide { if mode == Mode::Flow { Lucide::GitFork } else { Lucide::Users } }

/// `.ma-stat`
fn stat(state: &'static str, label: &'static str, cx: &App) -> gpui_kit::Div {
    let tone = match state { "live" => Some(theme::BLUE), "done" => Some(theme::GREEN), "error" => Some(theme::RED), "wait" => Some(theme::ACCENT_TEXT), _ => None };
    let ink = tone.map_or_else(|| color(theme::MUTED), color);
    let dot = div().id("crew-stat-dot").size(px(6.)).flex_none().rounded_full().bg(ink);
    let dot = if state == "live" && !cx.reduce_motion() {
        // `maPulse`: a 4px ring that swells and fades every 1.6s.
        dot.with_animation("crew-stat-pulse", Animation::new(Duration::from_millis(1600)).repeat(), |dot, t| {
            let wave = 1. - (t * 2. - 1.).abs();
            let wave = wave * wave * (3. - 2. * wave);
            dot.shadow(vec![BoxShadow { color: alpha(theme::BLUE, 0.14), offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(4. * wave), inset: false }])
        }).into_any_element()
    } else { dot.into_any_element() };
    h_flex().flex_none().gap(px(6.)).text_size(px(12.5)).whitespace_nowrap().text_color(ink).child(dot).child(label)
}

fn job_stat(state: JobState, cx: &App) -> gpui_kit::Div {
    let key = match state {
        JobState::Live => "live", JobState::Done => "done", JobState::Error => "error", JobState::Unknown => "wait", _ => "",
    };
    stat(key, state.label(), cx)
}

fn run_stat(status: RunStatus, cx: &App) -> gpui_kit::Div {
    let key = match status {
        RunStatus::Live => "live", RunStatus::Done => "done", RunStatus::Error | RunStatus::Partial => "error",
        RunStatus::Wait | RunStatus::Unknown => "wait", RunStatus::Stopping | RunStatus::Stop => "",
    };
    stat(key, status.label(), cx)
}

fn model_of(role: &data::Role, cx: &App) -> String { super::editor::model_label(role, cx) }

/// The first lines of an answer, for the result summary.
/// The first sentence of a member's answer, without Markdown marks, for the result list.
pub(super) fn excerpt(text: &str) -> String {
    const MAX: usize = 140;
    let clean = |part: &str| -> String {
        let flat = part.lines().map(|line| line.trim().trim_start_matches(['#', '-', '*', '>']).trim()).collect::<Vec<_>>().join(" ");
        flat.replace("**", "").replace("__", "").replace('`', "").trim().to_owned()
    };
    let sentence_end = |flat: &str| flat.char_indices().find(|&(at, c)| matches!(c, '。' | '！' | '？') && flat[..at].chars().count() >= 8)
        .map(|(at, c)| at + c.len_utf8());
    // Headings, rules and short labels (such as a bold 「审查结论」 line) say nothing on their own.
    let label = |part: &str| {
        let part = part.trim();
        part.starts_with('#') || part.chars().all(|c| matches!(c, '-' | '*' | '_' | '=' | ' '))
            || (!part.contains('\n') && sentence_end(&clean(part)).is_none() && clean(part).chars().count() < 40)
    };
    let parts: Vec<&str> = text.split("\n\n").map(str::trim).filter(|part| !part.is_empty()).collect();
    let first = parts.iter().find(|part| !label(part)).or(parts.first()).copied().unwrap_or_default();
    let flat = clean(first);
    // Stop after the first full sentence, unless it is only a short label.
    let sentence = sentence_end(&flat).map_or(flat.as_str(), |end| &flat[..end]);
    if sentence.chars().count() <= MAX { sentence.to_owned() } else { format!("{}…", sentence.chars().take(MAX).collect::<String>().trim_end()) }
}

/// A delegation's card: `inside` when shown in 运行中心.
pub(super) fn run_card(runs: &Runs, run: &Run, inside: bool, cx: &App) -> AnyElement {
    let status = run.status();
    let id = run.id.as_str();
    let done: Vec<(usize, &Job)> = run.jobs.iter().enumerate().filter(|(_, job)| job.state == JobState::Done).collect();
    let partial = status == RunStatus::Partial;
    let complete = matches!(status, RunStatus::Done | RunStatus::Stop) && (!done.is_empty() || run.jobs.is_empty() && run.lead.as_ref().is_some_and(|lead| !lead.out.is_empty()));
    let key = SharedString::from(format!("crew-run-{id}{}", if inside { "-in" } else { "" }));
    let head = h_flex().w_full().flex_wrap().gap(px(9.)).px(px(16.)).py(px(13.)).bg(color(PAPER)).border_b_1().border_color(color(theme::LINE_SOFT))
        .child(Icon::new(flow_icon(run.plan.mode)).size(px(16.)).flex_none())
        .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(format!("{} · {}", run.plan.name, run.plan.mode.label())))
        .child(run_stat(status, cx));
    let mut rows: Vec<AnyElement> = vec![];
    let lead_row = run.lead.as_ref().filter(|lead| run.jobs.is_empty() && lead.state != JobState::Done);
    let shown: Vec<(usize, &Job)> = lead_row.map(|lead| (LEAD, lead)).into_iter().chain(run.jobs.iter().enumerate()).collect();
    for (index, job) in shown {
        let open = runs.open.contains(&(run.id.clone(), index));
        let role = &job.seat.role;
        let lead = index == LEAD;
        let stage = if run.plan.steps.len() > 1 && !lead { format!("阶段 {} · ", job.step + 1) } else { String::new() };
        let sub = format!("{} · {stage}{}", engine_name(&role.engine), if job.attempt > 0 { format!("第 {} 次", job.attempt) } else { model_of(role, cx) });
        let row_key = SharedString::from(format!("{key}-row-{index}"));
        let icon = if lead { pic(Lucide::Bot, theme::SLATE, true) } else { pic(glyph(role.glyph), hue(role.hue), true) };
        let toggle = h_flex().id(SharedString::from(format!("{row_key}-detail"))).test_support().flex_1().min_w(px(90.)).gap(px(9.)).rounded(px(6.))
            .tab_index(0).role(Role::Button).aria_label(format!("{} 的输出", role.name)).aria_expanded(open).cursor_pointer()
            .focus_visible(|style| style.bg(color(theme::HOVER)))
            .child(details(role.name.clone(), sub))
            .child(Icon::new(if open { Lucide::ChevronDown } else { Lucide::ChevronRight }).size(px(14.)).flex_none().text_color(color(theme::MUTED)))
            .on_click(act(id, Act::Detail(index)));
        let button = match job.state {
            JobState::Live if !lead => Some(action(SharedString::from(format!("{row_key}-interrupt")), "中断", None, Kind::Plain, true).on_click(act(id, Act::Interrupt(index)))),
            JobState::Error if !run.stopped && !run.stopping => Some(action(SharedString::from(format!("{row_key}-retry")), "重试", Some(Lucide::RefreshCw), Kind::Plain, true).on_click(act(id, Act::Retry(index)))),
            JobState::Unknown => Some(action(SharedString::from(format!("{row_key}-check")), "核对", None, Kind::Plain, true).on_click(act(id, Act::Check(index)))),
            _ => None,
        };
        let output = open.then(|| {
            let phase = runs.phase(id, (!lead).then_some(index));
            let body = if !job.out.is_empty() { crate::timeline::plain_reasoning(&job.out) } else {
                match job.state {
                    JobState::Live => phase.map_or_else(|| "正在执行…".into(), |phase| format!("{phase}…")),
                    JobState::Queue => "等待空闲名额".into(),
                    JobState::Unknown | JobState::Error if !job.note.is_empty() => job.note.clone(),
                    state => state.label().into(),
                }
            };
            let given: Vec<String> = job.seat.given(&run.files).filter_map(|file| file.file_name()).map(|name| name.to_string_lossy().into_owned()).collect();
            let sources = if given.is_empty() { "仅任务描述".to_owned() } else { given.join("、") };
            let source = if lead { format!("{} · {}", role.name, model_of(role, cx)) } else { format!("{} · {} · {sources}", role.revision_name(), model_of(role, cx)) };
            v_flex().id(SharedString::from(format!("{row_key}-out"))).ml(px(54.)).mr(px(16.)).mb(px(14.)).px(px(12.)).py(px(4.)).border_l_2().border_color(color(theme::LINE))
                .text_size(px(13.)).line_height(relative(1.7)).text_color(color(theme::TEXT_2))
                .with_animation(SharedString::from(format!("{row_key}-fresh")), Animation::new(Duration::from_millis(180)).with_easing(gpui_kit::ease_out_quint()),
                    |out, t| out.opacity(t).top(px(4. * (1. - t))))
                .child(small(source))
                .child(crate::timeline::member_output(format!("{row_key}-output"), div().whitespace_normal().child(body)))
        });
        rows.push(v_flex().w_full().when(!rows.is_empty(), |row| row.border_t_1().border_color(color(theme::LINE_SOFT)))
            .child(h_flex().w_full().gap(px(12.)).px(px(16.)).py(px(14.)).child(icon).child(toggle).child(job_stat(job.state, cx)).children(button))
            .children(output).into_any_element());
    }
    let pending = (status == RunStatus::Wait).then(|| run.plan.steps.get(run.step).map(|stage| {
        let names = stage.seats.iter().map(|seat| format!("{}（{}）", seat.role.name, engine_name(&seat.role.engine))).collect::<Vec<_>>().join("、");
        let tail = if stage.share { "将收到上一步结论和指定材料。" } else { "只接收指定材料。" };
        div().px(px(16.)).pb(px(14.)).child(note(format!("阶段 {} 需要确认。{names}{tail}", run.step + 1), true, Lucide::Shield))
    })).flatten();
    let summary = if run.jobs.is_empty() { "未调用成员".to_owned() } else { format!("{} / {} 已完成", done.len(), run.jobs.len()) };
    let footer = h_flex().w_full().flex_wrap().gap(px(9.)).px(px(16.)).py(px(13.)).bg(color(PAPER)).border_t_1().border_color(color(theme::LINE_SOFT))
        .child(div().flex_1().min_w_0().child(small(summary)))
        .child(if inside {
            action(SharedString::from(format!("{key}-origin")), "回到对话", Some(Lucide::MessageSquare), Kind::Ghost, true).on_click(act(id, Act::Origin))
        } else {
            action(SharedString::from(format!("{key}-center")), "运行中心", Some(Lucide::Rows3), Kind::Ghost, true).on_click(act(id, Act::Center))
        })
        .when(status == RunStatus::Wait, |footer| footer
            .child(action(SharedString::from(format!("{key}-deny")), "拒绝", None, Kind::Plain, true).on_click(act(id, Act::Stop)))
            .child(action(SharedString::from(format!("{key}-approve")), "允许一次", None, Kind::Plain, true).on_click(act(id, Act::Approve))))
        .when(matches!(status, RunStatus::Live | RunStatus::Error | RunStatus::Partial | RunStatus::Unknown), |footer| footer
            .child(action(SharedString::from(format!("{key}-stop")), "停止整组", None, Kind::Danger, true).on_click(act(id, Act::Stop))))
        .when(complete && !inside && run.jobs.first().is_some_and(|job| job.seat.role.temp), |footer| footer
            .child(action(SharedString::from(format!("{key}-keep")), "存为智能体…", Some(Lucide::Plus), Kind::Plain, true).on_click(act(id, Act::Keep))));
    let candidates = (!run.candidates.is_empty()).then(|| div().px(px(16.)).pt(px(14.))
        .child(note(format!("候选成员 · {}", run.candidates.join("、")), false, Lucide::Users)));
    let card = v_flex().w_full().rounded(px(14.)).border_1().border_color(color(theme::LINE)).bg(color(theme::MAIN)).overflow_hidden()
        .child(head).children(candidates).children(rows).children(pending).child(footer);
    let result = (complete || partial).then(|| {
        let title = if run.jobs.is_empty() { "主 Agent 独立回答" } else if partial { "已收到部分结果" } else if run.plan.mode == Mode::Direct { "已回复" } else { "结果已回传" };
        let lines: Vec<AnyElement> = if run.jobs.is_empty() {
            run.lead.iter().map(|lead| paragraph(crate::timeline::plain_reasoning(&lead.out)).into_any_element()).collect()
        } else {
            done.iter().map(|(index, job)| {
                let link = div().id(SharedString::from(format!("{key}-cite-{index}"))).test_support().flex_none().px(px(3.)).py(px(4.)).rounded(px(5.))
                    .tab_index(0).role(Role::Link).aria_label(format!("查看 {} 的输出", job.seat.role.name)).cursor_pointer()
                    .text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(color(theme::ACCENT_TEXT))
                    .hover(|style| style.bg(alpha(theme::ACCENT, 0.10))).focus_visible(|style| style.bg(alpha(theme::ACCENT, 0.10)))
                    .child(format!("{} ↗", job.seat.role.name)).on_click(act(id, Act::Detail(*index)));
                paragraph(excerpt(&job.out)).child(link).into_any_element()
            }).collect()
        };
        let tail = partial.then(|| paragraph("其余成员尚未完成，相关结论待核实。重试只运行中断的分支。".into()));
        let delivered = (run.delivered && run.plan.mode != Mode::Direct && !inside).then(|| small("下一条消息会带上这些结果。"));
        v_flex().mt(px(18.)).mb(px(12.)).text_size(px(14.)).line_height(relative(1.85))
            .child(div().font_weight(FontWeight::SEMIBOLD).child(title)).children(lines).children(tail).children(delivered)
    });
    v_flex().w_full().mt(px(10.)).mb(px(18.)).child(card).children(result).into_any_element()
}

fn paragraph(text: String) -> gpui_kit::Div {
    // The text shrinks and wraps inside the column; a source link added after it stays beside its first line.
    h_flex().w_full().items_baseline().gap(px(6.)).mt(px(6.)).text_size(px(14.)).text_color(color(theme::TEXT_2))
        .child(div().min_w_0().flex_shrink(1.).whitespace_normal().child(text))
}

/// The user's request above a run card, drawn like their own message.
fn request(text: &str) -> gpui_kit::Div {
    h_flex().w_full().justify_end().mt(px(8.))
        .child(div().max_w(relative(0.78)).px(px(16.)).py(px(10.)).rounded(px(18.)).bg(color(theme::USER_BG)).text_color(color(theme::USER_TEXT))
            .text_size(px(14.)).line_height(relative(1.6)).child(text.to_owned()))
}

fn card_with_request(runs: &Runs, run: &Run, cx: &App) -> AnyElement {
    v_flex().w_full().child(request(&run.text)).child(run_card(runs, run, false, cx)).into_any_element()
}

/// Run cards placed at a timeline row: those started before row `row` (`before`), or after the last row.
pub(crate) fn crew_cards(workspace: &WeakEntity<Workspace>, session: &Entity<Session>, row: usize, before: bool, cx: &App) -> Vec<AnyElement> {
    let Some(workspace) = workspace.upgrade() else { return vec![] };
    let runs = &workspace.read(cx).crew.runs;
    if runs.journal.runs.is_empty() { return vec![]; }
    let count = session.read(cx).items.len();
    runs.journal.runs.iter().filter(|run| {
        let at = run.anchor.min(count);
        // `usize::MAX` with no rows yet: every card of the conversation.
        let alone = count == 0 && row == usize::MAX;
        (alone || if before { at == row && at < count } else { row + 1 == count && at >= count }) && runs.belongs(run, session, cx)
    }).map(|run| card_with_request(runs, run, cx)).collect()
}

/// Whether `session` has delegations to show even without messages.
pub(crate) fn crew_has_cards(workspace: &WeakEntity<Workspace>, session: &Entity<Session>, cx: &App) -> bool {
    workspace.upgrade().is_some_and(|workspace| {
        let runs = &workspace.read(cx).crew.runs;
        runs.journal.runs.iter().any(|run| runs.belongs(run, session, cx))
    })
}

impl Workspace {
    pub(super) fn render_run_list(&self, tiny: bool, cx: &mut Context<Self>) -> AnyElement {
        let runs = &self.crew.runs;
        let filter = self.crew.run_filter;
        let list: Vec<&Run> = runs.journal.runs.iter().rev().filter(|run| {
            let status = run.status();
            match filter { 1 => attention(status), 2 => status == RunStatus::Live || status == RunStatus::Stopping, 3 => status.over(), _ => true }
        }).collect();
        let projects = |run: &Run| if store::is_chat_dir(&run.project) { "聊天".to_owned() } else { store::project_name(&run.project) };
        let count = list.len();
        let rows: Vec<AnyElement> = list.iter().enumerate().map(|(position, run)| {
            let open = runs.expanded.as_deref() == Some(run.id.as_str());
            let id = run.id.clone();
            let key = SharedString::from(format!("crew-event-{}", run.id));
            let when = when(run.created);
            let head = ends(h_flex(), position == 0, position + 1 == count && !open).id(key.clone()).test_support().w_full().gap(px(if tiny { 8. } else { 12. })).px(px(if tiny { 12. } else { 16. })).py(px(if tiny { 12. } else { 13. }))
                .tab_index(0).role(Role::Button).aria_label(run.plan.name.clone()).aria_expanded(open).cursor_pointer()
                .hover(|style| style.bg(color(theme::HOVER))).focus_visible(|style| style.bg(color(theme::HOVER)))
                .child(pic(flow_icon(run.plan.mode), VIOLET, false))
                .child(details(run.plan.name.clone(), format!("{} · {} · {when}", projects(run), run.plan.mode.label())))
                .child(run_stat(run.status(), cx))
                .child(Icon::new(if open { Lucide::ChevronDown } else { Lucide::ChevronRight }).size(px(14.)).flex_none().text_color(color(theme::MUTED)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.crew.runs.expanded = if this.crew.runs.expanded.as_deref() == Some(id.as_str()) { None } else { Some(id.clone()) };
                    cx.notify();
                }));
            let body = open.then(|| {
                let version = run.plan.version().map_or_else(|| "草稿".to_owned(), |version| version.to_string());
                let mut line = format!("{} v{version} · 最多 {} 项并行 · {} 分钟", run.plan.name, run.plan.limit, run.plan.timeout);
                if !run.log.is_empty() { line.push_str(&format!(" · {}", run.log.join(" · "))); }
                v_flex().px(px(18.)).pb(px(5.)).gap(px(15.))
                    .with_animation(SharedString::from(format!("{key}-fresh")), Animation::new(Duration::from_millis(180)).with_easing(gpui_kit::ease_out_quint()),
                        |body, t| body.opacity(t).top(px(4. * (1. - t))))
                    .child(small(line)).child(run_card(runs, run, true, cx))
            });
            v_flex().w_full().when(position > 0, |row| row.border_t_1().border_color(color(theme::LINE_SOFT))).child(head).children(body).into_any_element()
        }).collect();
        let list = if rows.is_empty() {
            div().w_full().py(px(52.)).px(px(8.)).text_center().text_color(color(theme::MUTED)).child("没有符合条件的运行").into_any_element()
        } else { v_flex().w_full().children(rows).into_any_element() };
        v_flex().w_full().gap(px(14.))
            .children(runs.problem.clone().map(|problem| note(problem, true, Lucide::Shield)))
            .child(v_flex().mt(px(4.)).rounded(px(14.)).border_1().border_color(color(theme::LINE)).bg(color(theme::MAIN)).overflow_hidden().child(list))
            .into_any_element()
    }
}

/// 刚刚, 12 分钟前, 3 小时前 or a date.
fn when(at: u64) -> String {
    let now = agent_core::now_ms();
    let minutes = now.saturating_sub(at) / 60_000;
    if minutes < 1 { "刚刚".into() } else if minutes < 60 { format!("{minutes} 分钟前") } else if minutes < 24 * 60 { format!("{} 小时前", minutes / 60) }
    else { crate::timeline::message_time(at).map_or_else(|| format!("{} 天前", minutes / 1440), |(short, _)| short) }
}

#[cfg(test)]
mod excerpt_tests {
    use super::excerpt;

    #[test]
    fn keeps_the_first_sentence_without_markdown() {
        let answer = "**结论（Q42）**：重试换新键会让同一笔退款被处理两次。网关无法识别重试。\n\n**证据**：refund.md";
        assert_eq!(excerpt(answer), "结论（Q42）：重试换新键会让同一笔退款被处理两次。");
        assert_eq!(excerpt("- `Q42` 没有风险"), "Q42 没有风险");
        let long = "很".repeat(200);
        assert_eq!(excerpt(&long).chars().count(), 141);
    }

    #[test]
    fn skips_headings_and_label_lines() {
        let answer = "## 审查结论（先说清楚证据边界）\n\n---\n\n**本次委派没有附带任何「实现材料」**：任务描述里只有分析型提问。我在当前环境下无法打开文件。\n\n### 1. 网络重试";
        assert_eq!(excerpt(answer), "本次委派没有附带任何「实现材料」：任务描述里只有分析型提问。");
        assert_eq!(excerpt("**审查结论**\n\n幂等键必须在首次发起前生成并随重试复用。"), "幂等键必须在首次发起前生成并随重试复用。");
        assert_eq!(excerpt("## 只有标题"), "只有标题");
    }
}

#[cfg(all(test, feature = "ui-test"))]
#[gpui_kit::test]
fn first_manual_delegation_respects_model_selection(cx: &mut gpui_kit::TestAppContext) {
    use crate::host::{AgentRuntime, AgentStatus};
    use crate::workspace::ui_tests::{fixture_window, palette_host};
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    cx.update(|cx| {
        let host = cx.global_mut::<AgentHost>();
        let native = agent_core::ModelInfo { id: "local".into(), provider: "provider".into(), ..Default::default() };
        host.replace(AgentKind::Pi, AgentRuntime { status: AgentStatus::Ready,
            models: vec![native.clone()], default_model: Some(native), ..Default::default() });
        host.catalog.providers = vec![serde_json::from_value(serde_json::json!({
            "id": "shared", "name": "Shared", "base_url": "http://127.0.0.1:1",
            "api": "Completions", "key": "None", "managed": false, "models": [{"id":"first"}, {"id":"second"}]
        })).unwrap()];
        host.catalog.default_model = Some(("pg-shared".into(), "first".into()));
    });
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.update(|_, cx| {
        let parent = workspace.read(cx).focused_session(cx).unwrap();
        let role = super::delegate::temp_role(AgentKind::Pi);
        parent.update(cx, |session, _| session.register_delegation("检查", cwd.path().into()).unwrap());
        let model = |agent, cx: &App| member_model(&role, agent, Some(&parent), cx).unwrap();
        assert_eq!(model(AgentKind::Pi, cx).unwrap().id, "first");
        let provider = &cx.global::<AgentHost>().catalog.providers[0];
        let choice = provider.info(&provider.models[1]);
        parent.update(cx, |session, cx| session.apply_route(choice, cx).unwrap());
        assert_eq!(model(AgentKind::Claude, cx).unwrap().id, "second");
        let host = cx.global_mut::<AgentHost>();
        host.catalog.offline.insert("shared".into());
        assert!(model(AgentKind::Claude, cx).is_none());
        cx.global_mut::<AgentHost>().catalog.default_model = Some(("native:pi:provider".into(), "local".into()));
        assert!(model(AgentKind::Claude, cx).is_none());
        assert_eq!(model(AgentKind::Pi, cx).unwrap().id, "local");
    });
}
