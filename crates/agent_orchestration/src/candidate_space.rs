//! Assemble bounded, declarative edits in a private detached worktree. The
//! source repository is only read. Never interpret a model-chosen path,
//! command, shell script, Git patch or test recipe.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Instant,
};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use rustix::fs::{FlockOperation, Mode, OFlags, flock, open};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    Context, Error, Outcome, Owner, ProjectFiles, Result, State, Store, Ticket, authority,
    checkout::{self, Files},
    project::{identifier, receipt},
    store::{load, revoked},
};

mod checks;
use checks::Review;
pub use checks::*;

pub(crate) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS project_cases(
        id TEXT PRIMARY KEY, run TEXT NOT NULL REFERENCES runs(run),
        space BLOB NOT NULL, selection TEXT NOT NULL, body TEXT NOT NULL,
        delivery TEXT UNIQUE, UNIQUE(run,selection)
    );",
    )?;
    Ok(())
}

/// One host-owned private parent. Its advisory lock serializes local Git
/// operations across processes. Use distinct parents for independent lanes.
pub struct CandidateSpace {
    root: PathBuf,
    key: [u8; 32],
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum CaseState {
    Preparing,
    Staged,
    Verified,
    Released,
    Retiring,
    Retired,
}

#[derive(Serialize, Deserialize)]
pub struct CaseStatus {
    pub id: Uuid,
    pub run: Uuid,
    pub version: u32,
    pub attempts: Vec<Uuid>,
    pub state: CaseState,
    pub digest: Option<[u8; 32]>,
    pub approval: Option<PatchApproval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<CheckEvidence>,
}

/// A second, independent, host-authenticated approval for a reviewed patch.
#[derive(Serialize, Deserialize)]
pub struct PatchApproval {
    pub id: Uuid,
    pub actor: String,
    pub digest: [u8; 32],
    pub expires_ms: u64,
}

/// The unsigned form is accepted only for a host that has never enrolled
/// an approval key. A configured project always requires a valid signature.
pub struct PatchPermission {
    approval: PatchApproval,
    signature: Option<Vec<u8>>,
}

impl From<PatchApproval> for PatchPermission {
    fn from(approval: PatchApproval) -> Self {
        Self {
            approval,
            signature: None,
        }
    }
}

impl PatchApproval {
    pub fn signing_bytes(&self, owner: &Owner, case: Uuid) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            "peregrine/patch/v1",
            owner,
            case,
            self,
        ))?)
    }

    pub fn with_signature(self, signature: &[u8]) -> PatchPermission {
        PatchPermission {
            approval: self,
            signature: Some(signature.to_owned()),
        }
    }
}

pub struct PatchReview {
    pub patch: Vec<u8>,
    pub digest: [u8; 32],
}

#[derive(Serialize, Deserialize)]
struct Case {
    status: CaseStatus,
    seal: Option<String>,
    review: Option<Uuid>,
    retiring_base: bool,
    observed_ms: u64,
}

struct Material {
    inputs: BTreeSet<String>,
    base: Files,
    edited: Files,
    #[cfg(target_os = "macos")]
    editable: BTreeSet<String>,
}

impl Case {
    fn seal(&self) -> Result<&str> {
        self.seal.as_deref().ok_or(Error::State)
    }

    fn commitment(&self, patch: &[u8]) -> Result<[u8; 32]> {
        let s = &self.status;
        let mut hash = Sha256::new();
        hash.update(serde_json::to_vec(&(
            s.id,
            s.run,
            s.version,
            &s.attempts,
            self.seal()?,
            self.review.ok_or(Error::State)?,
        ))?);
        if let Some(check) = &s.check {
            if check.passed != Some(true) {
                return Err(Error::Unauthorized);
            }
            hash.update(serde_json::to_vec(&("peregrine/checked-patch/v1", check))?);
        }
        hash.update(patch);
        Ok(hash.finalize().into())
    }

