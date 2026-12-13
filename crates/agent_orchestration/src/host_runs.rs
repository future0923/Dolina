//! Run records a host keeps in the same private database as the queue, so
//! one file holds the runs, their attempts and the shared capacity. The body
//! is host JSON that the library stores but never interprets. A record and
//! the lease observations it implies are saved in one write transaction.
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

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
         CREATE INDEX IF NOT EXISTS host_runs_by_project ON host_runs(project, created);
         CREATE TABLE IF NOT EXISTS host_reports(
            run TEXT NOT NULL REFERENCES host_runs(id) ON DELETE CASCADE,
            version INTEGER NOT NULL CHECK(version>0),
            digest BLOB NOT NULL,
            state TEXT NOT NULL CHECK(state IN ('ready','pending','received','replaced')),
            PRIMARY KEY(run, version)
         );",
    )?;
    Ok(())
}

/// Where one version of a run's result stands on its way to the parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostReportState {
    /// Waiting for the parent conversation.
    Ready,
    /// Handed to the parent's next message. Possibly sent: never send again
    /// on this row alone, confirm or return it after checking.
    Pending,
    /// Sent with a message the parent accepted.
    Received,
    /// A newer version superseded it before it left.
    Replaced,
}

impl HostReportState {
    fn name(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Pending => "pending",
            Self::Received => "received",
            Self::Replaced => "replaced",
        }
    }

    fn parse(name: &str) -> Result<Self> {
        Ok(match name {
            "ready" => Self::Ready,
            "pending" => Self::Pending,
            "received" => Self::Received,
            "replaced" => Self::Replaced,
            _ => return Err(Error::Invalid("host report state")),
        })
    }
}

/// One version of a run's result. Only a digest is kept: the host rebuilds
/// the text from its own record and checks it against this digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostReport {
    pub run: String,
    pub version: u32,
    pub digest: [u8; 32],
    pub state: HostReportState,
}

impl HostReport {
    pub fn matches(&self, text: &str) -> bool {
        self.digest == digest(text)
    }
}

/// Moves for a report the host handed to, or took back from, the parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostReportMove {
    /// Ready to pending, right before the text joins the parent's message.
    Attach,
    /// Pending to received, once the parent accepted that message.
    Confirm,
    /// Pending to ready, when the message was certainly not sent.
    Return,
}

fn digest(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

fn bound(db: &Connection, key: &str, run: &str) -> Result<()> {
    let owner: Option<String> = db
        .query_row("SELECT owner FROM host_runs WHERE id=?1", [run], |r| {
            r.get(0)
        })
        .optional()?;
    match owner {
        None => Err(Error::NotFound),
        Some(owner) if owner != key => Err(Error::NotFound),
        Some(_) => Ok(()),
    }
}

fn holding(db: &Connection, owner: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_leases WHERE owner=?1 AND holding=1)",
        [owner],
        |r| r.get(0),
    )?)
}

fn undelivered(db: &Connection, run: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM host_reports WHERE run=?1 AND state IN ('ready','pending'))",
        [run],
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
                if holding(&tx, &owner)? || undelivered(&tx, &id)? {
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

    /// Post the run's current result. The same text is a no-op. New text
    /// becomes the next version, and earlier versions still waiting are
    /// replaced, so the parent only ever gets the latest one.
    pub fn post_host_report(&mut self, owner: &Owner, run: &str, text: &str) -> Result<HostReport> {
        let key = owner.key()?;
        let digest = digest(text);
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        bound(&tx, &key, run)?;
        let latest: Option<(u32, Vec<u8>, String)> = tx
            .query_row(
                "SELECT version,digest,state FROM host_reports WHERE run=?1 ORDER BY version DESC LIMIT 1",
                [run],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((version, ref old, ref state)) = latest
            && old.as_slice() == digest.as_slice()
        {
            let report = HostReport {
                run: run.into(),
                version,
                digest,
                state: HostReportState::parse(state)?,
            };
            tx.commit()?;
            return Ok(report);
        }
        let version = latest.map_or(1, |(version, ..)| version + 1);
        tx.execute(
            "UPDATE host_reports SET state='replaced' WHERE run=?1 AND state='ready'",
            [run],
        )?;
        tx.execute(
            "INSERT INTO host_reports(run,version,digest,state) VALUES(?1,?2,?3,'ready')",
            params![run, version, digest.as_slice()],
        )?;
        tx.commit()?;
        Ok(HostReport {
            run: run.into(),
            version,
            digest,
            state: HostReportState::Ready,
        })
    }

    /// Every version for runs of this owner, oldest first.
    pub fn host_reports(&self, owner: &Owner) -> Result<Vec<HostReport>> {
        let key = owner.key()?;
        let mut stmt = self.db.prepare(
            "SELECT r.run,r.version,r.digest,r.state FROM host_reports r
             JOIN host_runs h ON h.id=r.run WHERE h.owner=?1 ORDER BY r.run, r.version",
        )?;
        let rows = stmt.query_map([key], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, u32>(1)?,
                r.get::<_, Vec<u8>>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        rows.map(|row| {
            let (run, version, bytes, state) = row?;
            let digest = <[u8; 32]>::try_from(bytes.as_slice())
                .map_err(|_| Error::Invalid("host report digest"))?;
            Ok(HostReport {
                run,
                version,
                digest,
                state: HostReportState::parse(&state)?,
            })
        })
        .collect()
    }

    /// Apply one move to one version. The text must still match what was
    /// posted, so a report that changed meanwhile is never confirmed.
    pub fn move_host_report(
        &mut self,
        owner: &Owner,
        run: &str,
        version: u32,
        text: &str,
        step: HostReportMove,
    ) -> Result<HostReportState> {
        let key = owner.key()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        bound(&tx, &key, run)?;
        let (bytes, state): (Vec<u8>, String) = tx
            .query_row(
                "SELECT digest,state FROM host_reports WHERE run=?1 AND version=?2",
                params![run, version],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        if bytes.as_slice() != digest(text).as_slice() {
            return Err(Error::Conflict);
        }
        let newer: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM host_reports WHERE run=?1 AND version>?2)",
            params![run, version],
            |r| r.get(0),
        )?;
        let next = match (HostReportState::parse(&state)?, step) {
            (HostReportState::Ready, HostReportMove::Attach) => HostReportState::Pending,
            (HostReportState::Pending, HostReportMove::Confirm) => HostReportState::Received,
            // Taken back after a newer version arrived: only the newer one goes.
            (HostReportState::Pending, HostReportMove::Return) if newer => {
                HostReportState::Replaced
            }
            (HostReportState::Pending, HostReportMove::Return) => HostReportState::Ready,
            _ => return Err(Error::State),
        };
        tx.execute(
            "UPDATE host_reports SET state=?3 WHERE run=?1 AND version=?2",
            params![run, version, next.name()],
        )?;
        tx.commit()?;
        Ok(next)
    }
}
