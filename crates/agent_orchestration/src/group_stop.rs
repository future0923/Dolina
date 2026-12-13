//! Durable, scoped group cancellation. Stop intent and the exact tickets to
//! reconcile are read from one snapshot. No driver I/O runs in a transaction.
use std::{
    io,
    process::{Child, ExitStatus},
    time::{Duration, Instant},
};
use uuid::Uuid;

use crate::{Completion, Engine, Error, Owner, Result, Snapshot, State, StopReason, Store, Ticket};

/// Only correlation data needed for interrupt/reconciliation. Never include
/// native handles, model output, approval material, or process IDs here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopTarget {
    pub ticket: Ticket,
    pub task: String,
    pub engine: Engine,
    pub state: State,
    /// False does not prove that an attempt was never sent. Only the owning
    /// dispatcher can make that attestation through Store::discard_unsent.
    pub bound: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupStop {
    pub run: Uuid,
    pub reason: StopReason,
    /// Still occupying slots, in definition order. Re-reading does not
    /// authorize starting, replaying or killing an external process.
    pub pending: Vec<StopTarget>,
}

impl GroupStop {
    pub fn is_drained(&self) -> bool {
        self.pending.is_empty()
    }

    fn from_snapshot(snapshot: &Snapshot) -> Result<Self> {
        let reason = snapshot.stopped.ok_or(Error::State)?;
        let mut pending = vec![];
        for task in &snapshot.tasks {
            if task.state.terminal() {
                continue;
            }
            let attempt = task.current().ok_or(Error::Invalid("stop attempt"))?;
            if !matches!(task.state, State::Stopping | State::Uncertain)
                || attempt.state != task.state
                || attempt.ticket.run() != snapshot.run
                || attempt.stop.is_none()
            {
                return Err(Error::Invalid("stop target"));
            }
            pending.push(StopTarget {
                ticket: attempt.ticket,
                task: task.id.clone(),
                engine: task.engine,
                state: task.state,
                bound: attempt.native.is_some(),
            });
        }
        Ok(Self {
            run: snapshot.run,
            reason,
            pending,
        })
    }
}

/// Trusted host observations about a previously bound attempt. An accepted
/// interrupt, closed pipe, timeout, or disappeared local PID is insufficient
/// evidence to release a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopObservation {
    /// The adapter refused an interrupt, or the transport failed while stopping.
    Unconfirmed,
    /// All owned workers have exited and the host has reconciled any remote
    /// turn and side effects for this exact native connection and ticket.
    ExitConfirmed,
}

impl Store {
    /// Freeze this run, cancel queued and waiting work, and return outstanding
    /// occupants atomically. Repeated calls preserve a stronger revocation.
    /// Deadlines are driven by tick, not by a user-supplied timeout intent.
    pub fn stop_group(
        &mut self,
        owner: &Owner,
        id: Uuid,
        reason: StopReason,
        now: u64,
    ) -> Result<GroupStop> {
        if reason == StopReason::Timeout {
            return Err(Error::Invalid("stop reason"));
        }
        self.update(owner, id, now, |_, run| {
            if run.status.stopped != Some(StopReason::Revoked) {
                run.cancel(None, reason)?;
            }
            GroupStop::from_snapshot(&run.status)
        })
    }

    /// Read-only recovery, including after turn revocation. None means that
    /// no whole-group stop has been recorded for this run.
    pub fn group_stop_status(&self, owner: &Owner, id: Uuid) -> Result<Option<GroupStop>> {
        let status = self.snapshot(owner, id)?;
        status
            .stopped
            .map(|_| GroupStop::from_snapshot(&status))
            .transpose()
    }

    /// Correlate an observation with the current, bound attempt of a stopped
    /// group. The native key comes from the host's private connection log.
    /// Lost or unbound attempts without such evidence must stay for explicit
    /// reconciliation. No terminal result text is accepted on this path.
    pub fn observe_group_stop(
        &mut self,
        owner: &Owner,
        ticket: Ticket,
        native: &str,
        observation: StopObservation,
        now: u64,
    ) -> Result<GroupStop> {
        self.update(owner, ticket.run(), now, |_, run| {
            if run.status.stopped.is_none() {
                return Err(Error::State);
            }
            let attempt = run
                .active()
                .filter_map(|t| t.current())
                .find(|a| a.ticket == ticket)
                .ok_or(Error::Stale)?;
            if attempt.stop.is_none() || attempt.native.as_deref() != Some(native) {
                return Err(Error::Unauthorized);
            }
            let completion = match observation {
                StopObservation::Unconfirmed => Completion::Unknown,
                StopObservation::ExitConfirmed => Completion::Interrupted,
            };
            run.complete(ticket, completion)?;
            GroupStop::from_snapshot(&run.status)
        })
    }
}

/// The local process has been reaped. No statement is made about its
/// descendants, an upstream provider, or the disposition of the database slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReapedChild {
    pub status: ExitStatus,
    pub force_requested: bool,
}

fn wait_for_child(child: &mut Child, limit: Duration) -> io::Result<Option<ExitStatus>> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        let left = limit.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Ok(None);
        }
        std::thread::sleep(left.min(Duration::from_millis(10)));
    }
}

/// After requesting a graceful stop, wait up to `grace` for a dedicated
/// worker owned by this host. Only the supplied live Child handle can be
/// escalated. Never recover a worker from a persisted PID. Drain its pipes
/// separately and call this outside any database transaction.
///
/// An error, including a timeout after kill, means the owner must retain the
/// handle and continue reconciliation. Even a successful return is local
/// evidence only. Host policy must separately handle any other processes,
/// remote turn or side effects before attesting StopObservation::ExitConfirmed.
pub fn reap_owned_child(
    child: &mut Child,
    grace: Duration,
    after_kill: Duration,
) -> io::Result<ReapedChild> {
    if let Some(status) = wait_for_child(child, grace)? {
        return Ok(ReapedChild {
            status,
            force_requested: false,
        });
    }
    // Natural exit can race escalation. Only a successful wait proves exit.
    let status = match child.kill() {
        Ok(()) => wait_for_child(child, after_kill)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "worker exit unconfirmed"))?,
        Err(e) => child.try_wait()?.ok_or(e)?,
    };
    Ok(ReapedChild {
        status,
        force_requested: true,
    })
}
