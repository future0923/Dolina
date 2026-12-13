//! Capacity for ordinary host sessions, shared with managed attempts. The
//! host owns the actual driver and must attest each pause and exit. There is
//! no expiry of live slots, and reopening the database never grants a send.
use crate::{Engine, Error, Owner, Result, Store, fairness::surplus, store::revoked};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

fn unix_ms() -> Result<u64> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| Error::Invalid("clock"))?;
    u64::try_from(now.as_millis()).map_err(|_| Error::Invalid("clock"))
}

pub(crate) fn init(db: &Connection, version: u32) -> Result<()> {
    // SQLite cannot extend a CHECK constraint in place. Rebuild in the
    // opening writer transaction, preserving referenced ids and generations.
    let upgrade = (2..=5).contains(&version);
    if upgrade {
        db.execute_batch(
            "PRAGMA defer_foreign_keys=ON;
             CREATE TEMP TABLE old_leases AS SELECT owner,body FROM session_leases ORDER BY rowid;
             DROP TABLE session_leases;",
        )?;
    }
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS session_leases(
            owner TEXT NOT NULL,
            body TEXT NOT NULL,
            id TEXT GENERATED ALWAYS AS (json_extract(body,'$.ticket.id')) STORED NOT NULL UNIQUE,
            operation TEXT GENERATED ALWAYS AS (json_extract(body,'$.operation')) STORED NOT NULL,
            engine TEXT GENERATED ALWAYS AS (json_extract(body,'$.engine')) STORED NOT NULL
                CHECK(engine IN ('pi','codex','claude')),
            holding INTEGER GENERATED ALWAYS AS (
                json_extract(body,'$.state') NOT IN ('paused','exited')
            ) STORED NOT NULL,
            UNIQUE(owner,operation)
         );
         CREATE INDEX IF NOT EXISTS session_holders ON session_leases(engine) WHERE holding=1;",
    )?;
    if upgrade {
        db.execute_batch(
            "INSERT INTO session_leases(owner,body) SELECT owner,body FROM old_leases;
            DROP TABLE old_leases;",
        )?;
        if db.prepare("PRAGMA foreign_key_check")?.exists([])? {
            return Err(Error::Invalid("session lease migration"));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Reserved,
    Running,
    Pausing,
    Paused,
    Stopping,
    Uncertain,
    Exited,
}

/// A stable host session operation has a fresh generation on each resume.
/// It is a correlation key, never permission to start another engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTicket {
    pub id: Uuid,
    pub generation: u64,
}

/// Only the caller that acquired a slot receives this non-clonable proof.
/// Keep its ticket for later driver events, including reconciliation.
#[must_use]
pub struct SessionPermit(SessionTicket);

