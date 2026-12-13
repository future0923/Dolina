//! A local queue with one SQLite write transaction per decision. Run
//! snapshots are small (at most 16 nodes). Only busy runs have slot rows.
//! All time arguments are host-supplied Unix milliseconds.
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

use crate::scheduler::Run;
use crate::{
    Bundle, Completion, Context, Delivery, Dispatch, Engine, Error, Limits, Owner, Result,
    Snapshot, StopReason, Ticket,
};
use crate::{Decision, Flow};

pub struct Store {
    pub(crate) db: Connection,
}

pub(crate) fn load(db: &Connection, owner: &Owner, id: Uuid) -> Result<Run> {
    let json: String = db
        .query_row(
            "SELECT body FROM runs WHERE run=?1 AND owner=?2",
            params![id.to_string(), owner.key()?],
            |r| r.get(0),
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    let run: Run = serde_json::from_str(&json)?;
    if run.status.run != id {
        return Err(Error::Invalid("run identity"));
    }
    Ok(run)
}

pub(crate) fn revoked(db: &Connection, key: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM revoked_turns WHERE owner=?1)",
        [key],
        |r| r.get(0),
    )?)
}

pub(crate) fn available(db: &Connection) -> Result<Limits> {
    let mut limits: Limits = serde_json::from_str(&db.query_row(
        "SELECT body FROM capacity WHERE id=1",
        [],
        |r| r.get::<_, String>(0),
    )?)?;
    let mut stmt = db.prepare(
        "SELECT engine,count(*) FROM (
            SELECT engine FROM slots
            UNION ALL SELECT engine FROM session_leases WHERE holding=1
        ) GROUP BY engine",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let n: usize = row.get(1)?;
        limits.total = limits.total.saturating_sub(n);
        match row.get::<_, String>(0)?.as_str() {
            "pi" => limits.pi = limits.pi.saturating_sub(n),
            "claude" => limits.claude = limits.claude.saturating_sub(n),
            "codex" => limits.codex = limits.codex.saturating_sub(n),
            _ => return Err(Error::Invalid("engine")),
        }
    }
    Ok(limits)
}

pub(crate) fn persist(db: &Connection, run: &mut Run) -> Result<()> {
    let id = run.status.run.to_string();
    if let Some(d) = run.settle() {
        db.execute(
            "INSERT INTO inbox (run,version,body) VALUES (?1,?2,?3)",
            params![id, d.version, serde_json::to_string(&d)?],
        )?;
        if run.comparison
            && matches!(
                d.outcome,
                crate::Outcome::Succeeded | crate::Outcome::Partial
            )
            && d.entries
                .iter()
                .filter(|e| e.state == crate::State::Succeeded)
                .count()
                >= 2
        {
            db.execute(
                "INSERT INTO pending_choices(run,version) VALUES(?1,?2)",
                params![id, d.version],
            )?;
        }
    }
    if run.comparison
        && (run.status.outcome.is_none()
            || run.status.stopped.is_some()
            || run
                .status
                .tasks
                .iter()
                .any(|t| t.blocked == Some(StopReason::Revoked)))
    {
        db.execute("DELETE FROM pending_choices WHERE run=?1", [&id])?;
    }
    crate::pools::sync(db, run)?;
    crate::fairness::sync(db, run)?;
    db.execute("DELETE FROM slots WHERE run=?1", [&id])?;
    for task in run.active() {
        let engine = match task.engine {
            Engine::Pi => "pi",
            Engine::Claude => "claude",
            Engine::Codex => "codex",
        };
        db.execute(
            "INSERT INTO slots (run,task,engine) VALUES (?1,?2,?3)",
            params![id, task.id, engine],
        )?;
    }
    db.execute(
        "UPDATE runs SET body=?1 WHERE run=?2",
        params![serde_json::to_string(run)?, id],
    )?;
    Ok(())
}