    // Recheck the settled report, the chosen answer, the grants and the exact
    // current successful attempts. Cleanup alone may read historical attempts.
    fn authorize(&self, db: &Connection, owner: &Owner, ctx: &Context) -> Result<()> {
        let s = &self.status;
        if revoked(db, &owner.key()?)? {
            return Err(Error::Unauthorized);
        }
        let run = load(db, owner, s.run)?;
        if run.status.version != s.version
            || run.status.stopped.is_some()
            || !matches!(
                run.status.outcome,
                Some(Outcome::Succeeded | Outcome::Partial)
            )
        {
            return Err(Error::Stale);
        }
        if run.comparison {
            let [attempt] = s.attempts.as_slice() else {
                return Err(Error::Unauthorized);
            };
            let chosen: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM choices WHERE run=?1 AND version=?2 AND attempt=?3)",
                params![s.run.to_string(), s.version, attempt.to_string()],
                |r| r.get(0),
            )?;
            if !chosen
                || run
                    .status
                    .tasks
                    .iter()
                    .any(|task| task.blocked == Some(crate::StopReason::Revoked))
            {
                return Err(Error::Unauthorized);
            }
        }
        for &attempt in &s.attempts {
            let (n, task) = run
                .status
                .tasks
                .iter()
                .enumerate()
                .find(|(_, t)| t.current().is_some_and(|a| a.ticket.attempt() == attempt))
                .ok_or(Error::Stale)?;
            if task.blocked.is_some() || task.state != State::Succeeded {
                return Err(Error::Unauthorized);
            }
            run.recheck(ctx, n)?;
            let ticket = task.current().ok_or(Error::Stale)?.ticket;
            let (e, _, _) = receipt(db, ticket)?;
            authority::check(
                db,
                owner,
                &e.approval.actor,
                e.approval.id,
                &e.message(owner, ticket)?,
            )?;
        }
        Ok(())
    }

    fn material(&self, db: &Connection, owner: &Owner, files: &ProjectFiles) -> Result<Material> {
        let run = load(db, owner, self.status.run)?;
        let mut inputs = BTreeSet::new();
        let mut changes = BTreeMap::new();
        #[cfg(target_os = "macos")]
        let mut editable = BTreeSet::new();
        for &id in &self.status.attempts {
            let a = run
                .status
                .tasks
                .iter()
                .flat_map(|t| &t.attempts)
                .find(|a| a.ticket.attempt() == id && a.ticket.run() == self.status.run)
                .ok_or(Error::Stale)?;
            let (e, _, released) = receipt(db, a.ticket)?;
            if released.is_none()
                || a.binding.is_none()
                || a.state != State::Succeeded
                || a.stop.is_some()
                || files.digest(&e.inputs)? != e.source
            {
                return Err(Error::Unauthorized);
            }
            let text = a.output.as_deref().ok_or(Error::Stale)?;
            for change in e.edits(text)? {
                let path = files.path(&change.input)?;
                if files.snapshot.files[path].0 == change.text {
                    return Err(Error::Invalid("replacement"));
                }
                if changes.insert(path, change.text).is_some() {
                    return Err(Error::Conflict);
                }
            }
            #[cfg(target_os = "macos")]
            for input in &e.approval.editable {
                editable.insert(files.path(input)?.to_owned());
            }
            inputs.extend(e.inputs);
        }
        let mut base = Files::new();
        for input in &inputs {
            let path = files.path(input)?;
            base.insert(path.into(), files.snapshot.files[path].clone());
        }
        let mut edited = base.clone();
        for (path, text) in changes {
            edited.get_mut(path).ok_or(Error::Unauthorized)?.0 = text;
        }
        if edited.values().map(|v| v.0.len()).sum::<usize>() > crate::project_source::MAX_TOTAL {
            return Err(Error::Invalid("checkout size"));
        }
        Ok(Material {
            inputs,
            base,
            edited,
            #[cfg(target_os = "macos")]
            editable,
        })
    }

    fn save(&self, db: &Connection) -> Result<()> {
        if db.execute(
            "UPDATE project_cases SET body=?1,delivery=?2,
             selection=CASE WHEN ?4 AND ?2 IS NULL THEN id ELSE selection END WHERE id=?3",
            params![
                serde_json::to_string(self)?,
                self.status.approval.as_ref().map(|a| a.id.to_string()),
                self.status.id.to_string(),
                self.status.state == CaseState::Retired,
            ],
        )? != 1
        {
            return Err(Error::Stale);
        }
        Ok(())
    }
}

struct SpaceLock(File);

impl Drop for SpaceLock {
    fn drop(&mut self) {
        // A concurrent process launch can briefly hold a duplicate of the
        // file description until exec closes it. Unlock at the end of the
        // operation instead of waiting for the last descriptor to close.
        let _ = flock(&self.0, FlockOperation::Unlock);
    }
}

