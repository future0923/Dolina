//! Only host-selected, clean Git blobs cross the project boundary. A model
//! gets text by input name. Paths, handles and approvals stay in the host.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Instant,
};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    Access, Completion, Context, Dispatch, Error, Inputs, ManagedWorker, Owner, Result, Store,
    Ticket, authority,
    managed::Gate,
    project_source::{SnapshotFiles, capture},
    store::{load, revoked},
};

pub(crate) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS project_dispatch(
        attempt TEXT PRIMARY KEY, run TEXT NOT NULL REFERENCES runs(run),
        approval TEXT NOT NULL UNIQUE, evidence TEXT NOT NULL,
        admitted INTEGER NOT NULL, released INTEGER
    );",
    )?;
    Ok(())
}

/// Ephemeral. Rehydrate from the original selection on restart. The source
/// directory and its Git metadata are chosen by the trusted host.
pub struct ProjectFiles {
    pub(crate) snapshot: SnapshotFiles,
    paths: BTreeMap<String, String>,
}

impl ProjectFiles {
    /// Bind logical input IDs to tracked project-relative filenames.
    pub fn read(root: impl AsRef<Path>, paths: BTreeMap<String, String>) -> Result<Self> {
        let selected = paths.values().cloned().collect::<BTreeSet<_>>();
        if paths.is_empty() || selected.len() != paths.len() || !paths.keys().all(|k| identifier(k))
        {
            return Err(Error::Invalid("project selection"));
        }
        let snapshot = capture(root.as_ref(), &selected)?;
        Ok(Self { snapshot, paths })
    }

    pub fn head(&self) -> &str {
        &self.snapshot.head
    }

    pub fn inputs(&self) -> Inputs {
        self.paths
            .iter()
            .map(|(k, p)| (k.clone(), self.snapshot.files[p].0.clone()))
            .collect()
    }

    pub(crate) fn path(&self, key: &str) -> Result<&str> {
        self.paths
            .get(key)
            .map(String::as_str)
            .ok_or(Error::Unauthorized)
    }

    pub(crate) fn digest(&self, inputs: &BTreeSet<String>) -> Result<[u8; 32]> {
        let fields = inputs
            .iter()
            .map(|k| {
                let p = self.path(k)?;
                Ok((k, p, &self.snapshot.files[p]))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Sha256::digest(serde_json::to_vec(&(
            &self.snapshot.root,
            &self.snapshot.git_dir,
            &self.snapshot.common_dir,
            self.head(),
            fields,
        ))?)
        .into())
    }

    pub(crate) fn refresh(&self, inputs: &BTreeSet<String>) -> Result<()> {
        let selected = inputs
            .iter()
            .map(|k| self.path(k).map(String::from))
            .collect::<Result<BTreeSet<_>>>()?;
        let current = capture(&self.snapshot.root, &selected)?;
        if current.root != self.snapshot.root
            || current.git_dir != self.snapshot.git_dir
            || current.common_dir != self.snapshot.common_dir
            || current.head != self.snapshot.head
            || current.files.len() != selected.len()
            || selected
                .iter()
                .any(|p| current.files.get(p) != self.snapshot.files.get(p))
        {
            return Err(Error::Stale);
        }
        Ok(())
    }

    /// Call only after the host has verified the actor and the approval for
    /// this exact request, project, destination and allowed edit set.
    pub fn authorize<'a>(
        &'a self,
        owner: &Owner,
        job: &Dispatch,
        approval: ProjectApproval,
    ) -> Result<ProjectExecution<'a>> {
        let req = &job.request;
        let inputs: BTreeSet<_> = req.inputs.keys().cloned().collect();
        if req.access != Access::InputOnly
            || req.scope.is_some()
            || !req.tools.is_empty()
            || inputs.is_empty()
            || approval.id.is_nil()
            || !identifier(&approval.actor)
            || !identifier(&approval.destination)
            || !approval.editable.is_subset(&inputs)
            || req.inputs.iter().any(|(k, v)| {
                self.paths
                    .get(k)
                    .is_none_or(|p| &self.snapshot.files[p].0 != v)
            })
        {
            return Err(Error::Unauthorized);
        }
        let evidence = Evidence {
            approval,
            request: req.digest()?,
            source: self.digest(&inputs)?,
            inputs,
        };
        Ok(ProjectExecution {
            files: self,
            owner: owner.clone(),
            signature: None,
            ticket: job.ticket,
            evidence,
        })
    }
}

