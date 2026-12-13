use crate::control::{Control, Iteration, Next};
use crate::{Flow, Question, Transfer};
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    Bundle, Capabilities, Completion, Engine, Error, Grant, Inputs, Join, Request, Result, Task,
    prepare,
};

/// Supplied by the trusted host. Never accept identity or capability reports
/// from a role definition, worker message or tool argument.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    pub project: String,
    pub session: String,
    pub stage: String,
    pub turn: String,
}

impl Owner {
    pub(crate) fn key(&self) -> Result<String> {
        if [&self.project, &self.session, &self.stage, &self.turn]
            .iter()
            .any(|v| v.trim().is_empty() || v.len() > 4096)
        {
            return Err(Error::Invalid("owner"));
        }
        Ok(serde_json::to_string(self)?)
    }
}

/// Ephemeral material. Only content digests and authorized routes are pinned
/// in the run snapshot. Rehydrate and check on every claim and retry.
#[derive(Default)]
pub struct Context {
    pub inputs: Inputs,
    /// Optional per-task resource requirements controlled by the host.
    pub pools: crate::ResourcePools,
    /// Field-level routes explicitly permitted by the host for this plan.
    pub transfers: BTreeSet<Transfer>,
    /// Rehydrate approved human input by question id, never by a shared name.
    pub answers: BTreeMap<Uuid, String>,
    /// Keyed by role id. A missing entry is a denial.
    pub routes: BTreeMap<String, (Grant, Capabilities)>,
}

impl Context {
    fn request(&self, bundle: &Bundle, task: &Task) -> Result<Request> {
        let agent = bundle
            .agents
            .iter()
            .find(|a| a.id == task.agent)
            .ok_or(Error::Unauthorized)?;
        let (grant, cap) = self.routes.get(&task.agent).ok_or(Error::Unauthorized)?;
        Ok(prepare(agent, task, grant, cap, &self.inputs)?)
    }

    pub(crate) fn fingerprint(&self, bundle: &Bundle, task: &Task) -> Result<[u8; 32]> {
        let request = self.request(bundle, task)?;
        let base = (&request.inputs, &self.routes[&task.agent].0);
        let bytes = match self.pools.get(&task.id) {
            Some(names) => serde_json::to_vec(&(base, names))?,
            None => serde_json::to_vec(&base)?,
        };
        Ok(Sha256::digest(bytes).into())
    }
}

/// Per-database concurrency caps for managed attempts. All limits include
/// attempts awaiting termination or reconciliation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub total: usize,
    pub codex: usize,
    pub pi: usize,
    /// Older stores must opt in to the newly supported engine.
    #[serde(default)]
    pub claude: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            total: 2,
            codex: 2,
            pi: 2,
            claude: 2,
        }
    }
}

impl Limits {
    pub(crate) fn take(&mut self, engine: Engine) -> bool {
        let slots = match engine {
            Engine::Codex => &mut self.codex,
            Engine::Pi => &mut self.pi,
            Engine::Claude => &mut self.claude,
        };
        if self.total == 0 || *slots == 0 {
            return false;
        }
        self.total -= 1;
        *slots -= 1;
        true
    }
}

/// A single host-dispatched attempt, also used to reject stale callbacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticket {
    pub(crate) run: Uuid,
    pub(crate) attempt: Uuid,
}

impl Ticket {
    pub fn run(&self) -> Uuid {
        self.run
    }
    pub fn attempt(&self) -> Uuid {
        self.attempt
    }
}

/// Never clone or persist a launch request. A successful claim is already
/// recorded as potentially sent, even if the host dies before spawning.
#[derive(Debug)]
pub struct Dispatch {
    pub ticket: Ticket,
    pub request: Request,
    pub deadline_ms: u64,
    pub(crate) cost_ceiling: Option<u64>,
    pub(crate) issued_ticket: Ticket,
}

