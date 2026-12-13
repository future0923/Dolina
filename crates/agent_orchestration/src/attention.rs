//! Read-only notifications for one parent turn. Only an explicit delivery
//! acknowledgement moves the cursor. Worker output stays in the scoped inbox.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

use crate::scheduler::Run;
use crate::{Error, Owner, Result, State, Store, Ticket};

/// Minimal handles for host actions. Read the snapshot for question details
/// and the inbox for result text, checking the owner again at that point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attention {
    Choose {
        run: Uuid,
        version: u32,
    },
    Question {
        ticket: Ticket,
        question: Uuid,
    },
    Awaiting {
        run: Uuid,
        task: String,
        question: Uuid,
        expires_ms: u64,
    },
    Uncertain {
        ticket: Ticket,
        task: String,
    },
    /// All selected tasks are terminal. The parent can append more work
    /// or seal the optional selection window to produce a delivery.
    Seal {
        run: Uuid,
        deadline_ms: u64,
    },
    /// A send was authorized. Reconcile external receipt before acknowledging.
    ReconcileParent {
        run: Uuid,
        version: u32,
        id: Uuid,
    },
    Delivery {
        run: Uuid,
        version: u32,
    },
}

pub(crate) fn init(db: &Connection) -> Result<()> {
    // Run IDs are globally unique and immutable. A cursor can only point at
    // an actual version of this same run.
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS inbox_cursor(
            run TEXT PRIMARY KEY NOT NULL,
            version INTEGER NOT NULL CHECK(version > 0),
            FOREIGN KEY(run, version) REFERENCES inbox(run, version)
        );",
    )?;
    Ok(())
}

fn collect_actions(mut run: Run, now: u64, out: &mut Vec<Attention>) -> Result<()> {
    // Project elapsed deadlines locally. Only tick/update may change the
    // stored snapshot or produce new deliveries.
    run.advance(now);
    let status = run.status;
    for task in &status.tasks {
        match task.state {
            State::Awaiting => {
                let question = task.question.as_ref().ok_or(Error::Invalid("question"))?;
                out.push(Attention::Awaiting {
                    run: status.run,
                    task: task.id.clone(),
                    question: question.id,
                    expires_ms: question.expires_ms,
                });
            }
            State::Uncertain => {
                let attempt = task.current().ok_or(Error::Invalid("attempt"))?;
                if attempt.ticket.run() != status.run {
                    return Err(Error::Invalid("attempt identity"));
                }
                out.push(Attention::Uncertain {
                    ticket: attempt.ticket,
                    task: task.id.clone(),
                });
            }
            _ => {}
        }
    }
    if status.accepting && status.tasks.iter().all(|t| t.state.terminal()) {
        out.push(Attention::Seal {
            run: status.run,
            deadline_ms: status.deadline_ms,
        });
    }
    Ok(())
}

