//! Expiring scheduling intent, separate from durable execution slots. All
//! writers arbitrate inside the same IMMEDIATE transaction as reservation.
//! A projection never launches work or changes the order of another parent.
use std::collections::{BTreeMap, VecDeque};

use rusqlite::{Connection, params};
use uuid::Uuid;

use crate::{
    Context, Dispatch, Engine, Error, Limits, Owner, Result, SessionLease, SessionTicket, Store,
    pools, scheduler::Run, store,
};

/// Only an explicit host heartbeat renews a wait. Never applied to a worker.
pub const QUEUE_LEASE_MS: u64 = 15_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueState {
    /// A snapshot of this instant, not a reservation or permission to send.
    Next,
    Resource,
    TeamLimit,
    GlobalLimit,
    EngineLimit,
    WaitingTurn,
    Budget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueEntry {
    pub expires_ms: u64,
    pub state: QueueState,
}

pub(crate) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS fair_owners(
            position INTEGER PRIMARY KEY, owner TEXT NOT NULL UNIQUE, served INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS fair_runs(
            position INTEGER PRIMARY KEY, workflow TEXT REFERENCES runs(run),
            session TEXT REFERENCES session_leases(id), generation INTEGER,
            run TEXT GENERATED ALWAYS AS (
                coalesce(workflow,'resume:' || session || ':' || generation)
            ) STORED NOT NULL UNIQUE,
            owner TEXT NOT NULL REFERENCES fair_owners(owner), parallel INTEGER NOT NULL,
            served INTEGER NOT NULL,
            CHECK ((workflow IS NULL) != (session IS NULL)),
            CHECK ((session IS NULL) = (generation IS NULL))
         );
         CREATE INDEX IF NOT EXISTS fair_siblings ON fair_runs(owner,position);
         CREATE TABLE IF NOT EXISTS fair_tasks(
            run TEXT NOT NULL REFERENCES fair_runs(run) ON DELETE CASCADE,
            task TEXT NOT NULL, ordinal INTEGER NOT NULL, engine TEXT NOT NULL,
            pooled INTEGER NOT NULL, expires INTEGER NOT NULL,
            PRIMARY KEY(run,task)
         );
         CREATE INDEX IF NOT EXISTS fair_expiry ON fair_tasks(expires);",
    )?;
    Ok(())
}

fn ms(now: u64) -> u64 {
    now.min(i64::MAX as u64)
}

fn prune(db: &Connection) -> Result<()> {
    db.execute_batch(
        "DELETE FROM fair_runs WHERE NOT EXISTS(
            SELECT 1 FROM fair_tasks t WHERE t.run=fair_runs.run
         );
         DELETE FROM fair_owners WHERE NOT EXISTS(
            SELECT 1 FROM fair_runs r WHERE r.owner=fair_owners.owner
         );",
    )?;
    Ok(())
}

fn expire(db: &Connection, now: u64) -> Result<()> {
    if db.execute("DELETE FROM fair_tasks WHERE expires<=?1", [ms(now)])? != 0 {
        prune(db)?;
    }
    Ok(())
}

fn remove(db: &Connection, id: &str) -> Result<()> {
    if db.execute("DELETE FROM fair_runs WHERE run=?1", [id])? != 0 {
        prune(db)?;
    }
    Ok(())
}

/// Called after settle. Readiness may shrink without a polling host. Newly
/// unlocked dependencies, retries and iterations need a fresh checked intent.
pub(crate) fn sync(db: &Connection, run: &Run) -> Result<()> {
    let id = run.status.run.to_string();
    if !registered(db, &id)? {
        return Ok(());
    }
    let mut changed = db.execute(
        "DELETE FROM fair_tasks WHERE run=?1 AND expires<=?2",
        params![id, ms(run.last_ms)],
    )? != 0;
    for (i, task) in run.status.tasks.iter().enumerate() {
        if !run.ready(i) || run.status.stopped.is_some() || run.status.outcome.is_some() {
            changed |= db.execute(
                "DELETE FROM fair_tasks WHERE run=?1 AND task=?2",
                params![id, task.id],
            )? != 0;
        }
    }
    if changed {
        prune(db)?;
    }
    Ok(())
}

fn registered(db: &Connection, id: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM fair_runs WHERE run=?1)",
        [id],
        |r| r.get(0),
    )?)
}

