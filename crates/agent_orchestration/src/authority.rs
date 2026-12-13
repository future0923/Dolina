//! Verification only. The trusted host enrolls a project approver out of
//! band. Private keys and user authentication do not belong to the queue.
use std::collections::{BTreeMap, BTreeSet};

use ring::signature::{ED25519, UnparsedPublicKey};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    Error, Owner, Result, State, StopReason, Store, Ticket,
    project::identifier,
    store::{load, persist},
};

// Reserve these identities on every platform, including when reopening
// a macOS project on another Unix host.
const LOCAL_PREFIX: &str = "macos-uid:";

pub(crate) fn local_actor(uid: u32, public: &[u8; 32]) -> String {
    format!(
        "{LOCAL_PREFIX}{uid}:ed25519-sha256:{:x}",
        Sha256::digest(public)
    )
}

pub(crate) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS project_approvers(
            project TEXT NOT NULL, actor TEXT NOT NULL, public_key BLOB NOT NULL,
            retired INTEGER, PRIMARY KEY(project,actor), UNIQUE(project,public_key)
         );
         CREATE TABLE IF NOT EXISTS signed_approvals(
            approval TEXT PRIMARY KEY, project TEXT NOT NULL, actor TEXT NOT NULL,
            owner TEXT NOT NULL, digest BLOB NOT NULL, signature BLOB NOT NULL,
            FOREIGN KEY(project,actor) REFERENCES project_approvers(project,actor)
         );
         CREATE INDEX IF NOT EXISTS approvals_by_actor ON signed_approvals(project,actor);",
    )?;
    Ok(())
}

fn strict(db: &Connection, project: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM project_approvers WHERE project=?1)",
        [project],
        |r| r.get(0),
    )?)
}

fn key(db: &Connection, project: &str, actor: &str) -> Result<[u8; 32]> {
    let public = db.query_row(
        "SELECT public_key FROM project_approvers WHERE project=?1 AND actor=?2 AND retired IS NULL",
        params![project,actor],|r|r.get(0)
    ).optional()?.ok_or(Error::Unauthorized)?;
    // Older stores accepted caller-supplied labels. Preserve genuine local
    // bindings and reject a label that describes a different key.
    if let Some(local) = actor.strip_prefix(LOCAL_PREFIX) {
        let uid = local
            .split_once(':')
            .and_then(|(uid, _)| uid.parse::<u32>().ok())
            .ok_or(Error::Unauthorized)?;
        if uid == u32::MAX || actor != local_actor(uid, &public) {
            return Err(Error::Unauthorized);
        }
    }
    Ok(public)
}

/// Register the approval in the same transaction that consumes it. A project
/// that has pinned even one key can never downgrade to unsigned operations.
pub(crate) fn accept(
    db: &Connection,
    owner: &Owner,
    actor: &str,
    approval: Uuid,
    message: &[u8],
    signature: Option<&[u8]>,
) -> Result<()> {
    // Dispatch, sandbox and release share a single approval namespace,
    // including legacy receipts created before enrollment.
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM project_dispatch WHERE approval=?1)
          OR EXISTS(SELECT 1 FROM project_cases WHERE delivery=?1)
          OR EXISTS(SELECT 1 FROM signed_approvals WHERE approval=?1)",
        [approval.to_string()],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(Error::Unauthorized);
    }
    let Some(sig) = signature else {
        return if strict(db, &owner.project)? {
            Err(Error::Unauthorized)
        } else {
            Ok(())
        };
    };
    let public = key(db, &owner.project, actor)?;
    UnparsedPublicKey::new(&ED25519, &public)
        .verify(message, sig)
        .map_err(|_| Error::Unauthorized)?;
    let digest: [u8; 32] = Sha256::digest(message).into();
    if db.execute(
        "INSERT OR IGNORE INTO signed_approvals(approval,project,actor,owner,digest,signature)
         VALUES(?1,?2,?3,?4,?5,?6)",
        params![
            approval.to_string(),
            owner.project,
            actor,
            owner.key()?,
            digest,
            sig
        ],
    )? != 1
    {
        return Err(Error::Unauthorized);
    }
    Ok(())
}

/// Re-read policy after admission, including if the first key was pinned
/// while the worker was starting. Historical unsigned work cannot become
/// signed by supplying a different approval at export.
pub(crate) fn check(
    db: &Connection,
    owner: &Owner,
    actor: &str,
    approval: Uuid,
    message: &[u8],
) -> Result<()> {
    if !strict(db, &owner.project)? {
        return Ok(());
    }
    let public = key(db, &owner.project, actor)?;
    let sig: Vec<u8> = db.query_row(
        "SELECT signature FROM signed_approvals WHERE approval=?1 AND owner=?2 AND actor=?3 AND project=?4",
        params![approval.to_string(),owner.key()?,actor,owner.project], |r|r.get(0)
    ).optional()?.ok_or(Error::Unauthorized)?;
    UnparsedPublicKey::new(&ED25519, public)
        .verify(message, &sig)
        .map_err(|_| Error::Unauthorized)
}