impl SessionPermit {
    pub fn ticket(&self) -> SessionTicket {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionLease {
    pub ticket: SessionTicket,
    pub operation: String,
    pub engine: Engine,
    pub state: SessionState,
    /// A Pi checkpoint binds this generation to one private native history.
    /// Keep the actual provider reference in the host's session store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pi_checkpoint: Option<[u8; 32]>,
    /// Immutable base for the first report appended by a resumed Pi process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pi_resume_base: Option<[u8; 32]>,
    /// Derived from the parent turn, even if no other events have arrived.
    #[serde(skip)]
    pub revoked: bool,
}

/// Trusted host observations for the exact driver generation. Only a
/// confirmed safe pause or exit returns capacity. An approval wait, stop
/// request, disconnect, elapsed timeout or client cancellation cannot do so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    PauseRequested,
    PauseConfirmed,
    StopRequested,
    Uncertain,
    /// Confirmed exit, including a reservation known never to have started.
    Exited,
}

pub(crate) fn current(db: &Connection, owner: &str, ticket: SessionTicket) -> Result<SessionLease> {
    let body: String = db
        .query_row(
            "SELECT body FROM session_leases WHERE owner=?1 AND id=?2",
            params![owner, ticket.id.to_string()],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    let lease: SessionLease = serde_json::from_str(&body)?;
    if lease.ticket != ticket {
        return Err(Error::Stale);
    }
    Ok(lease)
}

/// Load, change and save one lease inside the caller's write transaction.
pub(crate) fn change_in(
    db: &Connection,
    owner: &str,
    ticket: SessionTicket,
    change: impl FnOnce(&Connection, &mut SessionLease) -> Result<()>,
) -> Result<SessionTicket> {
    let mut lease = current(db, owner, ticket)?;
    lease.revoked = revoked(db, owner)?;
    change(db, &mut lease)?;
    db.execute(
        "UPDATE session_leases SET body=?1 WHERE owner=?2 AND id=?3",
        params![serde_json::to_string(&lease)?, owner, ticket.id.to_string()],
    )?;
    Ok(lease.ticket)
}

/// The next state for a trusted driver observation. Only a confirmed pause
/// or exit stops holding capacity.
pub(crate) fn observe(
    db: &Connection,
    lease: &mut SessionLease,
    ticket: SessionTicket,
    event: SessionEvent,
) -> Result<()> {
    use SessionState::*;
    if event == SessionEvent::Exited {
        crate::fairness::cancel_resume(db, ticket)?;
    }
    lease.state = match (lease.state, event) {
        (Running | Pausing, SessionEvent::PauseRequested) if !lease.revoked => Pausing,
        (Pausing | Paused, SessionEvent::PauseConfirmed) => Paused,
        (Reserved | Running | Pausing | Stopping, SessionEvent::StopRequested) => Stopping,
        (Reserved | Running | Pausing | Stopping | Uncertain, SessionEvent::Uncertain) => Uncertain,
        (_, SessionEvent::Exited) => Exited,
        _ => return Err(Error::State),
    };
    Ok(())
}

// A pending send must be reconciled before either waiting for a new
// generation or reserving one. Enqueue never bypasses Pi history checks.
fn resumable(db: &Connection, lease: &SessionLease) -> Result<()> {
    if lease.revoked {
        return Err(Error::Unauthorized);
    }
    if lease.state != SessionState::Paused
        || db.query_row(
            "SELECT EXISTS(SELECT 1 FROM parent_sends WHERE session=?1 AND state='pending')",
            [serde_json::to_string(&lease.ticket)?],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Err(Error::State);
    }
    Ok(())
}

impl Store {
    /// The operation is a stable opaque host ID scoped to the trusted parent
    /// turn. Same-intent replay returns None, even after confirmed exit.
    /// Capacity errors neither enqueue nor persist a partial reservation.
    pub fn reserve_session(
        &mut self,
        owner: &Owner,
        operation: &str,
        engine: Engine,
    ) -> Result<Option<SessionPermit>> {
        self.reserve_session_at(owner, operation, engine, unix_ms()?)
    }

    /// Use the same host clock as the scheduler, including for deterministic tests.
    pub fn reserve_session_at(
        &mut self,
        owner: &Owner,
        operation: &str,
        engine: Engine,
        now: u64,
    ) -> Result<Option<SessionPermit>> {
        if operation.trim().is_empty()
            || operation.len() > 256
            || operation.chars().any(char::is_control)
        {
            return Err(Error::Invalid("operation id"));
        }
        let owner = owner.key()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if revoked(&tx, &owner)? {
            return Err(Error::Unauthorized);
        }
        let previous: Option<String> = tx
            .query_row(
                "SELECT body FROM session_leases WHERE owner=?1 AND operation=?2",
                params![owner, operation],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(previous) = previous {
            if serde_json::from_str::<SessionLease>(&previous)?.engine != engine {
                return Err(Error::Conflict);
            }
            return Ok(None);
        }
        if !surplus(&tx, now)?.take(engine) {
            return Err(Error::Capacity);
        }
        let ticket = SessionTicket {
            id: Uuid::new_v4(),
            generation: 1,
        };
        let lease = SessionLease {
            ticket,
            operation: operation.into(),
            engine,
            state: SessionState::Reserved,
            pi_checkpoint: None,
            pi_resume_base: None,
            revoked: false,
        };
        tx.execute(
            "INSERT INTO session_leases(owner,body) VALUES(?1,?2)",
            params![owner, serde_json::to_string(&lease)?],
        )?;
        tx.commit()?;
        Ok(Some(SessionPermit(ticket)))
    }

    // Check owner, generation and phase and persist the next state in one
    // write transaction. This closure is internal and never runs driver I/O.
    fn change_session(
        &mut self,
        owner: &Owner,
        ticket: SessionTicket,
        change: impl FnOnce(&Connection, &mut SessionLease) -> Result<()>,
    ) -> Result<SessionTicket> {
        let owner = owner.key()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let next = change_in(&tx, &owner, ticket, change)?;
        tx.commit()?;
        Ok(next)
    }

    /// Commit immediately before starting or resuming an ordinary driver.
    /// The host still has to check the driver's authorization separately.
    pub fn admit_session(&mut self, owner: &Owner, permit: SessionPermit) -> Result<()> {
        self.change_session(owner, permit.0, |_, lease| {
            if lease.revoked {
                return Err(Error::Unauthorized);
            }
            if lease.state != SessionState::Reserved {
                return Err(Error::State);
            }
            lease.state = SessionState::Running;
            Ok(())
        })?;
        Ok(())
    }

    /// A paused parent awaiting a slot can compete in the same rotation
    /// as workflows. Registration never increments the session generation.
    pub fn enqueue_resume(&mut self, owner: &Owner, ticket: SessionTicket, now: u64) -> Result<()> {
        let key = owner.key()?;
        self.change_session(owner, ticket, |db, lease| {
            resumable(db, lease)?;
            crate::fairness::wait_for_resume(db, &key, lease, now)
        })?;
        Ok(())
    }

    /// Drop only the scheduling intent, retaining the paused session.
    pub fn withdraw_resume(&mut self, owner: &Owner, ticket: SessionTicket) -> Result<()> {
        self.change_session(owner, ticket, |db, _| {
            crate::fairness::cancel_resume(db, ticket)
        })?;
        Ok(())
    }

    /// A paused parent can re-acquire a slot after its children finish.
    /// Retry explicitly on capacity conflict. Old callbacks cannot release
    /// the newly reserved generation, even before admission.
    pub fn resume_session(
        &mut self,
        owner: &Owner,
        ticket: SessionTicket,
    ) -> Result<SessionPermit> {
        self.resume_session_at(owner, ticket, unix_ms()?)
    }

    pub fn resume_session_at(
        &mut self,
        owner: &Owner,
        ticket: SessionTicket,
        now: u64,
    ) -> Result<SessionPermit> {
        self.resume_checked(owner, ticket, None, now)
    }

    fn resume_checked(
        &mut self,
        owner: &Owner,
        ticket: SessionTicket,
        checkpoint: Option<[u8; 32]>,
        now: u64,
    ) -> Result<SessionPermit> {
        let next = self.change_session(owner, ticket, |db, lease| {
            resumable(db, lease)?;
            if lease.pi_checkpoint != checkpoint {
                return Err(Error::Unauthorized);
            }
            crate::fairness::take_resume(db, lease, now)?;
            lease.ticket.generation = ticket.generation.checked_add(1).ok_or(Error::State)?;
            lease.state = SessionState::Reserved;
            lease.pi_resume_base = checkpoint;
            lease.pi_checkpoint = None;
            Ok(())
        })?;
        Ok(SessionPermit(next))
    }

    pub fn observe_session(
        &mut self,
        owner: &Owner,
        ticket: SessionTicket,
        event: SessionEvent,
    ) -> Result<()> {
        self.change_session(owner, ticket, |db, lease| observe(db, lease, ticket, event))?;
        Ok(())
    }

    /// Read-only host recovery inventory. A revoked owner can still locate
    /// the driver to stop. Returned rows can never be converted to permits.
    pub fn session_leases(&self, owner: &Owner) -> Result<Vec<SessionLease>> {
        let owner = owner.key()?;
        let mut stmt = self.db.prepare(
            "SELECT body, EXISTS(SELECT 1 FROM revoked_turns WHERE owner=?1)
             FROM session_leases WHERE owner=?1 ORDER BY rowid",
        )?;
        stmt.query_map([owner], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?))
        })?
        .map(|row| {
            let (body, revoked) = row?;
            let mut lease: SessionLease = serde_json::from_str(&body)?;
            lease.revoked = revoked;
            Ok(lease)
        })
        .collect()
    }