fn check_ready(run: &Run, ctx: &Context) -> Result<()> {
    for i in 0..run.status.tasks.len() {
        if run.ready(i) {
            run.checked_request(ctx, i)?;
        }
    }
    Ok(())
}

fn join(
    db: &Connection,
    owner: &str,
    workflow: Option<&str>,
    session: Option<SessionTicket>,
    parallel: usize,
) -> Result<()> {
    // New arrivals join at the back, without an artificial lifetime credit.
    // A heartbeat must preserve both the service count and the tie break.
    db.execute(
        "INSERT INTO fair_owners(owner,served)
         VALUES(?1,coalesce((SELECT max(served) FROM fair_owners),0))
         ON CONFLICT(owner) DO NOTHING",
        [owner],
    )?;
    db.execute(
        "INSERT INTO fair_runs(workflow,session,generation,owner,parallel,served)
         VALUES(?1,?2,?3,?4,?5,coalesce((SELECT max(served) FROM fair_runs WHERE owner=?4),0))
         ON CONFLICT(run) DO NOTHING",
        params![
            workflow,
            session.map(|t| t.id.to_string()),
            session.map(|t| t.generation),
            owner,
            parallel
        ],
    )?;
    Ok(())
}

fn engine_name(engine: Engine) -> &'static str {
    match engine {
        Engine::Pi => "pi",
        Engine::Codex => "codex",
        Engine::Claude => "claude",
    }
}

fn register(db: &Connection, owner: &str, run: &Run) -> Result<()> {
    let id = run.status.run.to_string();
    join(db, owner, Some(&id), None, run.plan.team.max_parallel)?;
    let until = ms(run
        .last_ms
        .saturating_add(QUEUE_LEASE_MS)
        .min(run.status.deadline_ms));
    for (i, task) in run.status.tasks.iter().enumerate() {
        if !run.ready(i) {
            continue;
        }
        let expires = task
            .question
            .as_ref()
            .map_or(until, |q| until.min(q.expires_ms));
        if expires <= run.last_ms {
            return Err(Error::Invalid("queue deadline"));
        }
        let engine = engine_name(task.engine);
        db.execute(
            "INSERT INTO fair_tasks(run,task,ordinal,engine,pooled,expires)
             VALUES(?1,?2,?3,?4,?5,?6)
             ON CONFLICT(run,task) DO UPDATE SET expires=excluded.expires",
            params![
                id,
                task.id,
                i,
                engine,
                run.pools.contains_key(&task.id),
                expires
            ],
        )?;
    }
    prune(db)
}

// Debit actual slots, never snapshots, retries that failed to reserve, or
// entire batches as a single unit. An odd extra slot therefore alternates.
fn debit(db: &Connection, id: &str, count: usize) -> Result<()> {
    db.execute(
        "UPDATE fair_owners SET served=served+?2
         WHERE owner=(SELECT owner FROM fair_runs WHERE run=?1)",
        params![id, count],
    )?;
    db.execute(
        "UPDATE fair_runs SET served=served+?2 WHERE run=?1",
        params![id, count],
    )?;
    Ok(())
}

// Accounted service, then stable registration order.
type Rank = (u64, i64);

struct Group {
    id: String,
    payer: Option<String>,
    room: usize,
    tasks: VecDeque<(String, Engine)>,
}

#[derive(Default)]
struct Parent {
    runs: BTreeMap<Rank, Group>,
}

// An ineligible engine or full team cannot become eligible later in this
// projection, since remaining capacity only decreases.
impl Parent {
    fn next(
        &mut self,
        slots: &mut Limits,
        target: &str,
        funds: &mut BTreeMap<String, usize>,
        entries: &mut BTreeMap<String, QueueEntry>,
    ) -> bool {
        while let Some(((served, position), mut group)) = self.runs.pop_first() {
            if group.room == 0 {
                continue;
            }
            while let Some((id, engine)) = group.tasks.pop_front() {
                // Parent resumption is not a new child attempt. Only child
                // jobs under an opted-in parent draw from this balance.
                let credit = group.payer.as_ref().and_then(|p| funds.get_mut(p));
                if credit.as_deref() == Some(&0) {
                    if group.id == target {
                        entries.get_mut(&id).expect("queued task").state = QueueState::Budget;
                    }
                    continue;
                }
                if !slots.take(engine) {
                    continue;
                }
                if let Some(remaining) = credit {
                    *remaining -= 1;
                }
                if group.id == target {
                    entries.get_mut(&id).expect("projected task").state = QueueState::Next;
                }
                group.room -= 1;
                if group.room > 0 && !group.tasks.is_empty() {
                    self.runs.insert((served + 1, position), group);
                }
                return true;
            }
        }
        false
    }
}

