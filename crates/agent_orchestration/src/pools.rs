//! Host-assigned resource pools. Each ready task queues for all its resources
//! in a single transaction. It acquires all of them with the worker slot, or
//! none. Database order is shared by all connections, even after a restart.
use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, params};
use uuid::Uuid;

use crate::{Error, Owner, Result, Store, scheduler::Run, valid_id};

pub type ResourcePools = BTreeMap<String, BTreeSet<String>>;

pub(crate) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS resource_pools (
            name TEXT PRIMARY KEY, capacity INTEGER NOT NULL CHECK(capacity >= 0)
         );
         CREATE TABLE IF NOT EXISTS pool_queue (
            sequence INTEGER PRIMARY KEY AUTOINCREMENT,
            run TEXT NOT NULL REFERENCES runs(run), task TEXT NOT NULL,
            name TEXT NOT NULL REFERENCES resource_pools(name),
            held INTEGER NOT NULL, expires INTEGER NOT NULL,
            UNIQUE(run,task,name)
         );
         CREATE INDEX IF NOT EXISTS queue_by_pool ON pool_queue(name,sequence);",
    )?;
    Ok(())
}

impl crate::Context {
    pub(crate) fn check_pool_targets(
        &self,
        base: &crate::Bundle,
        optional: &[crate::Task],
    ) -> Result<()> {
        if self.pools.keys().any(|id| {
            !base
                .workflow
                .tasks
                .iter()
                .chain(optional)
                .any(|t| &t.id == id)
        }) {
            return Err(Error::Invalid("unknown resource target"));
        }
        Ok(())
    }
}

pub(crate) fn validate(db: &Connection, run: &Run) -> Result<()> {
    let mut stmt = db.prepare("SELECT EXISTS(SELECT 1 FROM resource_pools WHERE name=?1)")?;
    for names in run.pools.values() {
        if names.is_empty() {
            return Err(Error::Invalid("empty resource set"));
        }
        for name in names {
            if !stmt.query_row([name], |row| row.get::<_, bool>(0))? {
                return Err(Error::Invalid("unknown resource pool"));
            }
        }
    }
    Ok(())
}

pub(crate) fn sync(db: &Connection, run: &Run) -> Result<()> {
    if run.pools.is_empty() {
        return Ok(());
    }
    let id = run.status.run.to_string();
    for (index, task) in run.status.tasks.iter().enumerate() {
        let Some(names) = run.pools.get(&task.id) else {
            continue;
        };
        let held = task.state.holds_slot();
        let ready = run.ready(index);
        if !held {
            // A fresh iteration or retry goes to the back. Keep the ordinal
            // of a waiting task stable when unrelated activity is persisted.
            db.execute(
                "DELETE FROM pool_queue WHERE run=?1 AND task=?2 AND (held=1 OR ?3=0)",
                params![id, task.id, ready],
            )?;
        }
        if !ready && !held {
            continue;
        }
        let expiry = task
            .question
            .as_ref()
            .map_or(run.status.deadline_ms, |q| q.expires_ms);
        for name in names {
            db.execute("INSERT INTO pool_queue(run,task,name,held,expires) VALUES(?1,?2,?3,?4,?5)
                ON CONFLICT(run,task,name) DO UPDATE SET held=excluded.held, expires=excluded.expires",
                params![id,task.id,name,held,expiry.min(i64::MAX as u64)])?;
        }
    }
    Ok(())
}

/// Count active holders regardless of their deadline until confirmed exit.
/// Earlier waiting positions reserve priority, even across different engines.
pub(crate) fn blocked(db: &Connection, run: &Run, now: u64) -> Result<ResourcePools> {
    if run.pools.is_empty() {
        return Ok(ResourcePools::new());
    }
    let (blocked, seen) = positions(db, &run.status.run.to_string(), now.max(run.last_ms))?;
    // A missing queue row is never permission to use a scarce resource.
    for (index, task) in run.status.tasks.iter().enumerate() {
        if run.ready(index) && seen.get(&task.id) != run.pools.get(&task.id) {
            return Err(Error::Invalid("resource queue"));
        }
    }
    Ok(blocked)
}

// Shared by fair arbitration and the final reservation. Neither needs to
// deserialize a different parent's plan, approvals or results.
pub(crate) fn positions(
    db: &Connection,
    id: &str,
    now: u64,
) -> Result<(ResourcePools, ResourcePools)> {
    let mut blocked = ResourcePools::new();
    let mut stmt = db.prepare(
        "SELECT q.task, q.name, p.capacity,
          (SELECT COUNT(*) FROM pool_queue other WHERE other.name=q.name
             AND (other.held=1 OR (other.sequence<q.sequence AND other.expires>?2
                   AND NOT EXISTS(SELECT 1 FROM runs r JOIN execution_budgets b ON b.owner=r.owner
                                  WHERE r.run=other.run AND b.remaining<b.ceiling))))
         FROM pool_queue q JOIN resource_pools p ON p.name=q.name
         WHERE q.run=?1 AND q.held=0",
    )?;
    let mut rows = stmt.query(params![id, now.min(i64::MAX as u64)])?;
    let mut seen = ResourcePools::new();
    while let Some(row) = rows.next()? {
        let task: String = row.get(0)?;
        let name: String = row.get(1)?;
        seen.entry(task.clone()).or_default().insert(name.clone());
        if row.get::<_, u64>(3)? >= row.get::<_, u64>(2)? {
            blocked.entry(task).or_default().insert(name);
        }
    }
    Ok((blocked, seen))
}

impl Store {
    /// A capacity of zero pauses new admissions. Running work is not preempted.
    pub fn set_pool_limit(&mut self, name: &str, limit: u32) -> Result<()> {
        if !valid_id(name) {
            return Err(Error::Invalid("resource pool"));
        }
        self.db.execute(
            "INSERT INTO resource_pools(name,capacity) VALUES(?1,?2)
             ON CONFLICT(name) DO UPDATE SET capacity=excluded.capacity",
            params![name, limit],
        )?;
        Ok(())
    }
    /// Only this parent's blocked task IDs and pool names. No peer identities.
    pub fn waiting_resources(&self, owner: &Owner, id: Uuid, now: u64) -> Result<ResourcePools> {
        let tx = self.db.unchecked_transaction()?;
        let mut run = crate::store::load(&tx, owner, id)?;
        if crate::store::revoked(&tx, &owner.key()?)? {
            return Err(Error::NotFound);
        }
        run.advance(now);
        let mut waits = blocked(&tx, &run, now)?;
        for (index, t) in run.status.tasks.iter().enumerate() {
            if !run.ready(index) {
                waits.remove(&t.id);
            }
        }
        tx.commit()?;
        Ok(waits)
    }
}