impl Store {
    /// A consistent snapshot of current actions, then unacknowledged reports
    /// in run creation and version order. A revoked turn sees no notifications.
    pub fn attention(&self, owner: &Owner, now: u64) -> Result<Vec<Attention>> {
        let key = owner.key()?;
        let tx = self.db.unchecked_transaction()?;
        let mut items = Vec::new();
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM revoked_turns WHERE owner=?1)",
            [&key],
            |row| row.get::<_, bool>(0),
        )? {
            return Ok(items);
        }
        {
            // Completed runs may have large result histories. Only return
            // bodies of open runs, including those reopened by an explicit retry.
            let mut stmt = tx.prepare(
                "SELECT run, body FROM runs
                 WHERE owner=?1 AND json_extract(body,'$.status.outcome') IS NULL
                 ORDER BY rowid",
            )?;
            let mut rows = stmt.query([&key])?;
            while let Some(row) = rows.next()? {
                let run: Run = serde_json::from_str(&row.get::<_, String>(1)?)?;
                if row.get::<_, String>(0)? != run.status.run.to_string() {
                    return Err(Error::Invalid("run identity"));
                }
                collect_actions(run, now, &mut items)?;
            }
        }
        {
            let mut stmt = tx.prepare(
                "SELECT i.run, i.version, p.version IS NOT NULL, s.id FROM runs r
                 JOIN inbox i ON i.run=r.run
                 LEFT JOIN pending_choices p ON p.run=i.run AND p.version=i.version
                 LEFT JOIN inbox_cursor c ON c.run=r.run
                 LEFT JOIN parent_sends s ON s.run=i.run AND s.version=i.version AND s.state='pending'
                 WHERE r.owner=?1 AND i.version>COALESCE(c.version,0)
                 ORDER BY r.rowid, i.version",
            )?;
            let mut rows = stmt.query([&key])?;
            while let Some(row) = rows.next()? {
                let run = Uuid::parse_str(&row.get::<_, String>(0)?)
                    .map_err(|_| Error::Invalid("run id"))?;
                let version = row.get(1)?;
                items.push(if let Some(raw) = row.get::<_, Option<String>>(3)? {
                    let id = Uuid::parse_str(&raw).map_err(|_| Error::Stale)?;
                    Attention::ReconcileParent { run, version, id }
                } else if row.get::<_, bool>(2)? {
                    Attention::Choose { run, version }
                } else {
                    Attention::Delivery { run, version }
                });
            }
        }
        items.extend(crate::progress::pending(&tx, owner, now)?);
        tx.commit()?;
        Ok(items)
    }

    /// Short blocking wait on a dedicated host thread. Compare the durable
    /// action list, not the count of events. Ordinary progress and other
    /// parents' updates never wake the coordinator. No transaction is held
    /// while sleeping. A timeout returns None without consuming any report.
    pub fn wait_for_attention(
        &self,
        owner: &Owner,
        seen: &[Attention],
        timeout: std::time::Duration,
        now: impl Fn() -> u64,
    ) -> Result<Option<Vec<Attention>>> {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let mut previous = None;
        let mut last_check = start;
        loop {
            // Read the version first to avoid missing a commit between
            // receiving our snapshot and beginning to wait for changes.
            let version = self
                .db
                .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))?;
            let remaining = timeout.saturating_sub(start.elapsed());
            if previous != Some(version)
                || remaining.is_zero()
                || last_check.elapsed() >= Duration::from_millis(250)
            {
                let items = self.attention(owner, now())?;
                if items != seen {
                    return Ok(Some(items));
                }
                previous = Some(version);
                last_check = Instant::now();
            }
            if remaining.is_zero() {
                return Ok(None);
            }
            std::thread::sleep(remaining.min(Duration::from_millis(40)));
        }
    }

    /// Acknowledge one delivered version, in order. Returns false for an
    /// already acknowledged version. Never consumes or modifies inbox bodies.
    pub fn acknowledge(&mut self, owner: &Owner, run: Uuid, version: u32) -> Result<bool> {
        // Lock before checking the cursor so racing windows cannot both win
        // or move it backwards, and revocation cannot interleave with the write.
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = advance_cursor(&tx, owner, run, version)?;
        tx.commit()?;
        Ok(changed)
    }
}

pub(crate) fn advance_cursor(
    tx: &Connection,
    owner: &Owner,
    run: Uuid,
    version: u32,
) -> Result<bool> {
    let key = owner.key()?;
    let id = run.to_string();
    let (cursor, exists): (u32, bool) = tx
            .query_row(
                "SELECT COALESCE(c.version,0),
                    EXISTS(SELECT 1 FROM inbox i WHERE i.run=r.run AND i.version=?3
                    AND NOT EXISTS(SELECT 1 FROM pending_choices p WHERE p.run=i.run AND p.version=i.version)
                    AND NOT EXISTS(SELECT 1 FROM parent_sends s WHERE s.run=i.run AND s.version=i.version AND s.state='pending'))
             FROM runs r LEFT JOIN inbox_cursor c ON c.run=r.run
             WHERE r.owner=?1 AND r.run=?2
               AND NOT EXISTS(SELECT 1 FROM revoked_turns WHERE owner=r.owner)",
                params![key, id, version],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or(Error::NotFound)?;
    if !exists || version == 0 || version > cursor.saturating_add(1) {
        return Err(Error::State);
    }
    if version <= cursor {
        return Ok(false);
    }
    tx.execute(
        "INSERT INTO inbox_cursor(run,version) VALUES (?1,?2)
             ON CONFLICT(run) DO UPDATE SET version=excluded.version",
        params![id, version],
    )?;
    Ok(true)
}
