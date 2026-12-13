//! Fair turns for a host's own sessions. A host registers a waiting session
//! as a paused lease that has never run (generation 0), so first starts and
//! later resumptions use the same rotation as workflows: `enqueue_resume`
//! renews the wait and `resume_session` takes the slot when it is this
//! session's turn. Nothing here starts a driver or grants a send.
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

use crate::session_capacity::{SessionLease, SessionState, SessionTicket, current};
use crate::{Engine, Error, Owner, Result, Store, store::revoked};

fn unix_ms() -> Result<u64> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| Error::Invalid("clock"))?;
    u64::try_from(now.as_millis()).map_err(|_| Error::Invalid("clock"))
}

fn check_operation(operation: &str) -> Result<()> {
    if operation.trim().is_empty()
        || operation.len() > 256
        || operation.chars().any(char::is_control)
    {
        return Err(Error::Invalid("operation id"));
    }
    Ok(())
}

impl Store {
    /// Register a session that is waiting for its first slot. Holds nothing.
    /// Repeating the call for the same waiting operation returns its ticket.
    /// An operation that already ran, or uses another engine, is refused.
    pub fn prepare_session(
        &mut self,
        owner: &Owner,
        operation: &str,
        engine: Engine,
    ) -> Result<SessionTicket> {
        check_operation(operation)?;
        let key = owner.key()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if revoked(&tx, &key)? {
            return Err(Error::Unauthorized);
        }
        let previous: Option<String> = tx
            .query_row(
                "SELECT body FROM session_leases WHERE owner=?1 AND operation=?2",
                params![key, operation],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(previous) = previous {
            let lease: SessionLease = serde_json::from_str(&previous)?;
            if lease.engine != engine {
                return Err(Error::Conflict);
            }
            if lease.state != SessionState::Paused || lease.ticket.generation != 0 {
                return Err(Error::State);
            }
            return Ok(lease.ticket);
        }
        let lease = SessionLease {
            ticket: SessionTicket {
                id: Uuid::new_v4(),
                generation: 0,
            },
            operation: operation.into(),
            engine,
            state: SessionState::Paused,
            pi_checkpoint: None,
            pi_resume_base: None,
            revoked: false,
        };
        tx.execute(
            "INSERT INTO session_leases(owner,body) VALUES(?1,?2)",
            params![key, serde_json::to_string(&lease)?],
        )?;
        tx.commit()?;
        Ok(lease.ticket)
    }

    /// Delete a lease that no longer holds a slot, with its place in the
    /// queue. A holding lease, or one with a possibly sent report, stays.
    pub fn forget_session(&mut self, owner: &Owner, ticket: SessionTicket) -> Result<()> {
        let key = owner.key()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let lease = current(&tx, &key, ticket)?;
        if !matches!(lease.state, SessionState::Paused | SessionState::Exited) {
            return Err(Error::State);
        }
        let pending: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM parent_sends WHERE session=?1 AND state='pending')",
            [serde_json::to_string(&lease.ticket)?],
            |r| r.get(0),
        )?;
        if pending {
            return Err(Error::State);
        }
        crate::fairness::forget_session(&tx, ticket.id)?;
        tx.execute(
            "DELETE FROM session_leases WHERE owner=?1 AND id=?2",
            params![key, ticket.id.to_string()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Whether a new or waiting session could take a slot now, honouring
    /// everyone queued ahead. Read only: the answer is not a reservation.
    pub fn session_can_start(
        &self,
        owner: &Owner,
        waiting: Option<SessionTicket>,
        engine: Engine,
    ) -> Result<bool> {
        self.session_can_start_at(owner, waiting, engine, unix_ms()?)
    }

    pub fn session_can_start_at(
        &self,
        owner: &Owner,
        waiting: Option<SessionTicket>,
        engine: Engine,
        now: u64,
    ) -> Result<bool> {
        let key = owner.key()?;
        let tx = self.db.unchecked_transaction()?;
        if revoked(&tx, &key)? {
            return Ok(false);
        }
        if let Some(ticket) = waiting {
            current(&tx, &key, ticket)?;
        }
        let ready = crate::fairness::turn_now(&tx, waiting, engine, now)?;
        tx.commit()?;
        Ok(ready)
    }

    /// Every lease whose owner has this stage, for a host reconciling its
    /// own sessions after a restart. Rows never convert to permits.
    pub fn stage_leases(&self, stage: &str) -> Result<Vec<(Owner, SessionLease)>> {
        let mut stmt = self.db.prepare(
            "SELECT owner, body FROM session_leases
             WHERE json_extract(owner,'$.stage')=?1 ORDER BY rowid",
        )?;
        let rows = stmt.query_map([stage], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        rows.map(|row| {
            let (owner, body) = row?;
            let owner: Owner = serde_json::from_str(&owner)?;
            let mut lease: SessionLease = serde_json::from_str(&body)?;
            lease.revoked = revoked(&self.db, &owner.key()?)?;
            Ok((owner, lease))
        })
        .collect()
    }
}