impl Store {
    /// The host supplies a private, application-owned directory. Inputs are
    /// not saved, but role definitions and accepted outputs may be sensitive.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        // macOS /var and /tmp are aliases. Canonicalize the trusted parent,
        // while keeping SQLITE_OPEN_NOFOLLOW on the actual database file.
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let path = parent
            .canonicalize()?
            .join(path.file_name().ok_or(Error::Invalid("store path"))?);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            match std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&path)
            {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e.into()),
                _ => {}
            }
        }
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
            | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
            | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW;
        Self::init(Connection::open_with_flags(path, flags)?)
    }
    pub fn memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut db: Connection) -> Result<Self> {
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: u32 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        // Never initialize our queue inside another SQLite database.
        const APPLICATION_ID: u32 = u32::from_be_bytes(*b"PGOR");
        let application: u32 = tx.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        if version == 0 && application == 0 {
            if tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
                r.get::<_, bool>(0)
            })? {
                return Err(Error::Invalid("store identity"));
            }
            tx.pragma_update(None, "application_id", APPLICATION_ID)?;
        } else if application != APPLICATION_ID || !matches!(version, 1..=6) {
            return Err(Error::Invalid("store identity or version"));
        }
        crate::catalog::init(&tx)?;
        crate::attention::init(&tx)?;
        crate::pools::init(&tx)?;
        crate::comparison::init(&tx)?;
        crate::progress::init(&tx)?;
        crate::session_capacity::init(&tx, version)?;
        crate::host_runs::init(&tx)?;
        #[cfg(unix)]
        crate::authority::init(&tx)?;
        #[cfg(unix)]
        crate::project::init(&tx)?;
        #[cfg(unix)]
        crate::candidate_space::init(&tx)?;
        tx.execute_batch("
            CREATE TABLE IF NOT EXISTS runs(
                run TEXT PRIMARY KEY, owner TEXT NOT NULL,
                operation TEXT NOT NULL, autonomous INTEGER NOT NULL,
                body TEXT NOT NULL, UNIQUE(owner,operation)
            );
            CREATE UNIQUE INDEX IF NOT EXISTS one_optional_batch ON runs(owner) WHERE autonomous=1;
            CREATE TABLE IF NOT EXISTS revoked_turns(owner TEXT PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS slots(
                run TEXT NOT NULL REFERENCES runs(run), task TEXT NOT NULL,
                engine TEXT NOT NULL, PRIMARY KEY(run,task)
            );
            CREATE TABLE IF NOT EXISTS capacity(id INTEGER PRIMARY KEY CHECK(id=1),body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS inbox(
                run TEXT NOT NULL REFERENCES runs(run), version INTEGER NOT NULL,
                body TEXT NOT NULL, PRIMARY KEY(run,version)
            );
            -- Older clients cannot enforce spending reservations or Claude slot caps.
            PRAGMA user_version=6;")?;
        crate::parent_report::init(&tx)?;
        crate::fairness::init(&tx)?;
        crate::budget::init(&tx)?;
        tx.execute(
            "INSERT OR IGNORE INTO capacity (id,body) VALUES(1,?1)",
            [serde_json::to_string(&Limits::default())?],
        )?;
        tx.commit()?;
        Ok(Self { db })
    }

    /// Lowering a cap never preempts or silently forgets an existing worker.
    pub fn set_limits(&mut self, limits: Limits) -> Result<()> {
        self.db.execute(
            "UPDATE capacity SET body=?1 WHERE id=1",
            [serde_json::to_string(&limits)?],
        )?;
        Ok(())
    }
    /// Physical headroom after held attempts and sessions. A queued waiter
    /// has priority over unqueued work, but has not yet occupied a slot.
    pub fn available(&self) -> Result<Limits> {
        let tx = self.db.unchecked_transaction()?;
        let limits = available(&tx)?;
        tx.commit()?;
        Ok(limits)
    }

    /// Explicit plan. The operation id is scoped to one trusted parent turn.
    pub fn start(
        &mut self,
        owner: &Owner,
        operation: &str,
        plan: &Bundle,
        ctx: &Context,
        now: u64,
    ) -> Result<Uuid> {
        ctx.check_pool_targets(plan, &[])?;
        Ok(self
            .submit(
                owner,
                operation,
                plan,
                None,
                Run::new(plan, ctx, now)?,
                None,
            )?
            .0)
    }

    /// Require an explicit comparison decision before releasing any candidate.
    /// Only the selected answer is returned to the scoped parent inbox.
    pub fn start_comparison(
        &mut self,
        owner: &Owner,
        operation: &str,
        plan: &Bundle,
        ctx: &Context,
        now: u64,
    ) -> Result<Uuid> {
        ctx.check_pool_targets(plan, &[])?;
        let mut run = Run::new(plan, ctx, now)?;
        crate::comparison::check_question(&run, ctx)?;
        run.comparison = true;
        Ok(self.submit(owner, operation, plan, None, run, None)?.0)
    }

    /// Submit the full reviewed rules envelope, including still-unselected templates.
    pub fn start_flow(
        &mut self,
        owner: &Owner,
        operation: &str,
        flow: &Flow,
        ctx: &Context,
        now: u64,
    ) -> Result<Uuid> {
        ctx.check_pool_targets(&flow.bundle, &flow.optional)?;
        Ok(self
            .submit(
                owner,
                operation,
                &flow.bundle,
                Some(flow),
                Run::governed(flow, ctx, now)?,
                None,
            )?
            .0)
    }

    /// Append a subset of authorized templates in declaration order. An exact
    /// replay returns false. Reusing an operation for a different batch fails.
    pub fn append(
        &mut self,
        owner: &Owner,
        id: Uuid,
        operation: &str,
        templates: &[&str],
        ctx: &Context,
        now: u64,
    ) -> Result<bool> {
        self.update(owner, id, now, |db, r| {
            if revoked(db, &owner.key()?)? {
                return Err(Error::Unauthorized);
            }
            r.append(operation, templates, ctx)
        })
    }

    /// Close the optional selection window. Active tasks continue as before.
    pub fn seal(&mut self, owner: &Owner, id: Uuid, now: u64) -> Result<()> {
        self.update(owner, id, now, |_, r| {
            r.status.accepting = false;
            Ok(())
        })
    }

    /// A late reply may coincide with expiry. Persist the timeout even when
    /// refusing a stale answer. A user must explicitly approve every round.
    pub fn decide(
        &mut self,
        owner: &Owner,
        id: Uuid,
        question: Uuid,
        decision: Decision<'_>,
        now: u64,
    ) -> Result<()> {
        self.update(owner, id, now, |_, r| r.decide(question, decision))
    }

    /// One optional batch per parent turn, even if a model varies the operation id. The host provides
    /// an allowlist of independent task templates. The model supplies only
    /// their ids. It cannot add instructions, choose a provider or drop a
    /// prerequisite from a mandatory workflow. Replays return no new launches.
    pub fn delegate(
        &mut self,
        owner: &Owner,
        operation: &str,
        menu: &Bundle,
        selection: &[&str],
        ctx: &Context,
        now: u64,
    ) -> Result<(Uuid, Vec<Dispatch>)> {
        menu.validate()?;
        ctx.check_pool_targets(menu, &[])?;
        if menu.workflow.tasks.iter().any(|t| !t.after.is_empty())
            || selection.is_empty()
            || selection.len() > menu.team.max_parallel
        {
            return Err(Error::Invalid("delegation batch"));
        }
        let mut plan = menu.clone();
        plan.workflow
            .tasks
            .retain(|task| selection.contains(&task.id.as_str()));
        if plan.workflow.tasks.len() != selection.len() {
            return Err(Error::Unauthorized);
        }
        plan.workflow.finish.after = plan.workflow.tasks.iter().map(|t| t.id.clone()).collect();
        self.submit(
            owner,
            operation,
            menu,
            None,
            Run::new(&plan, ctx, now)?,
            Some(ctx),
        )
    }

    fn submit(
        &mut self,
        owner: &Owner,
        operation: &str,
        definition: &Bundle,
        flow: Option<&Flow>,
        mut run: Run,
        autonomous: Option<&Context>,
    ) -> Result<(Uuid, Vec<Dispatch>)> {
        if operation.trim().is_empty() || operation.len() > 256 {
            return Err(Error::Invalid("operation id"));
        }
        let key = owner.key()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if revoked(&tx, &key)? {
            return Err(Error::Unauthorized);
        }
        crate::catalog::check_submission(&tx, &owner.project, definition, flow)?;
        let prior: Option<(String, bool)> = tx
            .query_row(
                "SELECT body,autonomous FROM runs WHERE owner=?1 AND operation=?2",
                params![key, operation],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((data, mode)) = prior {
            let old: Run = serde_json::from_str(&data)?;
            if mode != autonomous.is_some() || !old.same_intent(&run) {
                return Err(Error::Conflict);
            }
            return Ok((old.status.run, vec![]));
        }
        let id = run.status.run;
        crate::pools::validate(&tx, &run)?;
        if autonomous.is_some() {
            let already_used: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM runs WHERE owner=?1 AND autonomous=1)",
                [&key],
                |r| r.get(0),
            )?;
            if already_used {
                return Err(Error::Conflict);
            }
        }
        tx.execute(
            "INSERT INTO runs(run,owner,operation,autonomous,body) VALUES(?1,?2,?3,?4,?5)",
            params![
                id.to_string(),
                key,
                operation,
                autonomous.is_some(),
                serde_json::to_string(&run)?
            ],
        )?;
        persist(&tx, &mut run)?;
        let jobs = if let Some(ctx) = autonomous {
            let blocked = crate::pools::blocked(&tx, &run, run.last_ms)?;
            let slots = crate::fairness::optional_capacity(
                &tx,
                &key,
                run.last_ms,
                run.plan.workflow.tasks.len(),
            )?;
            let mut batch = run.claim(ctx, slots, blocked)?;
            if batch.len() != run.plan.workflow.tasks.len() {
                return Err(Error::Capacity);
            }
            crate::budget::hold(&tx, &key, &mut batch)?;
            persist(&tx, &mut run)?;
            batch
        } else {
            vec![]
        };
        tx.commit()?;
        Ok((id, jobs))
    }

    pub(crate) fn update<T>(
        &mut self,
        owner: &Owner,
        id: Uuid,
        now: u64,
        apply: impl FnOnce(&Connection, &mut Run) -> Result<T>,
    ) -> Result<T> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut run = load(&tx, owner, id)?;
        run.advance(now);
        tx.execute_batch("SAVEPOINT command")?;
        let result = apply(&tx, &mut run);
        if result.is_err() {
            tx.execute_batch("ROLLBACK TO command")?;
            // Keep elapsed deadlines even if the command is stale or unauthorized.
            // Discard all in-memory mutations from a partially validated batch.
            run = load(&tx, owner, id)?;
            run.advance(now);
        }
        tx.execute_batch("RELEASE command")?;
        persist(&tx, &mut run)?;
        tx.commit()?;
        result
    }
    /// Final, single-use release of a claimed job to a trusted adapter.
    /// Pass fresh host capabilities and retain any approved input in `ctx`
    /// through this check. Send exactly the checked request only after commit.
    /// `native` identifies the reserved execution in the host's private log.
    /// A crash after admission requires reconciliation, never a second send.
    /// Metered attempts require supervise and its adapter-enforced ceiling.
    pub fn admit(
        &mut self,
        owner: &Owner,
        job: &Dispatch,
        ctx: &Context,
        native: &str,
        now: u64,
    ) -> Result<()> {
        self.update(owner, job.ticket.run, now, |db, run| {
            if revoked(db, &owner.key()?)? {
                return Err(Error::Unauthorized);
            }
            crate::budget::verify(db, job)?;
            if job.cost_ceiling_microusd().is_some() {
                return Err(Error::Budget);
            }
            run.admit(job, ctx, native)
        })
    }

    /// Only the host holding the unsent request can attest that it never
    /// reached a worker. A recovered record alone is not such proof. Admitted,
    /// bound or uncertain attempts must be reconciled via complete instead.
    pub fn discard_unsent(&mut self, owner: &Owner, ticket: Ticket, now: u64) -> Result<()> {
        self.update(owner, ticket.run, now, |db, run| {
            run.discard_unsent(ticket)?;
            crate::budget::confirm_unsent(db, ticket)
        })
    }

    /// Poll only. Missing or replaced attempts, stop intent, expiry and
    /// unknown outcomes prevent further work. This does not release a slot.
    /// Access or storage errors also require the adapter to stop.
    pub fn should_interrupt(&self, owner: &Owner, ticket: Ticket, now: u64) -> Result<bool> {
        let mut run = load(&self.db, owner, ticket.run)?;
        // revoke_turn records the stop in this same snapshot atomically.
        run.advance(now);
        Ok(run.should_interrupt(ticket))
    }

    pub(crate) fn record_turn(
        &mut self,
        owner: &Owner,
        ticket: Ticket,
        key: &str,
        binding: crate::NativeTurn,
        now: u64,
    ) -> Result<()> {
        self.update(owner, ticket.run, now, |_, run| {
            run.record_turn(ticket, key, binding)
        })
    }

    /// Persist the native execution reference once the engine acknowledges it.
    /// This is an observation for legacy adapters, not permission to send.
    pub fn bind(&mut self, owner: &Owner, ticket: Ticket, native: &str, now: u64) -> Result<()> {
        self.update(owner, ticket.run, now, |_, r| r.bind(ticket, native))
    }
    /// A confirmed outcome means the attempt no longer consumes a worker.
    /// Report Unknown if the process, native turn or side effects are in doubt.
    /// Only a later verified outcome for this exact ticket can clear that hold.
    pub fn complete(
        &mut self,
        owner: &Owner,
        ticket: Ticket,
        result: Completion,
        now: u64,
    ) -> Result<()> {
        self.update(owner, ticket.run, now, |_db, r| {
            // A confirmed exit after a stop must free the slot. Run::complete
            // drops any late text in that case, including after key retirement.
            #[cfg(unix)]
            let result = if r
                .status
                .tasks
                .iter()
                .filter_map(|t| t.current())
                .any(|a| a.ticket == ticket && a.stop.is_none())
            {
                crate::project::checked_completion(_db, owner, ticket, result)?
            } else {
                result
            };
            r.complete(ticket, result)
        })
    }
    /// Explicit host decision. The old terminal attempt remains in history.
    pub fn retry(&mut self, owner: &Owner, ticket: Ticket, ctx: &Context, now: u64) -> Result<()> {
        self.update(owner, ticket.run, now, |db, r| {
            if r.comparison
                && db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM choices WHERE run=?1)",
                    [ticket.run.to_string()],
                    |row| row.get::<_, bool>(0),
                )?
            {
                return Err(Error::State);
            }
            r.retry(ticket, ctx)
        })
    }
    /// Revoke this parent turn atomically. Returned tickets need a host interrupt
    /// or reconciliation. A host may still inspect snapshots to retire workers,
    /// but no new request or delivery can be made under this identity.
    pub fn revoke_turn(&mut self, owner: &Owner, now: u64) -> Result<Vec<Ticket>> {
        let key = owner.key()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO revoked_turns(owner) VALUES(?1)",
            [&key],
        )?;
        crate::fairness::revoke(&tx, &key)?;
        let ids = tx
            .prepare("SELECT run FROM runs WHERE owner=?1")?
            .query_map([&key], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut interrupts = vec![];
        for raw in ids {
            let id = Uuid::parse_str(&raw).map_err(|_| Error::Invalid("run id"))?;
            let mut run = load(&tx, owner, id)?;
            run.advance(now);
            run.cancel(None, StopReason::Revoked)?;
            interrupts.extend(
                run.active()
                    .filter_map(|task| task.current().map(|a| a.ticket)),
            );
            persist(&tx, &mut run)?;
        }
        tx.commit()?;
        Ok(interrupts)
    }

    /// Stop intent precedes driver cancellation. Workers remain counted until
    /// confirmed completion. A group stop also suppresses automatic delivery.
    pub fn stop(
        &mut self,
        owner: &Owner,
        id: Uuid,
        task: Option<&str>,
        reason: StopReason,
        now: u64,
    ) -> Result<()> {
        self.update(owner, id, now, |_, r| r.cancel(task, reason))
    }
    /// Mark expired attempts without guessing that the worker actually exited.
    pub fn tick(&mut self, owner: &Owner, id: Uuid, now: u64) -> Result<()> {
        self.update(owner, id, now, |_, _| Ok(()))
    }
    /// Recovery is read only. In particular, opening a second window never
    /// turns an unacknowledged launch into an automatic retry.
    pub fn snapshot(&self, owner: &Owner, id: Uuid) -> Result<Snapshot> {
        Ok(load(&self.db, owner, id)?.status)
    }
    pub fn runs(&self, owner: &Owner) -> Result<Vec<Uuid>> {
        let mut stmt = self
            .db
            .prepare("SELECT run FROM runs WHERE owner=?1 ORDER BY rowid")?;
        let mut runs = Vec::new();
        for id in stmt.query_map([owner.key()?], |r| r.get::<_, String>(0))? {
            runs.push(Uuid::parse_str(&id?).map_err(|_| Error::Invalid("run id"))?);
        }
        Ok(runs)
    }
    pub fn inbox(&self, owner: &Owner, id: Uuid, after: u32) -> Result<Vec<Delivery>> {
        // A read transaction pairs all report versions with one revocation
        // snapshot. Historical outcomes still describe the original delivery.
        let tx = self.db.unchecked_transaction()?;
        let mut messages: Vec<Delivery> = vec![];
        {
            let mut stmt = tx.prepare(
                "SELECT i.body FROM inbox i JOIN runs r ON r.run=i.run
                WHERE i.run=?1 AND r.owner=?2 AND i.version>?3
                AND NOT EXISTS(SELECT 1 FROM pending_choices p WHERE p.run=i.run AND p.version=i.version)
                AND NOT EXISTS(SELECT 1 FROM revoked_turns WHERE owner=r.owner)
                ORDER BY i.version",
            )?;
            for body in stmt.query_map(params![id.to_string(), owner.key()?, after], |r| {
                r.get::<_, String>(0)
            })? {
                messages.push(serde_json::from_str(&body?)?);
            }
        }
        if !messages.is_empty() {
            let run = load(&tx, owner, id)?;
            let snapshot = run.status;
            if run.comparison {
                let chosen: Option<(u32, String)> = tx
                    .query_row(
                        "SELECT version,attempt FROM choices WHERE run=?1",
                        [id.to_string()],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                for message in &mut messages {
                    for entry in &mut message.entries {
                        if !chosen.as_ref().is_some_and(|(v, a)| {
                            *v == message.version
                                && entry
                                    .attempt
                                    .is_some_and(|attempt| attempt.to_string() == *a)
                        }) {
                            entry.output = None;
                        }
                    }
                }
            }
            for entry in messages.iter_mut().flat_map(|m| &mut m.entries) {
                if snapshot
                    .tasks
                    .iter()
                    .any(|task| task.id == entry.task && task.blocked == Some(StopReason::Revoked))
                {
                    entry.output = None;
                }
            }
        }
        tx.commit()?;
        Ok(messages)
    }
}