struct Projection {
    funds: BTreeMap<String, usize>,
    physical: Limits,
    spare: Limits,
    entries: BTreeMap<String, QueueEntry>,
}

// Read only scheduling metadata. No peer request, answer, result or grant.
fn project(db: &Connection, target: &str, now: u64) -> Result<Projection> {
    let physical = store::available(db)?;
    let mut slots = physical;
    let mut entries = BTreeMap::new();
    let mut funds = BTreeMap::<String, usize>::new();
    let mut queue = BTreeMap::<Rank, Parent>::new();
    let mut groups = db.prepare(
        "SELECT p.position,r.run,r.parallel,(SELECT count(*) FROM slots s WHERE s.run=r.run),
                p.served,r.served,r.position,b.owner,b.remaining/b.ceiling
         FROM fair_owners p JOIN fair_runs r ON r.owner=p.owner
         LEFT JOIN execution_budgets b ON b.owner=p.owner AND r.workflow IS NOT NULL",
    )?;
    let mut tasks = db.prepare(
        "SELECT task,engine,pooled,expires FROM fair_tasks
         WHERE run=?1 AND expires>?2 ORDER BY ordinal",
    )?;
    let mut rows = groups.query([])?;
    while let Some(row) = rows.next()? {
        let position: i64 = row.get(0)?;
        let id: String = row.get(1)?;
        let room = row.get::<_, usize>(2)?.saturating_sub(row.get(3)?);
        let payer: Option<String> = row.get(7)?;
        let exhausted = if let Some(key) = payer.as_ref() {
            let available = usize::try_from(row.get::<_, u64>(8)?).unwrap_or(usize::MAX);
            funds.insert(key.clone(), available);
            available == 0
        } else {
            false
        };
        let mut group = Group {
            id,
            payer,
            room,
            tasks: VecDeque::new(),
        };
        let mut waiters = tasks.query(params![group.id, ms(now)])?;
        let mut positions = None;
        while let Some(task) = waiters.next()? {
            let name: String = task.get(0)?;
            let engine = match task.get::<_, String>(1)?.as_str() {
                "pi" => Engine::Pi,
                "codex" => Engine::Codex,
                "claude" => Engine::Claude,
                _ => return Err(Error::Invalid("queued engine")),
            };
            let blocked = if task.get::<_, bool>(2)? {
                if positions.is_none() {
                    positions = Some(pools::positions(db, &group.id, now)?);
                }
                let (blocked, seen) = positions.as_ref().expect("read pool positions");
                blocked.contains_key(&name) || !seen.contains_key(&name)
            } else {
                false
            };
            let mut probe = physical;
            let state = if exhausted {
                QueueState::Budget
            } else if blocked {
                QueueState::Resource
            } else if room == 0 {
                QueueState::TeamLimit
            } else if physical.total == 0 {
                QueueState::GlobalLimit
            } else if !probe.take(engine) {
                QueueState::EngineLimit
            } else {
                QueueState::WaitingTurn
            };
            if group.id == target {
                entries.insert(
                    name.clone(),
                    QueueEntry {
                        expires_ms: task.get(3)?,
                        state,
                    },
                );
            }
            if state == QueueState::WaitingTurn {
                group.tasks.push_back((name, engine));
            }
        }
        if !group.tasks.is_empty() {
            queue
                .entry((row.get(4)?, position))
                .or_default()
                .runs
                .insert((row.get(5)?, row.get(6)?), group);
        }
    }
    while slots.total > 0 {
        let Some(((served, position), mut parent)) = queue.pop_first() else {
            break;
        };
        if parent.next(&mut slots, target, &mut funds, &mut entries) && !parent.runs.is_empty() {
            queue.insert((served + 1, position), parent);
        }
    }
    Ok(Projection {
        funds,
        physical,
        spare: slots,
        entries,
    })
}