impl CandidateSpace {
    /// Supply a pre-existing private directory outside the selected project
    /// and its Git metadata. Never accept this path from a model.
    pub fn open(parent: impl AsRef<Path>) -> Result<Self> {
        let root = parent.as_ref().canonicalize()?;
        let key = Self::identity(&root, &Self::directory(&root)?)?;
        Ok(Self { root, key })
    }

    fn directory(root: &Path) -> Result<File> {
        let flags = OFlags::RDONLY
            | OFlags::DIRECTORY
            | OFlags::NOFOLLOW
            | OFlags::NONBLOCK
            | OFlags::CLOEXEC;
        Ok(open(root, flags, Mode::empty())
            .map_err(std::io::Error::from)?
            .into())
    }

    fn identity(root: &Path, file: &File) -> Result<[u8; 32]> {
        let meta = file.metadata()?;
        if !meta.is_dir() || (meta.mode() & 0o077) != 0 || root.canonicalize()? != root {
            return Err(Error::Invalid("private directory"));
        }
        Ok(Sha256::digest(serde_json::to_vec(&(root, meta.dev(), meta.ino()))?).into())
    }

    fn lock(&self, files: &ProjectFiles) -> Result<SpaceLock> {
        let fd = Self::directory(&self.root)?;
        let source = &files.snapshot;
        if [&source.root, &source.git_dir, &source.common_dir]
            .iter()
            .any(|dir| self.root.starts_with(dir) || dir.starts_with(&self.root))
            || Self::identity(&self.root, &fd)? != self.key
        {
            return Err(Error::Unauthorized);
        }
        flock(&fd, FlockOperation::NonBlockingLockExclusive).map_err(|_| Error::Conflict)?;
        Ok(SpaceLock(fd))
    }