    /// Poll the exact admitted driver. True or an error forbids further
    /// work. While pausing, finish the handshake without starting new work.
    pub fn session_should_stop(&self, owner: &Owner, ticket: SessionTicket) -> Result<bool> {
        let owner = owner.key()?;
        let tx = self.db.unchecked_transaction()?;
        let lease = current(&tx, &owner, ticket)?;
        let stop = revoked(&tx, &owner)? || lease.state != SessionState::Running;
        tx.commit()?;
        Ok(stop)
    }
}

#[cfg(all(feature = "driver-session", target_os = "macos"))]
impl Store {
    // Filter stale, revoked and cross-owner calls before reading any history.
    // The transition transaction then checks the lease and revocation again.
    fn check_pi_lease(
        &self,
        owner: &Owner,
        ticket: SessionTicket,
        expected: SessionState,
    ) -> Result<()> {
        let key = owner.key()?;
        let lease = current(&self.db, &key, ticket)?;
        if revoked(&self.db, &key)? {
            return Err(Error::Unauthorized);
        }
        if lease.engine != Engine::Pi || lease.state != expected {
            return Err(Error::State);
        }
        Ok(())
    }

    /// After a settled, drained turn and a durable native reference, present
    /// the final event from the original process receiver. A synthetic release
    /// or uncertain exit cannot yield capacity. Keep the session root private.
    pub fn confirm_pi_pause(
        &mut self,
        owner: &Owner,
        ticket: SessionTicket,
        exit: &agent_core::Output,
        reference: &agent_core::NativeResume,
        sessions: &std::path::Path,
    ) -> Result<()> {
        if !matches!(exit, agent_core::Output::Exit(Some(0))) {
            return Err(Error::State);
        }
        self.check_pi_lease(owner, ticket, SessionState::Pausing)?;
        let checkpoint = crate::pi_checkpoint::fingerprint(reference, sessions)?;
        self.change_session(owner, ticket, |_, lease| {
            if lease.revoked {
                return Err(Error::Unauthorized);
            }
            if lease.engine != Engine::Pi || lease.state != SessionState::Pausing {
                return Err(Error::State);
            }
            lease.pi_checkpoint = Some(checkpoint);
            lease.state = SessionState::Paused;
            Ok(())
        })?;
        Ok(())
    }

    /// The host supplies its own private session directory and reference.
    /// Verify the complete history before entering the capacity transaction.
    pub fn resume_pi_session(
        &mut self,
        owner: &Owner,
        ticket: SessionTicket,
        reference: &agent_core::NativeResume,
        sessions: &std::path::Path,
    ) -> Result<SessionPermit> {
        self.check_pi_lease(owner, ticket, SessionState::Paused)?;
        let checkpoint = crate::pi_checkpoint::fingerprint(reference, sessions)?;
        self.resume_checked(owner, ticket, Some(checkpoint), unix_ms()?)
    }
}