impl Dispatch {
    /// The host must enforce this limit before allowing an outbound request.
    pub fn cost_ceiling_microusd(&self) -> Option<u64> {
        self.cost_ceiling
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    Pending,
    Awaiting,
    Omitted,
    InvalidData,
    Declined,
    Expired,
    Exhausted,
    Dispatching,
    Running,
    Stopping,
    Uncertain,
    Succeeded,
    Failed,
    Interrupted,
    TimedOut,
    Cancelled,
    Skipped,
}
impl State {
    pub fn holds_slot(self) -> bool {
        matches!(
            self,
            Self::Dispatching | Self::Running | Self::Stopping | Self::Uncertain
        )
    }
    pub fn terminal(self) -> bool {
        !matches!(self, Self::Pending | Self::Awaiting) && !self.holds_slot()
    }
    fn retryable(self) -> bool {
        matches!(self, Self::Failed | Self::Interrupted | Self::TimedOut)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Succeeded,
    Partial,
    Failed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StopReason {
    User,
    Timeout,
    Revoked,
}

/// Do not persist raw engine errors, which may include sensitive payloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Failure {
    Worker,
    InvalidOutput,
}

/// Engine-local correlation identifiers. A match is useful for reconciliation
/// but does not mean the process is alive or its session can be resumed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NativeTurn {
    Pi { prompt: String },
    Claude { session: String },
    Codex { thread: String, turn: String },
}

/// Native handle is an opaque reference into the host's protected session
/// log, not a command or an engine credential.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    pub ticket: Ticket,
    #[serde(default)]
    pub authorization: Option<Uuid>,
    pub started_ms: u64,
    pub deadline_ms: u64,
    pub finished_ms: Option<u64>,
    pub native: Option<String>,
    #[serde(default)]
    pub binding: Option<NativeTurn>,
    pub failure: Option<Failure>,
    pub stop: Option<StopReason>,
    pub state: State,
    pub output: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskStatus {
    pub id: String,
    pub agent: String,
    pub revision: u32,
    pub engine: Engine,
    pub model: String,
    pub state: State,
    pub attempts: Vec<Attempt>,
    pub blocked: Option<StopReason>,
    #[serde(default)]
    pub question: Option<Question>,
}

impl TaskStatus {
    pub fn current(&self) -> Option<&Attempt> {
        self.attempts.last()
    }
    fn update(&mut self, state: State) {
        self.state = state;
        if let Some(a) = self.attempts.last_mut() {
            a.state = state
        }
    }
    fn stop(&mut self, why: StopReason) {
        if why != StopReason::Timeout && self.blocked != Some(StopReason::Revoked) {
            self.blocked = Some(why);
        }
        // Keep the successful attempt for host audit, but withdraw the result.
        if why == StopReason::Revoked && self.state == State::Succeeded {
            self.state = State::Cancelled;
        }
        if matches!(self.state, State::Pending | State::Awaiting) {
            self.question = None;
            self.state = if why == StopReason::Timeout {
                State::TimedOut
            } else {
                State::Cancelled
            };
        } else if self.state.holds_slot() {
            let stop = &mut self.attempts.last_mut().expect("active attempt").stop;
            if stop.is_none() || why != StopReason::Timeout {
                *stop = Some(why);
            }
            if self.state != State::Uncertain {
                self.update(State::Stopping)
            }
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub run: Uuid,
    pub deadline_ms: u64,
    pub stopped: Option<StopReason>,
    /// While true, the parent may still select optional templates.
    #[serde(default)]
    pub accepting: bool,
    /// In workflow definition order, regardless of completion order.
    pub tasks: Vec<TaskStatus>,
    pub outcome: Option<Outcome>,
    pub version: u32,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub task: String,
    pub state: State,
    pub attempt: Option<Uuid>,
    pub output: Option<String>,
}

/// A versioned local delivery. Reading it never dispatches a model request.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    pub run: Uuid,
    pub version: u32,
    pub outcome: Outcome,
    pub entries: Vec<Entry>,
}

/// Exists only between claim and the first admission, binding or completion.
/// A legacy Dispatching record without this proof must be reconciled.
#[derive(Serialize, Deserialize)]
struct Reservation {
    digest: [u8; 32],
    approval_expires_ms: Option<u64>,
}

impl Reservation {
    fn expired(&self, now: u64) -> bool {
        self.approval_expires_ms.is_some_and(|at| now >= at)
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Run {
    #[serde(default)]
    reservations: BTreeMap<Uuid, Reservation>,
    pub plan: Bundle,
    #[serde(default)]
    pub comparison: bool,
    #[serde(default)]
    pub pools: crate::ResourcePools,
    #[serde(default)]
    pub control: Control,
    fingerprints: Vec<[u8; 32]>,
    pub status: Snapshot,
    pub(crate) last_ms: u64,
}

impl Run {
    pub fn new(plan: &Bundle, ctx: &Context, now: u64) -> Result<Self> {
        plan.validate()?;
        let deadline_ms = now
            .checked_add(u64::from(plan.team.timeout_seconds) * 1000)
            .ok_or(Error::Invalid("clock"))?;
        let mut run = Self {
            plan: plan.clone(),
            comparison: false,
            pools: crate::ResourcePools::new(),
            control: Control::default(),
            fingerprints: vec![],
            reservations: BTreeMap::new(),
            status: Snapshot {
                run: Uuid::new_v4(),
                deadline_ms,
                stopped: None,
                tasks: vec![],
                accepting: false,
                outcome: None,
                version: 0,
            },
            last_ms: now,
        };
        for t in &plan.workflow.tasks {
            run.register(t, ctx)?;
        }
        Ok(run)
    }

    pub fn governed(flow: &Flow, ctx: &Context, now: u64) -> Result<Self> {
        let mut run = Self::new(&flow.bundle, ctx, now)?;
        run.control = Control::new(flow, &run.fingerprints, ctx)?;
        for t in run.plan.workflow.tasks.iter().chain(&flow.optional) {
            if let Some(names) = ctx.pools.get(&t.id) {
                run.pools.insert(t.id.clone(), names.clone());
            }
            run.control.authorize(t, ctx)?;
        }
        run.status.accepting = !flow.optional.is_empty();
        Ok(run)
    }
    pub(crate) fn register(&mut self, t: &Task, ctx: &Context) -> Result<()> {
        self.control.authorize(t, ctx)?;
        if let Some(names) = ctx.pools.get(&t.id) {
            self.pools.insert(t.id.clone(), names.clone());
        }
        self.fingerprints.push(ctx.fingerprint(&self.plan, t)?);
        let g = &ctx.routes[&t.agent].0;
        self.status.tasks.push(TaskStatus {
            id: t.id.clone(),
            agent: t.agent.clone(),
            revision: g.revision,
            engine: g.engine,
            model: g.model.clone(),
            state: State::Pending,
            attempts: vec![],
            blocked: None,
            question: None,
        });
        Ok(())
    }
    pub fn same_intent(&self, other: &Self) -> bool {
        if self.comparison != other.comparison {
            return false;
        }
        match (&self.control.initial, &other.control.initial) {
            (Some(a), Some(b)) => a == b,
            (None, None) => self.plan == other.plan && self.fingerprints == other.fingerprints,
            _ => false,
        }
    }
    pub(crate) fn recheck(&self, ctx: &Context, n: usize) -> Result<()> {
        let t = &self.plan.workflow.tasks[n];
        self.control.authorize(t, ctx)?;
        if ctx.fingerprint(&self.plan, t)? != self.fingerprints[n] {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }
    pub fn active(&self) -> impl Iterator<Item = &TaskStatus> {
        self.status.tasks.iter().filter(|s| s.state.holds_slot())
    }
    pub fn advance(&mut self, now: u64) {
        // A backwards wall-clock adjustment must not re-open a lease.
        self.last_ms = self.last_ms.max(now);
        if self.last_ms >= self.status.deadline_ms {
            self.status.accepting = false;
        }
        for task in &mut self.status.tasks {
            if self.last_ms >= self.status.deadline_ms
                || (task.state.holds_slot()
                    && task
                        .current()
                        .is_some_and(|a| self.last_ms >= a.deadline_ms))
            {
                task.stop(StopReason::Timeout);
            } else if matches!(task.state, State::Awaiting | State::Pending)
                && task
                    .question
                    .as_ref()
                    .is_some_and(|q| self.last_ms >= q.expires_ms)
            {
                task.state = State::Expired;
            }
        }
    }
    fn dependencies(&self, n: usize) -> impl Iterator<Item = State> + '_ {
        self.plan.workflow.tasks[n].after.iter().map(|id| {
            self.status
                .tasks
                .iter()
                .find(|t| &t.id == id)
                .expect("validated dependency")
                .state
        })
    }
    /// Propagate blocked edges to a fixed point, including reverse-order DAGs.
    pub fn settle(&mut self) -> Option<Delivery> {
        if self.status.outcome.is_some() {
            return None;
        }
        loop {
            let mut changed = false;
            for n in 0..self.status.tasks.len() {
                if self.status.tasks[n].state != State::Pending {
                    continue;
                }
                let next = if self
                    .dependencies(n)
                    .any(|s| s.terminal() && !matches!(s, State::Succeeded | State::Omitted))
                {
                    Next::Blocked(State::Skipped)
                } else if self.dependencies(n).any(|s| !s.terminal()) {
                    continue;
                } else if self.dependencies(n).any(|s| s == State::Omitted) {
                    Next::Blocked(State::Omitted)
                } else {
                    self.next(n).unwrap_or(Next::Blocked(State::InvalidData))
                };
                let t = &mut self.status.tasks[n];
                match next {
                    Next::Ready => continue,
                    Next::Blocked(state) => t.state = state,
                    Next::Ask(q) => {
                        t.question = Some(q);
                        t.state = State::Awaiting;
                    }
                }
                changed = true;
            }
            if !changed {
                break;
            }
        }
        if self.status.accepting || !self.status.tasks.iter().all(|t| t.state.terminal()) {
            return None;
        }
        if self.status.stopped.is_some() {
            self.status.outcome = Some(Outcome::Cancelled);
            return None;
        }
        let success = self
            .status
            .tasks
            .iter()
            .filter(|t| t.state == State::Succeeded)
            .count();
        let selected = self
            .status
            .tasks
            .iter()
            .filter(|t| t.state != State::Omitted)
            .count();
        let outcome = if success == selected {
            Outcome::Succeeded
        } else if success == 0 || self.plan.workflow.finish.join == Join::AllSuccess {
            Outcome::Failed
        } else {
            Outcome::Partial
        };
        self.status.outcome = Some(outcome);
        self.status.version += 1;
        let entries = self
            .status
            .tasks
            .iter()
            .map(|t| Entry {
                task: t.id.clone(),
                state: t.state,
                attempt: t
                    .current()
                    .filter(|a| a.state == t.state)
                    .map(|a| a.ticket.attempt),
                output: t
                    .current()
                    .filter(|_| t.state == State::Succeeded)
                    .and_then(|a| a.output.clone()),
            })
            .collect();
        Some(Delivery {
            run: self.status.run,
            version: self.status.version,
            outcome,
            entries,
        })
    }

    pub fn ready(&self, index: usize) -> bool {
        self.status.tasks[index].state == State::Pending
            && self
                .dependencies(index)
                .all(|state| state == State::Succeeded)
    }
    /// Queue registration and reservation must validate the same material,
    /// including approved answers and fields derived from predecessor outputs.
    pub(crate) fn checked_request(&self, ctx: &Context, i: usize) -> Result<Request> {
        self.recheck(ctx, i)?;
        let mut request = ctx.request(&self.plan, &self.plan.workflow.tasks[i])?;
        self.fill(i, ctx, &mut request)?;
        Ok(request)
    }

    pub fn claim(
        &mut self,
        ctx: &Context,
        mut slots: Limits,
        blocked: crate::ResourcePools,
    ) -> Result<Vec<Dispatch>> {
        if self.status.stopped.is_some() || self.status.outcome.is_some() {
            return Ok(vec![]);
        }
        let mut room = self
            .plan
            .team
            .max_parallel
            .saturating_sub(self.active().count());
        let mut jobs = Vec::new();
        for (i, t) in self.plan.workflow.tasks.iter().enumerate() {
            if room == 0 {
                break;
            }
            if !self.ready(i) || blocked.contains_key(&t.id) {
                continue;
            }
            if !slots.take(self.status.tasks[i].engine) {
                continue;
            }
            let request = self.checked_request(ctx, i)?;
            let task = &mut self.status.tasks[i];
            let ticket = Ticket {
                run: self.status.run,
                attempt: Uuid::new_v4(),
            };
            let deadline_ms = self.status.deadline_ms.min(
                self.last_ms
                    .saturating_add(u64::from(t.timeout_seconds) * 1000),
            );
            self.reservations.insert(
                ticket.attempt,
                Reservation {
                    digest: request.digest()?,
                    approval_expires_ms: task.question.as_ref().map(|q| q.expires_ms),
                },
            );
            task.state = State::Dispatching;
            task.attempts.push(Attempt {
                ticket,
                authorization: task.question.take().map(|q| q.id),
                started_ms: self.last_ms,
                deadline_ms,
                finished_ms: None,
                native: None,
                binding: None,
                failure: None,
                stop: None,
                state: task.state,
                output: None,
            });
            jobs.push(Dispatch {
                cost_ceiling: None,
                issued_ticket: ticket,
                ticket,
                request,
                deadline_ms,
            });
            room -= 1;
        }
        Ok(jobs)
    }

    fn task(&mut self, ticket: Ticket) -> Result<&mut TaskStatus> {
        self.status
            .tasks
            .iter_mut()
            .find(|s| s.current().is_some_and(|a| a.ticket == ticket))
            .ok_or(Error::Stale)
    }
    pub fn admit(&mut self, job: &Dispatch, ctx: &Context, native: &str) -> Result<()> {
        if job.ticket != job.issued_ticket {
            return Err(Error::Unauthorized);
        }
        let ticket = job.ticket;
        let n = self
            .status
            .tasks
            .iter()
            .position(|task| task.current().is_some_and(|a| a.ticket == ticket))
            .ok_or(Error::Stale)?;
        let task = &self.status.tasks[n];
        let a = task.current().ok_or(Error::Stale)?;
        if self.status.stopped.is_some()
            || task.blocked.is_some()
            || task.state != State::Dispatching
            || a.stop.is_some()
            || a.native.is_some()
            || self.last_ms >= a.deadline_ms
        {
            return Err(Error::State);
        }
        let reservation = self
            .reservations
            .get(&ticket.attempt)
            .ok_or(Error::Unauthorized)?;
        if reservation.expired(self.last_ms)
            || job.deadline_ms != a.deadline_ms
            || job.request.digest()? != reservation.digest
        {
            return Err(Error::Unauthorized);
        }
        // Recheck the host's current grants and field-transfer permissions.
        // The original fingerprint covers static inputs. The reservation also
        // covers projected results, loop feedback and the approved answer.
        self.recheck(ctx, n)?;
        if let Some(gate) = self
            .control
            .rules
            .get(&task.id)
            .and_then(|rule| rule.gate.as_ref())
        {
            let id = a.authorization.ok_or(Error::Unauthorized)?;
            if reservation.approval_expires_ms.is_none() {
                return Err(Error::Unauthorized);
            }
            if let Some(key) = &gate.input {
                let answer = ctx.answers.get(&id).ok_or(Error::Unauthorized)?;
                if job.request.inputs.get(key) != Some(answer) {
                    return Err(Error::Unauthorized);
                }
            }
        }
        self.bind(ticket, native)
    }

    pub fn discard_unsent(&mut self, ticket: Ticket) -> Result<()> {
        let now = self.last_ms;
        let reservation = self.reservations.get(&ticket.attempt).ok_or(Error::State)?;
        let expired = reservation.expired(now);
        let task = self.task(ticket)?;
        if !matches!(task.state, State::Dispatching | State::Stopping)
            || task.current().is_some_and(|a| a.native.is_some())
        {
            return Err(Error::State);
        }
        if expired && task.state == State::Dispatching {
            task.attempts.last_mut().ok_or(Error::Stale)?.finished_ms = Some(now);
            task.update(State::Expired);
            self.reservations.remove(&ticket.attempt);
            return Ok(());
        }
        // Reuse normal terminal handling so a user stop, revocation or timeout
        // wins over a local failure to launch.
        self.complete(ticket, Completion::Failed(String::new()))
    }

    pub fn should_interrupt(&self, ticket: Ticket) -> bool {
        let Some(task) = self
            .status
            .tasks
            .iter()
            .find(|task| task.current().is_some_and(|a| a.ticket == ticket))
        else {
            return true;
        };
        self.status.stopped.is_some()
            || task.blocked.is_some()
            || match task.state {
                State::Dispatching => self
                    .reservations
                    .get(&ticket.attempt)
                    .is_none_or(|r| r.expired(self.last_ms)),
                State::Running => false,
                _ => true,
            }
    }

    pub fn record_turn(&mut self, ticket: Ticket, key: &str, binding: NativeTurn) -> Result<()> {
        let task = self.task(ticket)?;
        let valid =
            |id: &str| !id.trim().is_empty() && id.len() <= 1024 && !id.contains(char::is_control);
        let matches = match (&binding, task.engine) {
            (NativeTurn::Pi { prompt }, Engine::Pi) => valid(prompt),
            (NativeTurn::Claude { session }, Engine::Claude) => {
                valid(session) && Uuid::parse_str(session).is_ok()
            }
            (NativeTurn::Codex { thread, turn }, Engine::Codex) => valid(thread) && valid(turn),
            _ => false,
        };
        if !matches || !matches!(task.state, State::Running | State::Stopping) {
            return Err(Error::State);
        }
        let attempt = task.attempts.last_mut().ok_or(Error::Stale)?;
        if attempt.native.as_deref() != Some(key) || attempt.binding.is_some() {
            return Err(Error::Conflict);
        }
        attempt.binding = Some(binding);
        Ok(())
    }
    pub fn bind(&mut self, ticket: Ticket, native: &str) -> Result<()> {
        if native.trim().is_empty() || native.len() > 1024 {
            return Err(Error::Invalid("native handle"));
        }
        let task = self.task(ticket)?;
        if !task.state.holds_slot() {
            return Err(Error::State);
        }
        let a = task.attempts.last_mut().unwrap();
        if a.native.as_deref().is_some_and(|h| h != native) {
            return Err(Error::Conflict);
        }
        a.native = Some(native.to_owned());
        if task.state == State::Dispatching {
            task.update(State::Running);
        }
        self.reservations.remove(&ticket.attempt);
        Ok(())
    }
    pub fn complete(&mut self, ticket: Ticket, result: Completion) -> Result<()> {
        let now = self.last_ms;
        let task = self
            .status
            .tasks
            .iter_mut()
            .find(|s| s.current().is_some_and(|a| a.ticket == ticket))
            .ok_or(Error::Stale)?;
        if !task.state.holds_slot() {
            return Err(Error::Stale);
        }
        self.reservations.remove(&ticket.attempt);
        if matches!(result, Completion::Unknown) {
            task.update(State::Uncertain);
            return Ok(());
        }
        let iteration = match &result {
            Completion::Success(text) if text.len() <= 65536 => self.control.iteration(task, text),
            _ => Ok(Iteration::Done),
        };
        let a = task.attempts.last_mut().unwrap();
        let state = match a.stop {
            Some(StopReason::Timeout) => State::TimedOut,
            Some(StopReason::User | StopReason::Revoked) => State::Cancelled,
            None => match result {
                Completion::Success(text)
                    if text.trim().is_empty() || text.len() > 65536 || iteration.is_err() =>
                {
                    a.failure = Some(Failure::InvalidOutput);
                    State::Failed
                }
                Completion::Success(text) => {
                    a.output = Some(text);
                    match iteration? {
                        Iteration::Done => State::Succeeded,
                        Iteration::Exhausted => State::Exhausted,
                        Iteration::Again => {
                            a.state = State::Succeeded;
                            a.finished_ms = Some(now);
                            task.state = State::Pending;
                            return Ok(());
                        }
                    }
                }
                Completion::InvalidOutput => {
                    a.failure = Some(Failure::InvalidOutput);
                    State::Failed
                }
                Completion::Failed(_) => {
                    a.failure = Some(Failure::Worker);
                    State::Failed
                }
                Completion::Interrupted => State::Interrupted,
                Completion::Unknown => unreachable!(),
            },
        };
        a.finished_ms = Some(now);
        task.update(state);
        Ok(())
    }
    pub fn retry(&mut self, ticket: Ticket, ctx: &Context) -> Result<()> {
        if self.status.stopped.is_some() || self.last_ms >= self.status.deadline_ms {
            return Err(Error::State);
        }
        let n = self
            .status
            .tasks
            .iter()
            .position(|t| t.current().is_some_and(|a| a.ticket == ticket))
            .ok_or(Error::Stale)?;
        let task = &self.status.tasks[n];
        if !task.state.retryable() || task.blocked.is_some() || self.control.spent(task) {
            return Err(Error::State);
        }
        self.recheck(ctx, n)?;
        self.status.tasks[n].state = State::Pending;
        self.status.outcome = None;
        for t in &mut self.status.tasks {
            if t.state == State::Skipped && t.blocked.is_none() {
                t.state = State::Pending
            }
        }
        Ok(())
    }
    pub fn cancel(&mut self, task: Option<&str>, why: StopReason) -> Result<()> {
        if why == StopReason::Timeout {
            return Err(Error::Invalid("stop reason"));
        }
        if let Some(id) = task {
            if !self.status.tasks.iter().any(|s| s.id == id) {
                return Err(Error::NotFound);
            }
            // A descendant may already be waiting for approval, executing, or
            // finished. Cover the whole reachable subgraph in either DAG order.
            let mut affected = BTreeSet::from([id]);
            if why == StopReason::Revoked {
                loop {
                    let before = affected.len();
                    for task in &self.plan.workflow.tasks {
                        if task.after.iter().any(|p| affected.contains(p.as_str())) {
                            affected.insert(task.id.as_str());
                        }
                    }
                    if affected.len() == before {
                        break;
                    }
                }
            }
            for task in &mut self.status.tasks {
                if affected.contains(task.id.as_str()) {
                    task.stop(why);
                }
            }
        } else {
            self.status.stopped = Some(why);
            self.status.accepting = false;
            for s in &mut self.status.tasks {
                s.stop(why)
            }
        }
        Ok(())
    }
}