/// Historical signature metadata for the scoped host. A valid historical
/// signature is never a new grant. Retirement is reported separately.
pub struct ApprovalAudit {
    pub actor: String,
    pub key_fingerprint: [u8; 32],
    pub message_digest: [u8; 32],
    pub retired_ms: Option<u64>,
}

impl Store {
    /// Bind a local approval key to its original project and authenticated
    /// account. Reopening a previously enrolled signer is idempotent.
    #[cfg(target_os = "macos")]
    pub fn pin_local_approver(&mut self, signer: &crate::LocalSigner) -> Result<()> {
        self.pin(
            signer.verified_project()?,
            signer.actor(),
            signer.public_key(),
        )
    }

    /// Bind an external identity to a verified public key. A rotation needs
    /// a new ID. Only local signer enrollment may use the macos-uid: prefix.
    pub fn pin_approver(&mut self, project: &str, actor: &str, public_key: [u8; 32]) -> Result<()> {
        if actor.starts_with(LOCAL_PREFIX) {
            return Err(Error::Unauthorized);
        }
        self.pin(project, actor, public_key)
    }

    fn pin(&mut self, project: &str, actor: &str, public_key: [u8; 32]) -> Result<()> {
        if project.trim().is_empty()
            || project.len() > 4096
            || !identifier(actor)
            || public_key == [0; 32]
        {
            return Err(Error::Invalid("approval identity"));
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO project_approvers(project,actor,public_key) VALUES(?1,?2,?3)",
            params![project, actor, public_key],
        )?;
        match key(&tx, project, actor) {
            Ok(enrolled) if enrolled == public_key => {}
            Ok(_) | Err(Error::Unauthorized) => return Err(Error::Conflict),
            Err(other) => return Err(other),
        }
        tx.commit()?;
        Ok(())
    }

    pub fn approval_audit(&self, owner: &Owner, id: Uuid) -> Result<ApprovalAudit> {
        self.db
            .query_row(
                "SELECT a.actor,k.public_key,a.digest,k.retired FROM signed_approvals a
             JOIN project_approvers k ON k.project=a.project AND k.actor=a.actor
             WHERE a.approval=?1 AND a.owner=?2 AND a.project=?3",
                params![id.to_string(), owner.key()?, owner.project],
                |r| {
                    let public: Vec<u8> = r.get(1)?;
                    Ok(ApprovalAudit {
                        actor: r.get(0)?,
                        key_fingerprint: Sha256::digest(public).into(),
                        message_digest: r.get(2)?,
                        retired_ms: r.get(3)?,
                    })
                },
            )
            .optional()?
            .ok_or(Error::NotFound)
    }

    /// Retiring the issuer and withdrawing its current tasks are atomic.
    /// Return every affected active attempt, including dependent tasks. The
    /// host still has to interrupt workers and account for their actual exits.
    pub fn revoke_approver(&mut self, project: &str, actor: &str, now: u64) -> Result<Vec<Ticket>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.execute(
            "UPDATE project_approvers SET retired=COALESCE(retired,?1)
            WHERE project=?2 AND actor=?3",
            params![now, project, actor],
        )? != 1
        {
            return Err(Error::NotFound);
        }
        let rows = tx
            .prepare(
                "SELECT a.owner,d.run,d.attempt FROM signed_approvals a
             JOIN project_dispatch d ON d.approval=a.approval
             WHERE a.project=?1 AND a.actor=?2 ORDER BY d.run,d.attempt",
            )?
            .query_map(params![project, actor], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        // Settle a run only after withdrawing all affected roles. In
        // particular, never publish a half-retired group in a new report.
        let mut affected = BTreeMap::<(String, Uuid), BTreeSet<Uuid>>::new();
        for (raw, id, attempt) in rows {
            let run = Uuid::parse_str(&id).map_err(|_| Error::Stale)?;
            let attempt = Uuid::parse_str(&attempt).map_err(|_| Error::Stale)?;
            affected.entry((raw, run)).or_default().insert(attempt);
        }
        let mut interrupts = vec![];
        for ((raw, run_id), attempts) in affected {
            let owner: Owner = serde_json::from_str(&raw)?;
            if owner.project != project {
                return Err(Error::Stale);
            }
            let mut run = load(&tx, &owner, run_id)?;
            // A loop may already have consumed an earlier successful reply.
            // A failed attempt superseded by a fresh retry conveyed no data.
            let tasks = run
                .status
                .tasks
                .iter()
                .filter(|task| {
                    task.current()
                        .is_some_and(|a| attempts.contains(&a.ticket.attempt()))
                        || task.attempts.iter().any(|a| {
                            a.state == State::Succeeded && attempts.contains(&a.ticket.attempt())
                        })
                })
                .map(|t| t.id.clone())
                .collect::<Vec<_>>();
            if tasks.is_empty() {
                continue;
            }
            run.advance(now);
            for task in tasks {
                run.cancel(Some(&task), StopReason::Revoked)?;
            }
            interrupts.extend(
                run.active()
                    .filter_map(|t| t.current())
                    .filter(|a| a.stop == Some(StopReason::Revoked))
                    .map(|a| a.ticket),
            );
            persist(&tx, &mut run)?;
        }
        tx.commit()?;
        Ok(interrupts)
    }
}
