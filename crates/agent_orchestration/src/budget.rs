//! Opt-in spending ledger for child attempts. All amounts are integer
//! millionths of a US dollar. Only the host supplies ceilings and receipts.
//! Reservations survive timeouts, crashes, retries and revocation.
use crate::{Dispatch, Error, Owner, Result, Store, Ticket, store};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecutionBudget {
    pub limit_microusd: u64,
    pub per_attempt_microusd: u64,
    pub held_microusd: u64,
    pub billed_microusd: u64,
    pub available_microusd: u64,
}

impl ExecutionBudget {
    pub fn affordable_attempts(self) -> usize {
        usize::try_from(
            self.available_microusd
                .checked_div(self.per_attempt_microusd)
                .unwrap_or(0),
        )
        .unwrap_or(usize::MAX)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChargeState {
    Held,
    Unsent,
    Billed { actual_microusd: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttemptCharge {
    pub ticket: Ticket,
    pub ceiling_microusd: u64,
    pub state: ChargeState,
}

pub(crate) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS execution_budgets(
            owner TEXT PRIMARY KEY, cap INTEGER NOT NULL CHECK(cap>=0),
            ceiling INTEGER NOT NULL CHECK(ceiling>0),
            held INTEGER NOT NULL DEFAULT 0 CHECK(held>=0),
            billed INTEGER NOT NULL DEFAULT 0 CHECK(billed>=0),
            remaining INTEGER GENERATED ALWAYS AS (max(0,max(0,cap-billed)-held)) STORED
         ) STRICT;
         CREATE TABLE IF NOT EXISTS attempt_charges(
            attempt TEXT PRIMARY KEY, run TEXT NOT NULL REFERENCES runs(run),
            owner TEXT NOT NULL REFERENCES execution_budgets(owner),
            ceiling INTEGER NOT NULL CHECK(ceiling>0),
            actual INTEGER CHECK(actual>=0), receipt TEXT UNIQUE,
            CHECK((actual IS NULL AND receipt IS NULL) OR
                  (actual IS NOT NULL AND (receipt IS NOT NULL OR actual=0)))
         ) STRICT;
         CREATE INDEX IF NOT EXISTS charges_by_run ON attempt_charges(run);",
    )?;
    Ok(())
}

pub(crate) fn balance(db: &Connection, owner: &str) -> Result<Option<ExecutionBudget>> {
    Ok(db
        .query_row(
            "SELECT cap,ceiling,held,billed,remaining FROM execution_budgets WHERE owner=?1",
            [owner],
            |r| {
                Ok(ExecutionBudget {
                    limit_microusd: r.get(0)?,
                    per_attempt_microusd: r.get(1)?,
                    held_microusd: r.get(2)?,
                    billed_microusd: r.get(3)?,
                    available_microusd: r.get(4)?,
                })
            },
        )
        .optional()?)
}

/// Called within the slot transaction. A failed batch commits neither its
/// budget holds nor any partially constructed attempt.
pub(crate) fn hold(db: &Connection, key: &str, jobs: &mut [Dispatch]) -> Result<()> {
    if jobs.is_empty() {
        return Ok(());
    }
    let Some(account) = balance(db, key)? else {
        return Ok(());
    };
    if account.affordable_attempts() < jobs.len() {
        return Err(Error::Budget);
    }
    let ceiling = account.per_attempt_microusd;
    let total = ceiling * jobs.len() as u64;
    if db.execute(
        "UPDATE execution_budgets SET held=held+?2 WHERE owner=?1 AND remaining>=?2",
        params![key, total],
    )? != 1
    {
        return Err(Error::Budget);
    }
    for job in jobs {
        db.execute(
            "INSERT INTO attempt_charges(attempt,run,owner,ceiling) VALUES(?1,?2,?3,?4)",
            params![
                job.ticket.attempt().to_string(),
                job.ticket.run().to_string(),
                key,
                ceiling
            ],
        )?;
        job.cost_ceiling = Some(ceiling);
    }
    Ok(())
}

// The public ticket may be replaced by callers. The actual ledger and
// the private dispatch ceiling must still describe the same attempt.
pub(crate) fn verify(db: &Connection, job: &Dispatch) -> Result<()> {
    let held: Option<u64> = db
        .query_row(
            "SELECT ceiling FROM attempt_charges WHERE attempt=?1 AND actual IS NULL",
            [job.ticket.attempt().to_string()],
            |r| r.get(0),
        )
        .optional()?;
    if held != job.cost_ceiling {
        return Err(Error::Budget);
    }
    Ok(())
}

pub(crate) fn confirm_unsent(db: &Connection, ticket: Ticket) -> Result<()> {
    let key = ticket.attempt().to_string();
    // Called only after Run::discard_unsent proved this ticket was never admitted.
    if db.execute(
        "UPDATE attempt_charges SET actual=0 WHERE attempt=?1 AND actual IS NULL",
        [&key],
    )? == 1
    {
        db.execute(
            "UPDATE execution_budgets SET held=held-ceiling
            WHERE owner=(SELECT owner FROM attempt_charges WHERE attempt=?1)",
            [&key],
        )?;
    }
    Ok(())
}

fn amount(value: u64) -> Result<()> {
    if value > i64::MAX as u64 {
        return Err(Error::Invalid("cost amount"));
    }
    Ok(())
}

impl Store {
    /// Install before the first child run of this parent turn. A replay
    /// cannot reset the ledger, reduce earlier holds or change the ceiling.
    pub fn set_execution_budget(
        &mut self,
        owner: &Owner,
        limit_microusd: u64,
        per_attempt_microusd: u64,
    ) -> Result<()> {
        amount(limit_microusd)?;
        amount(per_attempt_microusd)?;
        if per_attempt_microusd == 0 {
            return Err(Error::Invalid("cost ceiling"));
        }
        let key = owner.key()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if store::revoked(&tx, &key)? {
            return Err(Error::Unauthorized);
        }
        if let Some(old) = balance(&tx, &key)? {
            if per_attempt_microusd != old.per_attempt_microusd
                || limit_microusd != old.limit_microusd
            {
                return Err(Error::Conflict);
            }
        } else {
            if tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM runs WHERE owner=?1)",
                [&key],
                |r| r.get::<_, bool>(0),
            )? {
                return Err(Error::State);
            }
            tx.execute(
                "INSERT INTO execution_budgets(owner,cap,ceiling) VALUES(?1,?2,?3)",
                params![key, limit_microusd, per_attempt_microusd],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Trusted host action with an absolute new cap, never a replayable delta.
    pub fn raise_execution_budget(&mut self, owner: &Owner, limit_microusd: u64) -> Result<()> {
        amount(limit_microusd)?;
        let key = owner.key()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if store::revoked(&tx, &key)? {
            return Err(Error::Unauthorized);
        }
        if tx.execute(
            "UPDATE execution_budgets SET cap=?2 WHERE owner=?1 AND cap<=?2",
            params![key, limit_microusd],
        )? != 1
        {
            return Err(Error::State);
        }
        tx.commit()?;
        Ok(())
    }

    pub fn execution_budget(&self, owner: &Owner) -> Result<Option<ExecutionBudget>> {
        balance(&self.db, &owner.key()?)
    }

    /// Query held tickets even after a retry or revocation. Receipt identifiers
    /// and any other parent's expenses are never returned by this method.
    pub fn attempt_charges(&self, owner: &Owner, run: Uuid) -> Result<Vec<AttemptCharge>> {
        let mut stmt = self.db.prepare(
            "SELECT attempt,ceiling,actual,receipt IS NOT NULL FROM attempt_charges
            WHERE owner=?1 AND run=?2 ORDER BY rowid",
        )?;
        let mut rows = stmt.query(params![owner.key()?, run.to_string()])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let attempt = Uuid::parse_str(&row.get::<_, String>(0)?)
                .map_err(|_| Error::Invalid("attempt id"))?;
            let state = match row.get::<_, Option<u64>>(2)? {
                None => ChargeState::Held,
                Some(0) if !row.get::<_, bool>(3)? => ChargeState::Unsent,
                Some(actual_microusd) => ChargeState::Billed { actual_microusd },
            };
            out.push(AttemptCharge {
                ticket: Ticket { run, attempt },
                ceiling_microusd: row.get(1)?,
                state,
            });
        }
        Ok(out)
    }

    /// Record the authoritative final amount after a confirmed exit, even
    /// if it exceeds the quoted ceiling. A provider overage must stay visible.
    /// The opaque receipt UUID is a stable, host-authenticated billing event.
    /// Exact replay is harmless. Never accept an amount from model text.
    pub fn settle_charge(
        &mut self,
        owner: &Owner,
        ticket: Ticket,
        receipt: Uuid,
        actual_microusd: u64,
    ) -> Result<bool> {
        amount(actual_microusd)?;
        if receipt.is_nil() {
            return Err(Error::Invalid("receipt"));
        }
        let key = owner.key()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let run = store::load(&tx, owner, ticket.run())?;
        let attempt = run
            .status
            .tasks
            .iter()
            .flat_map(|t| &t.attempts)
            .find(|a| a.ticket == ticket)
            .ok_or(Error::NotFound)?;
        if !attempt.state.terminal() || attempt.finished_ms.is_none() {
            return Err(Error::State);
        }
        let id = ticket.attempt().to_string();
        let receipt = receipt.to_string();
        let (ceiling,actual,prior):(u64,Option<u64>,Option<String>)=tx.query_row(
            "SELECT ceiling,actual,receipt FROM attempt_charges WHERE owner=?1 AND run=?2 AND attempt=?3",
            params![key,ticket.run().to_string(),id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))
        ).optional()?.ok_or(Error::NotFound)?;
        if let Some(old) = actual {
            return if old == actual_microusd && prior.as_ref() == Some(&receipt) {
                Ok(false)
            } else {
                Err(Error::Conflict)
            };
        }
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM attempt_charges WHERE receipt=?1)",
            [&receipt],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(Error::Conflict);
        }
        let account = balance(&tx, &key)?.ok_or(Error::State)?;
        let billed = account
            .billed_microusd
            .checked_add(actual_microusd)
            .ok_or(Error::Invalid("cost total"))?;
        amount(billed)?;
        tx.execute(
            "UPDATE attempt_charges SET receipt=?2,actual=?3 WHERE attempt=?1",
            params![id, receipt, actual_microusd],
        )?;
        tx.execute(
            "UPDATE execution_budgets SET held=held-?2,billed=?3 WHERE owner=?1",
            params![key, ceiling, billed],
        )?;
        tx.commit()?;
        Ok(true)
    }
}