    fn get(&self, store: &Store, owner: &Owner, id: Uuid) -> Result<Case> {
        let body: String = store
            .db
            .query_row(
                "SELECT c.body FROM project_cases c JOIN runs r ON c.run=r.run
             WHERE c.id=?1 AND r.owner=?2 AND c.space=?3",
                params![id.to_string(), owner.key()?, self.key],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        let case: Case = serde_json::from_str(&body)?;
        if case.status.id != id {
            return Err(Error::Stale);
        }
        Ok(case)
    }

    /// Read-only recovery inventory. Opening a database never starts a
    /// worker, runs tests, exports a patch or deletes a directory.
    pub fn cases(&self, store: &Store, owner: &Owner) -> Result<Vec<CaseStatus>> {
        let mut stmt = store.db.prepare(
            "SELECT c.body FROM project_cases c JOIN runs r ON c.run=r.run
             WHERE r.owner=?1 AND c.space=?2 ORDER BY c.rowid",
        )?;
        let rows = stmt.query_map(params![owner.key()?, self.key], |r| r.get::<_, String>(0))?;
        rows.map(|row| Ok(serde_json::from_str::<Case>(&row?)?.status))
            .collect()
    }

    /// Select one or more results of the same settled run. Reject conflicting
    /// replacements before touching disk, even if both propose the same text.
    pub fn stage(
        &self,
        store: &mut Store,
        owner: &Owner,
        files: &ProjectFiles,
        ctx: &Context,
        tickets: &[Ticket],
    ) -> Result<Uuid> {
        let _lease = self.lock(files)?;
        let run = tickets.first().ok_or(Error::Invalid("selection"))?.run();
        if tickets.len() > 16 || tickets.iter().any(|t| t.run() != run) {
            return Err(Error::Invalid("selection"));
        }
        let mut attempts = tickets.iter().map(|t| t.attempt()).collect::<Vec<_>>();
        attempts.sort();
        if attempts.windows(2).any(|a| a[0] == a[1]) {
            return Err(Error::Conflict);
        }
        let id = Uuid::new_v4();
        let version = store.snapshot(owner, run)?.version;
        let selection = serde_json::to_string(&(version, &attempts))?;
        let mut case = Case {
            status: CaseStatus {
                id,
                run,
                version,
                attempts,
                state: CaseState::Preparing,
                digest: None,
                approval: None,
                check: None,
            },
            seal: None,
            review: None,
            retiring_base: false,
            observed_ms: 0,
        };
        case.authorize(&store.db, owner, ctx)?;
        let m = case.material(&store.db, owner, files)?;
        files.refresh(&m.inputs)?;
        let tx = store
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        case.authorize(&tx, owner, ctx)?;
        if tx.execute(
            "INSERT OR IGNORE INTO project_cases(id,run,space,selection,body)
             VALUES(?1,?2,?3,?4,?5)",
            params![
                id.to_string(),
                run.to_string(),
                self.key,
                selection,
                serde_json::to_string(&case)?
            ],
        )? != 1
        {
            return Err(Error::Conflict);
        }
        tx.commit()?;
        let dir = self.root.join(id.to_string());
        case.seal = Some(checkout::create(&dir, &m.base)?);
        case.save(&store.db)?;
        checkout::replace(&dir, case.seal()?, &m.base, &m.edited)?;
        case.status.state = CaseState::Staged;
        case.save(&store.db)?;
        case.authorize(&store.db, owner, ctx)?;
        Ok(id)
    }

    /// The host supplies a trusted, isolated, read-only combination test.
    /// Never run project scripts here without a separate process sandbox.
    /// Rechecking a case invalidates the previous approval digest up front.
    pub fn review(
        &self,
        store: &mut Store,
        owner: &Owner,
        files: &ProjectFiles,
        ctx: &Context,
        id: Uuid,
        test: impl FnOnce(&Path) -> Result<bool>,
    ) -> Result<PatchReview> {
        self.review_with(
            store,
            owner,
            files,
            ctx,
            id,
            Review::Trusted(Box::new(test)),
        )
    }

    fn review_with(
        &self,
        store: &mut Store,
        owner: &Owner,
        files: &ProjectFiles,
        ctx: &Context,
        id: Uuid,
        test: Review<'_>,
    ) -> Result<PatchReview> {
        let _lease = self.lock(files)?;
        let mut case = self.get(store, owner, id)?;
        if !matches!(
            case.status.state,
            CaseState::Staged | CaseState::Verified | CaseState::Preparing
        ) {
            return Err(Error::State);
        }
        case.authorize(&store.db, owner, ctx)?;
        let dir = self.root.join(id.to_string());
        if matches!(test, Review::Trusted(_)) && case.status.check.is_some() {
            return Err(Error::Unauthorized);
        }
        if matches!(test, Review::Trusted(_)) && case.status.state == CaseState::Verified {
            case.status.state = CaseState::Staged;
            case.status.digest = None;
            case.review = None;
            case.save(&store.db)?;
        }
        let m = case.material(&store.db, owner, files)?;
        let patch = checkout::inspect(&dir, case.seal()?, &m.base, &m.edited)?;
        files.refresh(&m.inputs)?;
        if case.status.state == CaseState::Preparing {
            case.status.state = CaseState::Staged;
            case.save(&store.db)?;
        }
        case.authorize(&store.db, owner, ctx)?;
        let tree = checkout::workdir(&dir);
        let passed = match test {
            Review::Trusted(run) => run(&tree)?,
            #[cfg(target_os = "macos")]
            Review::Python(permit, now) => {
                let (checked, waiting) = case.admit_check(store, owner, ctx, &m, &permit, now)?;
                permit.check.run_verified(&tree, &m.edited, || {
                    // Commit may have waited for readers. Recheck after copying,
                    // immediately before spawning the sandbox, without a write lock.
                    let at = now();
                    case.authorize(&store.db, owner, ctx)?;
                    let a = permit.approval();
                    authority::check(
                        &store.db,
                        owner,
                        &a.actor,
                        a.id,
                        &a.signing_bytes(owner, id)?,
                    )?;
                    case.observed_ms = case
                        .observed_ms
                        .max(at)
                        .max(checked.saturating_add(waiting.elapsed().as_millis() as u64));
                    if case.observed_ms >= a.expires_ms {
                        case.save(&store.db)?;
                        return Err(Error::Unauthorized);
                    }
                    Ok(())
                })?
            }
        };
        if !passed {
            if let Some(check) = case.status.check.as_mut() {
                check.passed = Some(false);
                case.save(&store.db)?;
            }
            return Err(Error::Invalid("candidate test"));
        }
        if checkout::inspect(&dir, case.seal()?, &m.base, &m.edited)? != patch {
            return Err(Error::Conflict);
        }
        files.refresh(&m.inputs)?;
        let tx = store
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        case.authorize(&tx, owner, ctx)?;
        if let Some(check) = case.status.check.as_mut() {
            check.passed = Some(true);
        }
        case.verify_check(&tx, owner)?;
        case.review = Some(Uuid::new_v4());
        let digest = case.commitment(&patch)?;
        case.status.digest = Some(digest);
        case.status.state = CaseState::Verified;
        case.save(&tx)?;
        tx.commit()?;
        Ok(PatchReview { patch, digest })
    }

    /// Return the exact approved bytes once. No Git operation here writes
    /// to the user's project. A crash after release requires reconciliation.
    #[allow(clippy::too_many_arguments)]
    pub fn release(
        &self,
        store: &mut Store,
        owner: &Owner,
        files: &ProjectFiles,
        ctx: &Context,
        id: Uuid,
        permission: impl Into<PatchPermission>,
        now: impl Fn() -> u64,
    ) -> Result<Vec<u8>> {
        let PatchPermission {
            approval,
            signature,
        } = permission.into();
        let _lease = self.lock(files)?;
        let mut case = self.get(store, owner, id)?;
        let initial = now();
        let started = Instant::now();
        if case.status.state != CaseState::Verified
            || Some(approval.digest) != case.status.digest
            || approval.id.is_nil()
            || !identifier(&approval.actor)
        {
            return Err(Error::Unauthorized);
        }
        case.authorize(&store.db, owner, ctx)?;
        case.observed_ms = case.observed_ms.max(initial);
        if case.observed_ms >= approval.expires_ms {
            case.save(&store.db)?;
            return Err(Error::Unauthorized);
        }
        let m = case.material(&store.db, owner, files)?;
        let patch = checkout::inspect(
            &self.root.join(id.to_string()),
            case.seal()?,
            &m.base,
            &m.edited,
        )?;
        if case.commitment(&patch)? != approval.digest {
            return Err(Error::Conflict);
        }
        files.refresh(&m.inputs)?;
        let checked = now();
        let waiting = Instant::now();
        let tx = store
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        case.authorize(&tx, owner, ctx)?;
        case.verify_check(&tx, owner)?;
        let elapsed = initial.saturating_add(started.elapsed().as_millis() as u64);
        let effective = checked
            .saturating_add(waiting.elapsed().as_millis() as u64)
            .max(elapsed);
        case.observed_ms = case
            .observed_ms
            .max(effective)
            .max(load(&tx, owner, case.status.run)?.last_ms);
        if case.observed_ms >= approval.expires_ms {
            case.save(&tx)?;
            tx.commit()?;
            return Err(Error::Unauthorized);
        }
        authority::accept(
            &tx,
            owner,
            &approval.actor,
            approval.id,
            &approval.signing_bytes(owner, id)?,
            signature.as_deref(),
        )?;
        case.status.state = CaseState::Released;
        case.status.approval = Some(approval);
        case.save(&tx)?;
        tx.commit()?;
        Ok(patch)
    }

    /// Cleanup remains available after revocation, using the original pinned
    /// materials only. Preserve any unexpected files or partly written edits.
    pub fn retire(
        &self,
        store: &mut Store,
        owner: &Owner,
        files: &ProjectFiles,
        id: Uuid,
    ) -> Result<()> {
        let _lease = self.lock(files)?;
        let mut case = self.get(store, owner, id)?;
        let dir = self.root.join(id.to_string());
        let missing = match dir.symlink_metadata() {
            Ok(_) => false,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(e) => return Err(e.into()),
        };
        if case.status.state == CaseState::Retired {
            return if missing {
                Ok(())
            } else {
                Err(Error::Conflict)
            };
        }
        // A crash before mkdir or just after the final rmdir is recoverable.
        // Never infer ownership of an existing directory without its seal.
        if missing {
            if !(case.status.state == CaseState::Retiring
                || (case.status.state == CaseState::Preparing && case.seal.is_none()))
            {
                return Err(Error::Conflict);
            }
        } else {
            let m = case.material(&store.db, owner, files)?;
            if case.status.state == CaseState::Preparing {
                case.retiring_base =
                    checkout::inspect(&dir, case.seal()?, &m.base, &m.base).is_ok();
            }
            let expected = if case.retiring_base {
                &m.base
            } else {
                &m.edited
            };
            checkout::inspect(&dir, case.seal()?, &m.base, expected)?;
            case.status.state = CaseState::Retiring;
            case.save(&store.db)?;
            checkout::retire(&dir, case.seal()?, &m.base, expected)?;
        }
        case.status.state = CaseState::Retired;
        case.save(&store.db)
    }
}
