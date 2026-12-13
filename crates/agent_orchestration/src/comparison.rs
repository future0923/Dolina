//! Host-only choice among independent answers to one question. Store only a
//! reference to the winning attempt. Outputs stay in the revocable inbox.
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

use crate::scheduler::Run;
use crate::store::{load, revoked};
use crate::{
    Access, Context, Delivery, Engine, Error, Outcome, Owner, Result, State, StopReason, Store,
    Ticket,
};

#[derive(Clone, PartialEq, Eq)]
pub struct Candidate {
    pub task: String,
    pub ticket: Ticket,
    pub agent: String,
    pub revision: u32,
    pub engine: Engine,
    pub model: String,
    pub output: String,
}

/// One complete, ordered set of successful answers from a settled report.
#[derive(Clone, PartialEq, Eq)]
pub struct Comparison {
    pub run: Uuid,
    pub version: u32,
    pub candidates: Vec<Candidate>,
    pub chosen: Option<Ticket>,
}

pub(crate) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS pending_choices(
            run TEXT PRIMARY KEY NOT NULL,
            version INTEGER NOT NULL,
            FOREIGN KEY(run,version) REFERENCES inbox(run,version)
        );
        CREATE TABLE IF NOT EXISTS choices(
            run TEXT PRIMARY KEY NOT NULL,
            version INTEGER NOT NULL,
            attempt TEXT NOT NULL,
            FOREIGN KEY(run, version) REFERENCES inbox(run, version)
        );",
    )?;
    Ok(())
}

pub(crate) fn check_question(run: &Run, ctx: &Context) -> Result<()> {
    let tasks = &run.plan.workflow.tasks;
    let first = tasks.first().ok_or(Error::State)?;
    if tasks.len() < 2
        || run.control.initial.is_some()
        || !first.input.iter().any(|key| key == "baseline")
        || ctx
            .inputs
            .get("baseline")
            .is_none_or(|v| v.trim().is_empty())
        || tasks.iter().any(|t| {
            !t.after.is_empty() || t.input != first.input || t.instructions != first.instructions
        })
    {
        return Err(Error::Invalid(
            "comparison requires one static question and baseline",
        ));
    }
    // Each original fingerprint includes a different role grant. Recheck each
    // against the *same* current input map instead of comparing grants directly.
    for (i, task) in tasks.iter().enumerate() {
        run.recheck(ctx, i)?;
        if ctx.routes[&task.agent].0.access != Access::InputOnly {
            return Err(Error::Unauthorized);
        }
    }
    Ok(())
}

fn current(db: &Connection, owner: &Owner, id: Uuid, ctx: &Context) -> Result<Comparison> {
    if revoked(db, &owner.key()?)? {
        return Err(Error::Unauthorized);
    }
    let run = load(db, owner, id)?;
    let status = &run.status;
    if status
        .tasks
        .iter()
        .any(|task| task.blocked == Some(StopReason::Revoked))
    {
        return Err(Error::Unauthorized);
    }
    // During a retry the previous report still exists, but the run is open.
    if status.stopped.is_some()
        || !matches!(status.outcome, Some(Outcome::Succeeded | Outcome::Partial))
    {
        return Err(Error::Stale);
    }
    check_question(&run, ctx)?;
    let (body, chosen_version, chosen_attempt): (String, Option<u32>, Option<String>) = db
        .query_row(
            "SELECT i.body,c.version,c.attempt FROM inbox i LEFT JOIN choices c ON c.run=i.run
             WHERE i.run=?1 AND i.version=?2",
            params![id.to_string(), status.version],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .ok_or(Error::Stale)?;
    if run.comparison
        && chosen_attempt.is_none()
        && !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pending_choices WHERE run=?1 AND version=?2)",
            params![id.to_string(), status.version],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Err(Error::Stale);
    }
    let report: Delivery = serde_json::from_str(&body)?;
    if report.run != id
        || report.version != status.version
        || Some(report.outcome) != status.outcome
        || report.entries.len() != status.tasks.len()
        || chosen_version.is_some_and(|v| v != status.version)
    {
        return Err(Error::Stale);
    }
    let mut candidates = Vec::new();
    for (entry, task) in report.entries.into_iter().zip(&status.tasks) {
        if entry.task != task.id || entry.state != task.state {
            return Err(Error::Stale);
        }
        if entry.state != State::Succeeded {
            continue;
        }
        let attempt = task.current().ok_or(Error::Stale)?;
        if attempt.ticket.run() != id
            || entry.attempt != Some(attempt.ticket.attempt())
            || attempt.state != State::Succeeded
            || entry.output != attempt.output
        {
            return Err(Error::Stale);
        }
        candidates.push(Candidate {
            task: entry.task,
            ticket: attempt.ticket,
            agent: task.agent.clone(),
            revision: task.revision,
            engine: task.engine,
            model: task.model.clone(),
            output: entry.output.ok_or(Error::Stale)?,
        });
    }
    if candidates.len() < 2 {
        return Err(Error::State);
    }
    let chosen = chosen_attempt
        .map(|value| {
            let id = Uuid::parse_str(&value).map_err(|_| Error::Stale)?;
            candidates
                .iter()
                .find(|c| c.ticket.attempt() == id)
                .map(|c| c.ticket)
                .ok_or(Error::Stale)
        })
        .transpose()?;
    Ok(Comparison {
        run: id,
        version: report.version,
        candidates,
        chosen,
    })
}

impl Store {
    /// Compare a settled, static input-only Bundle in declaration order.
    /// All tasks must have identical instructions and input names, including a
    /// nonempty `baseline` supplied by the host (e.g. an immutable snapshot ID).
    /// Pass current material and grants on every read. Do not cache revoked text.
    pub fn compare(&self, owner: &Owner, run: Uuid, ctx: &Context) -> Result<Comparison> {
        let tx = self.db.unchecked_transaction()?;
        let result = current(&tx, owner, run, ctx)?;
        tx.commit()?;
        Ok(result)
    }

    /// Explicit host decision only. Returns false for an exact replay. A
    /// subsequent report cannot inherit or replace a choice for this run.
    pub fn choose(
        &mut self,
        owner: &Owner,
        comparison: &Comparison,
        winner: Ticket,
        ctx: &Context,
    ) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let live = current(&tx, owner, comparison.run, ctx)?;
        if comparison.version != live.version
            || comparison.candidates != live.candidates
            || (comparison.chosen.is_some() && comparison.chosen != live.chosen)
            || !live.candidates.iter().any(|c| c.ticket == winner)
        {
            return Err(Error::Stale);
        }
        if let Some(prior) = live.chosen {
            return if prior == winner {
                Ok(false)
            } else {
                Err(Error::Conflict)
            };
        }
        tx.execute(
            "INSERT INTO choices(run,version,attempt) VALUES(?1,?2,?3)",
            params![
                live.run.to_string(),
                live.version,
                winner.attempt().to_string()
            ],
        )?;
        tx.execute(
            "DELETE FROM pending_choices WHERE run=?1",
            [live.run.to_string()],
        )?;
        tx.commit()?;
        Ok(true)
    }
}
