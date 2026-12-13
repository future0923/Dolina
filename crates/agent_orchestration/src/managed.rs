//! Supervise a single, host-owned adapter connection without holding a DB
//! transaction over process or network I/O. A dedicated connection per worker
//! lets a control window cancel a job even while the transport is quiet.
use std::{
    cell::Cell,
    panic::{AssertUnwindSafe, catch_unwind},
    time::{Duration, Instant},
};

use serde_json::Value;
use uuid::Uuid;

use crate::{
    Capabilities, Completion, Context, Dispatch, Engine, Error, NativeTurn, Owner, Request, Result,
    Store, Stream,
};

/// Events originate from the trusted adapter, never from model text. A relay
/// must block the outbound request until the host answers Forward with permit().
pub enum WorkerEvent {
    Idle,
    Pi {
        prompt: String,
    },
    /// The host supplies a fresh UUID before launch. Forward the native
    /// system/init frame separately, before requesting relay permission.
    Claude {
        session: String,
    },
    Codex {
        thread: String,
        turn: String,
    },
    Forward,
    Frame(Value),
    /// Before sending the native interrupt. The RPC acknowledgement is a Frame.
    Interrupt(Value),
    /// Both the connection and its worker have exited and been reaped.
    Exited,
}

/// Implementations must enforce their reported configuration, use bounded I/O,
/// and stop/reap their worker on Drop, including on protocol error or panic.
/// The host owns the mapping from the opaque connection key to native handles.
pub trait ManagedWorker {
    /// A host-pinned destination consumes a matching project approval.
    /// Never derive this identity from the prompt or the worker's reply.
    fn destination(&self) -> Option<&str> {
        None
    }
    /// Live routes may require a pinned host signer even on a project that
    /// has never enabled signed approvals. Such routes cannot run ungated.
    fn requires_signed_approval(&self) -> bool {
        false
    }
    /// Reject unsupported inputs before admission. This must be local and have no side effects.
    fn preflight(&self, _request: &Request) -> Result<()> {
        Ok(())
    }
    /// Install a hard per-attempt limit locally before any I/O. Fail closed
    /// unless this adapter can enforce the bound on the entire attempt.
    fn enforce_cost_ceiling(&mut self, _microusd: u64) -> Result<()> {
        Err(Error::Budget)
    }
    fn capabilities(&self) -> Result<Capabilities>;
    fn start(&mut self, connection: &str, request: &Request) -> Result<()>;
    fn poll(&mut self, wait: Duration) -> Result<WorkerEvent>;
    fn permit(&mut self) -> Result<()>;
    fn interrupt(&mut self) -> Result<()>;
}

/// All slow checks happen before the transactional admission or release.
pub(crate) trait Gate {
    fn expires_ms(&self) -> u64 {
        u64::MAX
    }
    fn validate(&self, job: &Dispatch, worker: &dyn ManagedWorker) -> Result<()>;
    fn register(&self, db: &rusqlite::Connection, job: &Dispatch, now: u64) -> Result<()>;
    fn release(&self, store: &mut Store, owner: &Owner, job: &Dispatch, now: u64) -> Result<()>;
}

impl Gate for () {
    fn validate(&self, _: &Dispatch, worker: &dyn ManagedWorker) -> Result<()> {
        if worker.destination().is_some() || worker.requires_signed_approval() {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }

    fn register(&self, _: &rusqlite::Connection, _: &Dispatch, _: u64) -> Result<()> {
        Ok(())
    }

    fn release(&self, _: &mut Store, _: &Owner, _: &Dispatch, _: u64) -> Result<()> {
        Ok(())
    }
}

impl Store {
    /// Consumes an unsent reservation. A denied admission sends nothing. After
    /// admission, a missing terminal, bad protocol, panic or failed shutdown
    /// leaves a counted Uncertain attempt. Check snapshot for the actual state.
    pub fn supervise(
        &mut self,
        owner: &Owner,
        job: Dispatch,
        ctx: &Context,
        worker: impl ManagedWorker,
        now: impl Fn() -> u64,
    ) -> Result<()> {
        self.supervise_with(owner, job, ctx, worker, now, ())
    }