pub(crate) fn identifier(s: &str) -> bool {
    !s.is_empty() && s.trim() == s && s.len() <= 256 && !s.chars().any(char::is_control)
}

/// Opaque identifiers from the host's identity, approval and route services.
/// The time bound applies to starting this one transmission. Export requires
/// its own decision. No editable fields means a strictly read-only review.
#[derive(Serialize, Deserialize)]
pub struct ProjectApproval {
    pub id: Uuid,
    pub actor: String,
    pub destination: String,
    pub expires_ms: u64,
    pub editable: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Evidence {
    pub approval: ProjectApproval,
    pub inputs: BTreeSet<String>,
    pub source: [u8; 32],
    request: [u8; 32],
}

pub struct ProjectExecution<'a> {
    files: &'a ProjectFiles,
    owner: Owner,
    signature: Option<Vec<u8>>,
    ticket: Ticket,
    evidence: Evidence,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    changes: Vec<Edit>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Edit {
    pub input: String,
    pub text: String,
}

impl Evidence {
    // Reject malformed or unauthorized proposals before they can unblock
    // dependent tasks. Re-parse historical replies at materialization too.
    pub(crate) fn edits(&self, text: &str) -> Result<Vec<Edit>> {
        if text.len() > 65_536 {
            return Err(Error::Invalid("proposal size"));
        }
        let suggestion: Proposal =
            serde_json::from_str(text).map_err(|_| Error::Invalid("edit proposal"))?;
        let mut targets = BTreeSet::new();
        if suggestion.changes.is_empty() || suggestion.changes.len() > self.approval.editable.len()
        {
            return Err(Error::Invalid("edit count"));
        }
        for change in &suggestion.changes {
            if !self.approval.editable.contains(&change.input)
                || !self.inputs.contains(&change.input)
            {
                return Err(Error::Unauthorized);
            }
            if !targets.insert(&change.input) || change.text.contains('\0') {
                return Err(Error::Invalid("replacement"));
            }
        }
        Ok(suggestion.changes)
    }

    pub(crate) fn message(&self, owner: &Owner, ticket: Ticket) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            "peregrine/dispatch/v1",
            owner,
            ticket,
            self,
        ))?)
    }
}

#[cfg(target_os = "macos")]
impl crate::LocalSigner {
    /// The authenticated host has approved this exact dispatch.
    pub fn sign_dispatch<'a>(&self, gate: ProjectExecution<'a>) -> Result<ProjectExecution<'a>> {
        let signature = self.sign(
            &gate.owner,
            &gate.evidence.approval.actor,
            &gate.signing_bytes()?,
        )?;
        Ok(gate.with_signature(&signature))
    }
}

impl ProjectExecution<'_> {
    /// Sign these exact bytes only after approving the owner, ticket, route,
    /// requested edit set and immutable request. Never send them to a worker.
    pub fn signing_bytes(&self) -> Result<Vec<u8>> {
        self.evidence.message(&self.owner, self.ticket)
    }

    pub fn with_signature(mut self, signature: &[u8]) -> Self {
        self.signature = Some(signature.to_owned());
        self
    }
}