impl Projection {
    // Unqueued work cannot consume the last budgeted attempt of a sibling
    // whose priority is already reflected in this slot projection.
    fn affordable(&self, db: &Connection, owner: &str) -> Result<usize> {
        if let Some(&left) = self.funds.get(owner) {
            return Ok(left);
        }
        Ok(crate::budget::balance(db, owner)?.map_or(usize::MAX, |b| b.affordable_attempts()))
    }
}

pub(crate) fn optional_capacity(
    db: &Connection,
    key: &str,
    now: u64,
    count: usize,
) -> Result<Limits> {
    expire(db, now)?;
    let p = project(db, "", now)?;
    if p.affordable(db, key)? < count {
        return Err(Error::Budget);
    }
    Ok(p.spare)
}

pub(crate) fn surplus(db: &Connection, now: u64) -> Result<Limits> {
    expire(db, now)?;
    Ok(project(db, "", now)?.spare)
}

fn resume_id(ticket: SessionTicket) -> String {
    format!("resume:{}:{}", ticket.id, ticket.generation)
}

pub(crate) fn wait_for_resume(
    db: &Connection,
    key: &str,
    lease: &SessionLease,
    now: u64,
) -> Result<()> {
    expire(db, now)?;
    let until = ms(now.saturating_add(QUEUE_LEASE_MS));
    if until <= now {
        return Err(Error::Invalid("queue deadline"));
    }
    join(db, key, None, Some(lease.ticket), 1)?;
    db.execute(
        "INSERT INTO fair_tasks(run,task,ordinal,engine,pooled,expires)
         VALUES(?1,'resume',0,?2,0,?3)
         ON CONFLICT(run,task) DO UPDATE SET expires=max(expires,excluded.expires)",
        params![resume_id(lease.ticket), engine_name(lease.engine), until],
    )?;
    Ok(())
}

pub(crate) fn cancel_resume(db: &Connection, ticket: SessionTicket) -> Result<()> {
    remove(db, &resume_id(ticket))
}

/// Drop every wait registered for this session, whatever its generation.
pub(crate) fn forget_session(db: &Connection, session: Uuid) -> Result<()> {
    if db.execute(
        "DELETE FROM fair_runs WHERE session=?1",
        [session.to_string()],
    )? != 0
    {
        prune(db)?;
    }
    Ok(())
}

/// Read only. A registered wait must be next in the rotation. Otherwise only
/// headroom left after every live waiter has had its turn may be used.
pub(crate) fn turn_now(
    db: &Connection,
    waiting: Option<SessionTicket>,
    engine: Engine,
    now: u64,
) -> Result<bool> {
    let target = waiting.map(resume_id).unwrap_or_default();
    let mut projection = project(db, &target, now)?;
    Ok(match projection.entries.get("resume") {
        Some(entry) => entry.state == QueueState::Next,
        None => projection.spare.take(engine),
    })
}

pub(crate) fn revoke(db: &Connection, owner: &str) -> Result<()> {
    if db.execute("DELETE FROM fair_runs WHERE owner=?1", [owner])? != 0 {
        prune(db)?;
    }
    Ok(())
}

pub(crate) fn take_resume(db: &Connection, lease: &SessionLease, now: u64) -> Result<()> {
    let id = resume_id(lease.ticket);
    expire(db, now)?;
    let mut projection = project(db, &id, now)?;
    match projection.entries.get("resume") {
        None if projection.spare.take(lease.engine) => Ok(()),
        Some(e) if e.state == QueueState::Next => {
            debit(db, &id, 1)?;
            remove(db, &id)
        }
        _ => Err(Error::Capacity),
    }
}

#[derive(PartialEq, Eq)]
enum QueueAction {
    Enqueue,
    Claim,
    EnqueueAndClaim,
}

impl Store {
    /// Reserve a stable batch of eligible nodes without running any worker.
    /// Honors existing waits without registering or renewing one.
    /// Wrong inputs or failed capability checks roll back the entire batch.
    pub fn claim(
        &mut self,
        owner: &Owner,
        id: Uuid,
        ctx: &Context,
        now: u64,
    ) -> Result<Vec<Dispatch>> {
        self.queue_command(owner, id, ctx, now, QueueAction::Claim)
    }