    pub(crate) fn supervise_with(
        &mut self,
        owner: &Owner,
        job: Dispatch,
        ctx: &Context,
        mut worker: impl ManagedWorker,
        now: impl Fn() -> u64,
        gate: impl Gate,
    ) -> Result<()> {
        // Never forget an observed deadline if the wall clock moves backwards
        // between a read-only poll and the transaction recording completion.
        let initial = now();
        let origin = Instant::now();
        let highest = Cell::new(initial);
        let now = || {
            let elapsed = initial.saturating_add(origin.elapsed().as_millis() as u64);
            let value = now().max(highest.get()).max(elapsed);
            highest.set(value);
            value
        };
        // Never let a substituted public ticket retire a different job's
        // reservation through the preflight failure path.
        let ticket = job.issued_ticket;
        let key = Uuid::new_v4().to_string();
        let admission = catch_unwind(AssertUnwindSafe(|| {
            if job.ticket != ticket {
                return Err(Error::Unauthorized);
            }
            let caps = worker.capabilities()?;
            // This Claude transport only implements isolated text prompts.
            // Reject a richer role before starting the process, even if an
            // adapter claims it can provide that broader capability.
            if job.request.engine == Engine::Claude
                && (job.request.access != crate::Access::InputOnly || !job.request.tools.is_empty())
            {
                return Err(Error::Unauthorized);
            }
            if ctx.routes.get(&job.request.agent).map(|r| &r.1) != Some(&caps) {
                return Err(Error::Unauthorized);
            }
            gate.validate(&job, &worker)?;
            worker.preflight(&job.request)?;
            if let Some(limit) = job.cost_ceiling_microusd() {
                worker.enforce_cost_ceiling(limit)?;
            }
            let checked = now();
            let waiting = Instant::now();
            self.update(owner, ticket.run(), checked, |db, run| {
                run.advance(checked.saturating_add(waiting.elapsed().as_millis() as u64));
                if crate::store::revoked(db, &owner.key()?)? {
                    return Err(Error::Unauthorized);
                }
                crate::budget::verify(db, &job)?;
                run.admit(&job, ctx, &key)?;
                gate.register(db, &job, run.last_ms)
            })?;
            Ok(caps)
        }))
        .unwrap_or(Err(Error::State));
        let approved = match admission {
            Ok(caps) => caps,
            Err(error) => {
                // A second caller may already have admitted this ticket. The
                // transactional guard refuses to retire any such attempt.
                let _ = self.discard_unsent(owner, ticket, now());
                return Err(error);
            }
        };
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut interrupted = false;
            let result = self.monitor(
                owner,
                &job,
                &key,
                (&approved, &gate),
                (&mut worker, &mut interrupted),
                &now,
            );
            if result.is_err() && !interrupted {
                let _ = worker.interrupt();
            }
            drop(worker);
            result
        }))
        .unwrap_or(Err(Error::State));
        match result {
            Ok(outcome) => self.complete(owner, ticket, outcome, now()),
            Err(error) => {
                self.complete(owner, ticket, Completion::Unknown, now())?;
                Err(error)
            }
        }
    }

    fn monitor(
        &mut self,
        owner: &Owner,
        job: &Dispatch,
        key: &str,
        (approved, gate): (&Capabilities, &impl Gate),
        (worker, interrupted): (&mut impl ManagedWorker, &mut bool),
        now: &impl Fn() -> u64,
    ) -> Result<Completion> {
        let mut stream = None;
        let mut outcome = None;
        let mut permitted = false;
        let mut closing = None;
        let mut stopping = false;
        let mut interrupt_registered = false;
        let engine = job.request.engine;
        let protocol = |_| Error::Invalid("worker protocol");
        if now() >= gate.expires_ms() || self.should_interrupt(owner, job.ticket, now())? {
            return Ok(Completion::Interrupted);
        }
        worker.start(key, &job.request)?;
        loop {
            if !stopping && outcome.is_none() && self.should_interrupt(owner, job.ticket, now())? {
                *interrupted = true;
                worker.interrupt()?;
                stopping = true;
                closing = Some(Instant::now());
            }
            if closing.is_some_and(|t| t.elapsed() >= Duration::from_secs(10)) {
                return Err(Error::State);
            }
            match worker.poll(Duration::from_millis(40))? {
                WorkerEvent::Idle => {}
                WorkerEvent::Pi { prompt } if engine == Engine::Pi && stream.is_none() => {
                    stream = Some(Stream::pi(key, &prompt, &job.request.model).map_err(protocol)?);
                    self.record_turn(owner, job.ticket, key, NativeTurn::Pi { prompt }, now())?;
                }
                WorkerEvent::Claude { session } if engine == Engine::Claude && stream.is_none() => {
                    stream =
                        Some(Stream::claude(key, &session, &job.request.model).map_err(protocol)?);
                    self.record_turn(
                        owner,
                        job.ticket,
                        key,
                        NativeTurn::Claude { session },
                        now(),
                    )?;
                }
                WorkerEvent::Codex { thread, turn }
                    if engine == Engine::Codex && stream.is_none() =>
                {
                    stream = Some(Stream::codex(key, &thread, &turn).map_err(protocol)?);
                    self.record_turn(
                        owner,
                        job.ticket,
                        key,
                        NativeTurn::Codex { thread, turn },
                        now(),
                    )?;
                }
                WorkerEvent::Forward
                    if stream.as_ref().is_some_and(Stream::ready_to_forward)
                        && !permitted
                        && !stopping
                        && outcome.is_none() =>
                {
                    // The worker may have spent many seconds setting up. Check
                    // for cancellation again before opening the external route.
                    if &worker.capabilities()? != approved {
                        return Err(Error::Unauthorized);
                    }
                    gate.validate(job, worker)?;
                    if self.should_interrupt(owner, job.ticket, now())? {
                        *interrupted = true;
                        worker.interrupt()?;
                        stopping = true;
                        closing = Some(Instant::now());
                    } else {
                        gate.release(self, owner, job, now())?;
                        // A database writer can stall a release until after
                        // expiry. Never open the route on that stale decision.
                        if now() >= gate.expires_ms().min(job.deadline_ms) {
                            return Err(Error::Unauthorized);
                        }
                        worker.permit()?;
                        permitted = true;
                    }
                }
                WorkerEvent::Interrupt(id) if outcome.is_none() => {
                    stream
                        .as_mut()
                        .ok_or(Error::State)?
                        .interrupt(id)
                        .map_err(protocol)?;
                    stopping = true;
                    *interrupted = true;
                    interrupt_registered = true;
                    closing.get_or_insert_with(Instant::now);
                }
                WorkerEvent::Frame(frame) if outcome.is_none() => {
                    if engine == Engine::Claude
                        && !permitted
                        && !stopping
                        && !matches!(frame["type"].as_str(), Some("system" | "control_response"))
                    {
                        return Err(Error::State);
                    }
                    if let Some(result) = stream
                        .as_mut()
                        .ok_or(Error::State)?
                        .accept(key, &frame)
                        .map_err(protocol)?
                    {
                        if (stopping && !interrupt_registered)
                            || (matches!(result, Completion::Success(_))
                                && (!permitted || stopping))
                        {
                            return Err(Error::State);
                        }
                        outcome = Some(result);
                        closing.get_or_insert_with(Instant::now);
                    }
                }
                WorkerEvent::Exited => {
                    let mut stream = stream.ok_or(Error::State)?;
                    return outcome
                        .or(stream.exited(key).map_err(protocol)?)
                        .ok_or(Error::State);
                }
                _ => return Err(Error::State),
            }
        }
    }
}