impl Gate for ProjectExecution<'_> {
    fn expires_ms(&self) -> u64 {
        self.evidence.approval.expires_ms
    }

    fn validate(&self, job: &Dispatch, worker: &dyn ManagedWorker) -> Result<()> {
        if (worker.requires_signed_approval() && self.signature.is_none())
            || self.ticket != job.ticket
            || self.evidence.request != job.request.digest()?
            || worker.destination() != Some(self.evidence.approval.destination.as_str())
        {
            return Err(Error::Unauthorized);
        }
        self.files.refresh(&self.evidence.inputs)
    }

    fn register(&self, db: &Connection, job: &Dispatch, now: u64) -> Result<()> {
        let approval = &self.evidence.approval;
        authority::accept(
            db,
            &self.owner,
            &approval.actor,
            approval.id,
            &self.signing_bytes()?,
            self.signature.as_deref(),
        )?;
        if now >= approval.expires_ms
            || db.execute(
                "INSERT OR IGNORE INTO project_dispatch(attempt,run,approval,evidence,admitted)
             SELECT ?1,run,?2,?3,?4 FROM runs WHERE run=?5 AND owner=?6",
                params![
                    job.ticket.attempt().to_string(),
                    approval.id.to_string(),
                    serde_json::to_string(&self.evidence)?,
                    now,
                    job.ticket.run().to_string(),
                    self.owner.key()?
                ],
            )? != 1
        {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }

    fn release(&self, store: &mut Store, owner: &Owner, job: &Dispatch, now: u64) -> Result<()> {
        let waiting = Instant::now();
        store.update(owner, job.ticket.run(), now, |db, run| {
            run.advance(now.saturating_add(waiting.elapsed().as_millis() as u64));
            authority::check(
                db,
                owner,
                &self.evidence.approval.actor,
                self.evidence.approval.id,
                &self.signing_bytes()?,
            )?;
            if run.last_ms >= self.expires_ms()
                || revoked(db, &self.owner.key()?)?
                || run.should_interrupt(job.ticket)
                || db.execute(
                    "UPDATE project_dispatch SET released=?1
                     WHERE attempt=?2 AND approval=?3 AND released IS NULL",
                    params![
                        run.last_ms,
                        job.ticket.attempt().to_string(),
                        self.evidence.approval.id.to_string()
                    ],
                )? != 1
            {
                return Err(Error::Unauthorized);
            }
            Ok(())
        })
    }
}

/// The release timestamp records authorization, never proof of receipt or billing.
pub struct ProjectReceipt {
    pub approval: ProjectApproval,
    pub admitted_ms: u64,
    pub released_ms: Option<u64>,
    pub source_digest: [u8; 32],
    pub request_digest: [u8; 32],
}

pub(crate) fn receipt(db: &Connection, ticket: Ticket) -> Result<(Evidence, u64, Option<u64>)> {
    let (encoded, at, released): (String, _, _) = db
        .query_row(
            "SELECT evidence,admitted,released FROM project_dispatch WHERE run=?1 AND attempt=?2",
            params![ticket.run().to_string(), ticket.attempt().to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    Ok((serde_json::from_str(&encoded)?, at, released))
}

/// Also applies to explicit reconciliation of a lost adapter. A successful
/// engine exit alone cannot establish that the approved route was opened.
pub(crate) fn checked_completion(
    db: &Connection,
    owner: &Owner,
    ticket: Ticket,
    result: Completion,
) -> Result<Completion> {
    let Completion::Success(text) = &result else {
        return Ok(result);
    };
    let (e, _, released) = match receipt(db, ticket) {
        Err(Error::NotFound) => return Ok(result),
        other => other?,
    };
    if released.is_none() {
        return Err(Error::Unauthorized);
    }
    match authority::check(
        db,
        owner,
        &e.approval.actor,
        e.approval.id,
        &e.message(owner, ticket)?,
    ) {
        // The first key may have been pinned after forwarding. A confirmed
        // exit still frees the slot, but the unsigned reply cannot be used.
        Err(Error::Unauthorized) => return Ok(Completion::InvalidOutput),
        other => other?,
    }
    if !e.approval.editable.is_empty() && e.edits(text).is_err() {
        return Ok(Completion::InvalidOutput);
    }
    Ok(result)
}

impl Store {
    /// Executes only on an attested, host-owned input-only route. The
    /// supervisor consumes the slot even on a failed admission.
    pub fn supervise_project(
        &mut self,
        owner: &Owner,
        job: Dispatch,
        ctx: &Context,
        approval: ProjectExecution<'_>,
        worker: impl ManagedWorker,
        now: impl Fn() -> u64,
    ) -> Result<()> {
        self.supervise_with(owner, job, ctx, worker, now, approval)
    }

    /// Metadata for the host, including after cancellation and recovery.
    pub fn project_receipt(&self, owner: &Owner, ticket: Ticket) -> Result<ProjectReceipt> {
        load(&self.db, owner, ticket.run())?;
        let (evidence, admitted_ms, released_ms) = receipt(&self.db, ticket)?;
        Ok(ProjectReceipt {
            approval: evidence.approval,
            admitted_ms,
            released_ms,
            source_digest: evidence.source,
            request_digest: evidence.request,
        })
    }
}