    /// Register or refresh only currently ready, authorized tasks. Call again
    /// before QUEUE_LEASE_MS elapses to retain priority. No slot is acquired.
    pub fn enqueue(&mut self, owner: &Owner, id: Uuid, ctx: &Context, now: u64) -> Result<()> {
        self.queue_command(owner, id, ctx, now, QueueAction::Enqueue)
            .map(|_| ())
    }

    /// Atomically renew and try to reserve. An empty result may mean that
    /// a different parent gets the next turn. No background sends.
    pub fn claim_queued(
        &mut self,
        owner: &Owner,
        id: Uuid,
        ctx: &Context,
        now: u64,
    ) -> Result<Vec<Dispatch>> {
        self.queue_command(owner, id, ctx, now, QueueAction::EnqueueAndClaim)
    }

    /// Relinquish global priority. This never cancels work, releases a held
    /// worker or changes the separate FIFO for named resources.
    pub fn withdraw(&mut self, owner: &Owner, id: Uuid, now: u64) -> Result<()> {
        self.update(owner, id, now, |db, _| remove(db, &id.to_string()))
    }

    /// Live entries for this run only. Neither a heartbeat nor a claim.
    pub fn queue_status(
        &self,
        owner: &Owner,
        id: Uuid,
        now: u64,
    ) -> Result<BTreeMap<String, QueueEntry>> {
        let tx = self.db.unchecked_transaction()?;
        let run = store::load(&tx, owner, id)?;
        if store::revoked(&tx, &owner.key()?)? {
            return Err(Error::NotFound);
        }
        let entries = project(&tx, &id.to_string(), now.max(run.last_ms))?.entries;
        tx.commit()?;
        Ok(entries)
    }

    fn queue_command(
        &mut self,
        owner: &Owner,
        id: Uuid,
        ctx: &Context,
        now: u64,
        action: QueueAction,
    ) -> Result<Vec<Dispatch>> {
        let renew = action != QueueAction::Claim;
        let key = owner.key()?;
        self.update(owner, id, now, |db, run| {
            let id = id.to_string();
            expire(db, run.last_ms)?;
            if renew && store::revoked(db, &key)? {
                return Err(Error::Unauthorized);
            }
            if renew || registered(db, &id)? {
                // Drop stale priority even if validation fails. This nested
                // error commits the removal, before any attempt is mutated.
                if let Err(e) = check_ready(run, ctx) {
                    remove(db, &id)?;
                    return Ok(Err(e));
                }
                if renew {
                    register(db, &key, run)?;
                }
            }
            if action == QueueAction::Enqueue {
                return Ok(Ok(vec![]));
            }
            let mut projection = project(db, &id, run.last_ms)?;
            projection.spare.total = projection.spare.total.min(projection.affordable(db, &key)?);
            let mut blocked = pools::blocked(db, run, run.last_ms)?;
            if projection.entries.is_empty() {
                let mut jobs = run.claim(ctx, projection.spare, blocked)?;
                crate::budget::hold(db, &key, &mut jobs)?;
                return Ok(Ok(jobs));
            }
            // Apply exact task grants, not just a count: the first task
            // in the plan may use another parent's last engine slot.
            let reserved = projection
                .entries
                .values()
                .filter(|e| e.state == QueueState::Next)
                .count();
            let mut room = run
                .plan
                .team
                .max_parallel
                .saturating_sub(run.active().count() + reserved);
            let mut spare = projection.spare;
            for (i, task) in run.status.tasks.iter().enumerate() {
                if !run.ready(i) || blocked.contains_key(&task.id) {
                    continue;
                }
                match projection.entries.get(&task.id) {
                    Some(e) if e.state == QueueState::Next => continue,
                    // A dependency or approval may have cleared after enqueue.
                    // Use only leftovers, preserving both exact and team caps.
                    None if room > 0 && spare.take(task.engine) => {
                        room -= 1;
                        continue;
                    }
                    _ => {}
                }
                blocked.entry(task.id.clone()).or_default();
            }
            let mut jobs = run.claim(ctx, projection.physical, blocked)?;
            crate::budget::hold(db, &key, &mut jobs)?;
            if !jobs.is_empty() {
                debit(db, &id, jobs.len())?;
            }
            Ok(Ok(jobs))
        })?
    }
}
