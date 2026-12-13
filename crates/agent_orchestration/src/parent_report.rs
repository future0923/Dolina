//! Durable handoff from a settled inbox to one admitted parent generation.
//! The host owns the transport. A pending row means "possibly sent", never
//! permission to send again. Store only a receipt, not another plaintext copy.

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    Context, Delivery, Error, Outcome, Owner, Result, SessionState, SessionTicket, State, Store,
    attention::advance_cursor,
    session_capacity::current,
    store::{load, revoked},
};

pub(crate) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS parent_sends(
            id TEXT PRIMARY KEY NOT NULL,
            run TEXT NOT NULL, version INTEGER NOT NULL,
            session TEXT NOT NULL, digest BLOB NOT NULL, pi_base TEXT,
            state TEXT NOT NULL CHECK(state IN ('pending','received','unsent')),
            FOREIGN KEY(run,version) REFERENCES inbox(run,version)
        );
        CREATE UNIQUE INDEX IF NOT EXISTS parent_delivery ON parent_sends(run,version)
            WHERE state!='unsent';
        CREATE UNIQUE INDEX IF NOT EXISTS pending_parent ON parent_sends(session)
            WHERE state='pending';",
    )?;
    Ok(())
}

/// Host-selected subset of successful results. Each output authorizes the
/// full corresponding body. No omitted fields are inferred from the plan.
#[derive(Clone)]
pub struct ParentPlan {
    pub run: Uuid,
    pub version: u32,
    pub session: SessionTicket,
    pub outputs: BTreeSet<String>,
    /// Limit the complete encoded JSON, not just the unescaped result text.
    pub budget_bytes: usize,
}

/// Ephemeral preview. Do not log the payload or use it as a launch permit.
pub struct ParentReport {
    plan: ParentPlan,
    id: Uuid,
    text: String,
}

impl ParentReport {
    pub fn id(&self) -> Uuid {
        self.id
    }
    /// Treat child responses as untrusted data. Only transmit these exact
    /// bytes to the authorized parent after send_parent_report succeeds.
    pub fn text(&self) -> &str {
        &self.text
    }
}

#[derive(Serialize)]
struct Member<'a> {
    task: &'a str,
    agent: &'a str,
    revision: u32,
    engine: crate::Engine,
    attempt: Uuid,
    output: &'a str,
}

#[derive(Serialize)]
struct Envelope<'a> {
    kind: &'static str,
    id: Uuid,
    run: Uuid,
    version: u32,
    entries: Vec<Member<'a>>,
}

