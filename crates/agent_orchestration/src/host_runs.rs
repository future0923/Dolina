//! Run records a host keeps in the same private database as the queue, so
//! one file holds the runs, their attempts and the shared capacity. The body
//! is host JSON that the library stores but never interprets. A record and
//! the lease observations it implies are saved in one write transaction.
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::session_capacity::{SessionEvent, SessionTicket, change_in, observe};
use crate::{Error, Owner, Result, Store};

/// Upper bound for one record, which may carry several accepted answers.
pub const HOST_RUN_MAX: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRun {
    /// Fixed for the life of the record. Its leases use the same owner.
    pub owner: Owner,
    pub id: String,
    /// Host milliseconds, used for listing and pruning order.
    pub created: u64,
    /// Finished. Only finished records are pruned.
    pub over: bool,
    pub body: String,
}

pub(crate) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS host_runs(
            id TEXT PRIMARY KEY, owner TEXT NOT NULL, project TEXT NOT NULL,
            created INTEGER NOT NULL, over INTEGER NOT NULL, body TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS host_runs_by_project ON host_runs(project, created);",
    )?;
    Ok(())
}

fn holding(db: &Connection, owner: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_leases WHERE owner=?1 AND holding=1)",
        [owner],
        |r| r.get(0),
    )?)
}

impl Store {
    /// Insert or replace a record, then apply `events` to leases of the same
    /// owner. Nothing is saved when any part fails. An id stays bound to the
    /// owner that first saved it.
    pub fn save_host_run(
        &mut self,
        run: &HostRun,
        events: &[(SessionTicket, SessionEvent)],
    ) -> Result<()> {
        if run.id.trim().is_empty() || run.id.len() > 256 || run.id.chars().any(char::is_control) {
            return Err(Error::Invalid("host run id"));
        }
        if run.body.len() > HOST_RUN_MAX {
            return Err(Error::Invalid("host run size"));
        }
        let created = i64::try_from(run.created).map_err(|_| Error::Invalid("host run time"))?;
        let key = run.owner.key()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let bound: Option<String> = tx
            .query_row("SELECT owner FROM host_runs WHERE id=?1", [&run.id], |r| {
                r.get(0)
            })
            .optional()?;
        if bound.is_some_and(|bound| bound != key) {
            return Err(Error::Conflict);
        }
        tx.execute(
            "INSERT INTO host_runs(id,owner,project,created,over,body) VALUES(?1,?2,?3,?4,?5,?6)
             ON CONFLICT(id) DO UPDATE SET over=excluded.over, body=excluded.body",
            params![run.id, key, run.owner.project, created, run.over, run.body],
        )?;
        for &(ticket, event) in events {
            change_in(&tx, &key, ticket, |db, lease| {
                observe(db, lease, ticket, event)
            })?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Trusted host inventory, oldest first. `None` lists every project, for
    /// a host that shows all of its runs in one place.
    pub fn host_runs(&self, project: Option<&str>) -> Result<Vec<HostRun>> {
        let mut stmt = self.db.prepare(
            "SELECT id,owner,created,over,body FROM host_runs
             WHERE ?1 IS NULL OR project=?1 ORDER BY created, rowid",
        )?;
        let rows = stmt.query_map([project], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, bool>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        rows.map(|row| {
            let (id, owner, created, over, body) = row?;
            Ok(HostRun {
                owner: serde_json::from_str(&owner)?,
                id,
                created: u64::try_from(created).map_err(|_| Error::Invalid("host run time"))?,
                over,
                body,
            })
        })
        .collect()
    }

    /// Keep at most `keep` records by dropping the oldest finished ones. A
    /// record whose owner still holds a lease stays, whatever its age. Its
    /// exited leases go with it. Returns the ids of removed records.
    pub fn prune_host_runs(&mut self, keep: usize) -> Result<Vec<String>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let total: usize = tx.query_row("SELECT count(*) FROM host_runs", [], |r| r.get(0))?;
        let mut extra = total.saturating_sub(keep);
        let mut removed = vec![];
        if extra > 0 {
            let old: Vec<(String, String)> = tx
                .prepare("SELECT id,owner FROM host_runs WHERE over=1 ORDER BY created, rowid")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (id, owner) in old {
                if extra == 0 {
                    break;
                }
                if holding(&tx, &owner)? {
                    continue;
                }
                tx.execute("DELETE FROM host_runs WHERE id=?1", [&id])?;
                tx.execute(
                    "DELETE FROM session_leases WHERE owner=?1 AND holding=0
                     AND id NOT IN (SELECT session FROM fair_runs WHERE session IS NOT NULL)",
                    [&owner],
                )?;
                extra -= 1;
                removed.push(id);
            }
        }
        tx.commit()?;
        Ok(removed)
    }
}