fn encode(
    db: &Connection,
    owner: &Owner,
    plan: &ParentPlan,
    ctx: &Context,
    id: Uuid,
) -> Result<String> {
    let key = owner.key()?;
    if revoked(db, &key)? {
        return Err(Error::Unauthorized);
    }
    let lease = current(db, &key, plan.session)?;
    if lease.state != SessionState::Running {
        return Err(Error::State);
    }
    let run = load(db, owner, plan.run)?;
    let s = &run.status;
    if plan.version == 0
        || s.version != plan.version
        || s.stopped.is_some()
        || !matches!(s.outcome, Some(Outcome::Succeeded | Outcome::Partial))
    {
        return Err(Error::Stale);
    }
    if plan.outputs.is_empty() || plan.outputs.len() > s.tasks.len() {
        return Err(Error::Unauthorized);
    }
    let (body, winner): (String, Option<String>) = db
        .query_row(
            "SELECT i.body, c.attempt FROM inbox i
        LEFT JOIN choices c ON c.run=i.run AND c.version=i.version
        LEFT JOIN inbox_cursor k ON k.run=i.run
        WHERE i.run=?1 AND i.version=?2 AND COALESCE(k.version,0)+1=i.version
          AND NOT EXISTS(SELECT 1 FROM parent_sends p
            WHERE p.run=i.run AND p.version=i.version AND p.state!='unsent')",
            params![plan.run.to_string(), plan.version],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or(Error::State)?;
    if run.comparison && winner.is_none() {
        return Err(Error::State);
    }
    let msg: Delivery = serde_json::from_str(&body)?;
    if msg.run != plan.run
        || msg.version != plan.version
        || Some(msg.outcome) != s.outcome
        || msg.entries.len() != s.tasks.len()
    {
        return Err(Error::Stale);
    }
    let mut entries = Vec::new();
    for (i, (task, entry)) in s.tasks.iter().zip(&msg.entries).enumerate() {
        if !plan.outputs.contains(&task.id) {
            continue;
        }
        let a = task.current().ok_or(Error::Stale)?;
        let attempt = a.ticket.attempt();
        if task.blocked.is_some()
            || task.state != State::Succeeded
            || a.state != State::Succeeded
            || a.stop.is_some()
            || a.ticket.run() != plan.run
            || entry.attempt != Some(attempt)
            || entry.task != task.id
            || entry.state != State::Succeeded
            || entry.output != a.output
            || winner.as_ref().is_some_and(|w| w != &attempt.to_string())
        {
            return Err(Error::Unauthorized);
        }
        run.recheck(ctx, i)?;
        #[cfg(unix)]
        match crate::project::receipt(db, a.ticket) {
            Ok((e, _, Some(_))) => crate::authority::check(
                db,
                owner,
                &e.approval.actor,
                e.approval.id,
                &e.message(owner, a.ticket)?,
            )?,
            Ok(_) => return Err(Error::Unauthorized),
            Err(Error::NotFound) => {}
            Err(err) => return Err(err),
        }
        entries.push(Member {
            task: &task.id,
            agent: &task.agent,
            revision: task.revision,
            engine: task.engine,
            attempt,
            output: entry.output.as_deref().ok_or(Error::Stale)?,
        });
    }
    if entries.len() != plan.outputs.len() {
        return Err(Error::Unauthorized);
    }
    let text = serde_json::to_string(&Envelope {
        kind: "peregrine/parent-report/v1",
        id,
        run: s.run,
        version: s.version,
        entries,
    })?;
    if text.len() > plan.budget_bytes {
        return Err(Error::Invalid("parent report budget"));
    }
    Ok(text)
}

/// Recovery inventory. The body and the native conversation remain in their
/// respective stores. Only the host can attest that an external send occurred.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParentReceipt {
    pub id: Uuid,
    pub run: Uuid,
    pub version: u32,
    pub session: SessionTicket,
    pub digest: [u8; 32],
    pub state: ParentReceiptState,
    pi_base: Option<PiBase>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParentReceiptState {
    Pending,
    Received,
    Unsent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
struct PiBase {
    digest: [u8; 32],
    bytes: u64,
}

fn receipt(db: &Connection, owner: &Owner, id: Uuid) -> Result<ParentReceipt> {
    let (run, version, session, digest, state, base) = db
        .query_row(
            "SELECT s.run,s.version,s.session,s.digest,s.state,s.pi_base FROM parent_sends s
         JOIN runs r ON r.run=s.run WHERE s.id=?1 AND r.owner=?2",
            params![id.to_string(), owner.key()?],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get(1)?,
                    r.get::<_, String>(2)?,
                    r.get(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            },
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    let state = match state.as_str() {
        "pending" => ParentReceiptState::Pending,
        "received" => ParentReceiptState::Received,
        "unsent" => ParentReceiptState::Unsent,
        _ => return Err(Error::Stale),
    };
    Ok(ParentReceipt {
        id,
        run: Uuid::parse_str(&run).map_err(|_| Error::Stale)?,
        version,
        session: serde_json::from_str(&session)?,
        digest,
        state,
        pi_base: base.map(|b| serde_json::from_str(&b)).transpose()?,
    })
}

impl Store {
    /// Preview only. Multiple windows may prepare competing reports.
    pub fn prepare_parent_report(
        &self,
        owner: &Owner,
        plan: &ParentPlan,
        ctx: &Context,
    ) -> Result<ParentReport> {
        let tx = self.db.unchecked_transaction()?;
        let id = Uuid::new_v4();
        let text = encode(&tx, owner, plan, ctx, id)?;
        tx.commit()?;
        Ok(ParentReport {
            plan: plan.clone(),
            id,
            text,
        })
    }

    /// Atomically claim one transmission immediately before writing the exact
    /// preview to the authenticated session. Only Ok(()) permits one send.
    /// Failure after this point requires evidence from the original driver.
    pub fn send_parent_report(
        &mut self,
        owner: &Owner,
        report: &ParentReport,
        ctx: &Context,
    ) -> Result<()> {
        self.claim_transmission(owner, report, ctx, None)
    }

    fn claim_transmission(
        &mut self,
        owner: &Owner,
        report: &ParentReport,
        ctx: &Context,
        base: Option<PiBase>,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let plan = &report.plan;
        if current(&tx, &owner.key()?, plan.session)?.pi_resume_base != base.map(|b| b.digest) {
            return Err(Error::Unauthorized);
        }
        let text = encode(&tx, owner, plan, ctx, report.id)?;
        if text != report.text {
            return Err(Error::Stale);
        }
        let digest: [u8; 32] = Sha256::digest(&text).into();
        if tx.execute(
            "INSERT OR IGNORE INTO parent_sends(id,run,version,session,digest,state,pi_base)
              VALUES(?1,?2,?3,?4,?5,'pending',?6)",
            params![
                report.id.to_string(),
                plan.run.to_string(),
                plan.version,
                serde_json::to_string(&plan.session)?,
                digest,
                base.map(|b| serde_json::to_string(&b)).transpose()?
            ],
        )? != 1
        {
            return Err(Error::Conflict);
        }
        tx.commit()?;
        Ok(())
    }

    /// Metadata only. Recovery never obtains authority to send.
    pub fn parent_receipt(&self, owner: &Owner, id: Uuid) -> Result<ParentReceipt> {
        receipt(&self.db, owner, id)
    }

    /// Commit receipt and advance the in-order inbox cursor together. Pass the
    /// actual user turn observed in the original session, never model output.
    /// The session may already have exited. Replaying valid evidence is a no-op.
    pub fn confirm_parent_report(
        &mut self,
        owner: &Owner,
        id: Uuid,
        session: SessionTicket,
        observed: &str,
    ) -> Result<bool> {
        self.confirm_transmission(owner, id, session, observed, None)
    }

    fn confirm_transmission(
        &mut self,
        owner: &Owner,
        id: Uuid,
        session: SessionTicket,
        observed: &str,
        base: Option<PiBase>,
    ) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let proof = receipt(&tx, owner, id)?;
        let digest: [u8; 32] = Sha256::digest(observed).into();
        if proof.pi_base != base
            || proof.session != session
            || digest != proof.digest
            || revoked(&tx, &owner.key()?)?
        {
            return Err(Error::Unauthorized);
        }
        match proof.state {
            ParentReceiptState::Received => return Ok(false),
            ParentReceiptState::Unsent => return Err(Error::State),
            ParentReceiptState::Pending => {}
        }
        if tx.execute(
            "UPDATE parent_sends SET state='received' WHERE id=?1 AND state='pending'",
            [id.to_string()],
        )? != 1
            || !advance_cursor(&tx, owner, proof.run, proof.version)?
        {
            return Err(Error::Stale);
        }
        tx.commit()?;
        Ok(true)
    }

    /// Only after the host proves the prompt was never transmitted and the
    /// original process exited. Missing logs or an ambiguous exit do not qualify.
    /// Retain the old ID permanently, forcing any retry to obtain fresh authority.
    pub fn discard_unsent_report(
        &mut self,
        owner: &Owner,
        id: Uuid,
        session: SessionTicket,
    ) -> Result<()> {
        self.discard_transmission(owner, id, session, None)
    }

    fn discard_transmission(
        &mut self,
        owner: &Owner,
        id: Uuid,
        session: SessionTicket,
        base: Option<PiBase>,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let proof = receipt(&tx, owner, id)?;
        let key = owner.key()?;
        if proof.session != session || proof.pi_base != base || revoked(&tx, &key)? {
            return Err(Error::Unauthorized);
        }
        if proof.state != ParentReceiptState::Pending
            || current(&tx, &key, session)?.state != SessionState::Exited
        {
            return Err(Error::State);
        }
        if tx.execute(
            "UPDATE parent_sends SET state='unsent' WHERE id=?1 AND state='pending'",
            [id.to_string()],
        )? != 1
        {
            return Err(Error::Stale);
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(all(feature = "driver-session", target_os = "macos"))]
impl Store {
    /// For a parent resumed from confirm_pi_pause. Invoke after restoring
    /// the exact native session, immediately before the first prompt. The
    /// host must keep exclusive ownership of the private sessions directory.
    pub fn send_pi_parent_report(
        &mut self,
        owner: &Owner,
        report: &ParentReport,
        ctx: &Context,
        reference: &agent_core::NativeResume,
        sessions: &std::path::Path,
    ) -> Result<()> {
        let key = owner.key()?;
        let lease = current(&self.db, &key, report.plan.session)?;
        if revoked(&self.db, &key)?
            || lease.pi_resume_base.is_none()
            || lease.state != SessionState::Running
        {
            return Err(Error::Unauthorized);
        }
        let (digest, bytes) = crate::pi_checkpoint::fingerprint_with_length(reference, sessions)?;
        self.claim_transmission(owner, report, ctx, Some(PiBase { digest, bytes }))
    }

    /// Requires independent proof from the original transport that nothing
    /// was sent. An unchanged native history alone is not such proof.
    pub fn discard_unsent_pi_report(
        &mut self,
        owner: &Owner,
        id: Uuid,
        session: SessionTicket,
        reference: &agent_core::NativeResume,
        sessions: &std::path::Path,
    ) -> Result<()> {
        let proof = receipt(&self.db, owner, id)?;
        let base = proof.pi_base.ok_or(Error::Unauthorized)?;
        if proof.session != session
            || revoked(&self.db, &owner.key()?)?
            || crate::pi_checkpoint::fingerprint(reference, sessions)? != base.digest
        {
            return Err(Error::Unauthorized);
        }
        self.discard_transmission(owner, id, session, Some(base))
    }

    /// Recover without a new model request. Require the original native file,
    /// its unchanged prefix and the exact new user message on its active branch.
    pub fn confirm_pi_parent_report(
        &mut self,
        owner: &Owner,
        id: Uuid,
        reference: &agent_core::NativeResume,
        sessions: &std::path::Path,
    ) -> Result<bool> {
        let proof = receipt(&self.db, owner, id)?;
        let base = proof.pi_base.ok_or(Error::Unauthorized)?;
        if revoked(&self.db, &owner.key()?)? {
            return Err(Error::Unauthorized);
        }
        match proof.state {
            ParentReceiptState::Received => return Ok(false),
            ParentReceiptState::Unsent => return Err(Error::State),
            ParentReceiptState::Pending => {}
        }
        let text =
            crate::pi_checkpoint::receipt_text(reference, sessions, base.digest, base.bytes)?;
        self.confirm_transmission(owner, id, proof.session, &text, Some(base))
    }
}
