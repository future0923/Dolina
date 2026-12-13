//! Offline: real SQLite schema migration and reservations, synthetic routes
//! and host observations. No process, credentials or provider calls.
mod common;

use agent_orchestration::{SessionEvent::*, *};
use rusqlite::Connection;

const SPLIT: Limits = Limits {
    total: 3,
    pi: 1,
    codex: 1,
    claude: 1,
};

fn task(engine: Engine) -> (Owner, Bundle, Context) {
    let (mut owner, mut plan, mut ctx) = common::setup();
    owner.turn = format!("owner-{engine:?}");
    plan.workflow.tasks.truncate(1);
    plan.workflow.finish.after = vec!["check-req".into()];
    plan.agents[0].engine = engine;
    let (grant, caps) = ctx.routes.get_mut("req-reviewer").unwrap();
    grant.engine = engine;
    caps.engine = engine;
    grant.model = format!("mock-{engine:?}");
    caps.model.clone_from(&grant.model);
    (owner, plan, ctx)
}

fn restore_v5(raw: &Connection) -> Result<()> {
    // Reproduce the old generated columns, CHECK and foreign-key targets.
    // With real paused waiters this also exercises the deferred FK checks
    // in the v6 opening transaction.
    raw.execute_batch(
        "PRAGMA foreign_keys=OFF;
         CREATE TEMP TABLE copy AS SELECT owner, body FROM session_leases ORDER BY rowid;
         DROP TABLE session_leases;
         CREATE TABLE session_leases(
             owner TEXT NOT NULL,
             body TEXT NOT NULL,
             id TEXT GENERATED ALWAYS AS (json_extract(body,'$.ticket.id')) STORED NOT NULL UNIQUE,
             operation TEXT GENERATED ALWAYS AS (json_extract(body,'$.operation')) STORED NOT NULL,
             engine TEXT GENERATED ALWAYS AS (json_extract(body,'$.engine')) STORED NOT NULL
                 CHECK(engine IN ('pi','codex')),
             holding INTEGER GENERATED ALWAYS AS (
                 json_extract(body,'$.state') NOT IN ('paused','exited')
             ) STORED NOT NULL,
             UNIQUE(owner,operation)
         );
         CREATE INDEX session_holders ON session_leases(engine) WHERE holding=1;
         INSERT INTO session_leases(owner,body) SELECT owner,body FROM copy;
         DROP TABLE copy;
         UPDATE capacity SET body=json_remove(body,'$.claude');
         PRAGMA user_version=5;
         PRAGMA foreign_keys=ON;",
    )?;
    assert!(!raw.prepare("PRAGMA foreign_key_check")?.exists([])?);
    Ok(())
}

#[test]
fn v5_preserves_resume_order_generation_and_holders_and_requires_claude_opt_in() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("upgrade.sqlite");
    let mut db = Store::open(&path)?;
    let one = Limits { total: 1, ..SPLIT };
    db.set_limits(one)?;
    let (pi, plan, ctx) = task(Engine::Pi);
    let (codex, codex_plan, codex_ctx) = task(Engine::Codex);
    let mut parent = pi.clone();
    parent.turn = "return".into();
    let paused = db
        .reserve_session_at(&parent, "paused", Engine::Pi, 0)?
        .unwrap();
    let original = paused.ticket();
    db.admit_session(&parent, paused)?;
    db.observe_session(&parent, original, PauseRequested)?;
    db.observe_session(&parent, original, PauseConfirmed)?;
    let run = db.start(&codex, "active", &codex_plan, &codex_ctx, 1)?;
    let active = db.claim(&codex, run, &codex_ctx, 2)?[0].ticket;
    db.enqueue_resume(&parent, original, 3)?;
    let next = db.start(&pi, "waiting", &plan, &ctx, 4)?;
    db.enqueue(&pi, next, &ctx, 5)?;
    drop(db);
    let raw = Connection::open(&path)?;
    restore_v5(&raw)?;
    let mut db = Store::open(&path)?;
    assert_eq!(
        raw.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))?,
        6
    );
    assert!(!raw.prepare("PRAGMA foreign_key_check")?.exists([])?);
    let lease = &db.session_leases(&parent)?[0];
    assert_eq!(lease.ticket, original);
    assert_eq!(lease.state, SessionState::Paused);
    assert_eq!(
        db.snapshot(&codex, run)?.tasks[0].current().unwrap().ticket,
        active
    );
    assert_eq!(
        db.available()?,
        Limits {
            total: 0,
            codex: 0,
            claude: 0,
            ..one
        }
    );
    db.complete(&codex, active, Completion::Interrupted, 6)?;
    assert!(db.claim(&pi, next, &ctx, 7)?.is_empty());
    let resumed = db.resume_session_at(&parent, original, 8)?;
    let current = resumed.ticket();
    assert_eq!(current.generation, original.generation + 1);
    assert_eq!(current.id, original.id);
    db.admit_session(&parent, resumed)?;
    db.observe_session(&parent, current, Exited)?;
    let job = db.claim(&pi, next, &ctx, 9)?[0].ticket;
    db.complete(&pi, job, Completion::Interrupted, 10)?;
    let (claude, plan, ctx) = task(Engine::Claude);
    assert!(matches!(
        db.reserve_session_at(&claude, "new", Engine::Claude, 11),
        Err(Error::Capacity)
    ));
    let id = db.start(&claude, "workflow", &plan, &ctx, 12)?;
    assert!(db.claim_queued(&claude, id, &ctx, 13)?.is_empty());
    assert_eq!(
        db.queue_status(&claude, id, 14)?["check-req"].state,
        QueueState::EngineLimit
    );
    db.set_limits(one)?;
    let job = db.claim(&claude, id, &ctx, 15)?[0].ticket;
    db.complete(&claude, job, Completion::Interrupted, 16)?;
    let permit = db
        .reserve_session_at(&claude, "new", Engine::Claude, 17)?
        .unwrap();
    let ticket = permit.ticket();
    db.admit_session(&claude, permit)?;
    drop(db);
    let db = Store::open(&path)?;
    assert_eq!(db.session_leases(&claude)?[0].ticket, ticket);
    assert_eq!(db.available()?.claude, 0);
    Ok(())
}

#[test]
fn three_engine_reservations_coexist_but_share_one_global_limit() -> Result<()> {
    let mut db = Store::memory()?;
    db.set_limits(SPLIT)?;
    let mut held = Vec::new();
    for engine in [Engine::Claude, Engine::Pi, Engine::Codex] {
        let (owner, plan, ctx) = task(engine);
        let id = db.start(&owner, "review", &plan, &ctx, 1)?;
        let jobs = db.claim_queued(&owner, id, &ctx, 2)?;
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].request.engine, engine);
        held.push((owner, jobs[0].ticket));
    }
    assert_eq!(
        db.available()?,
        Limits {
            total: 0,
            pi: 0,
            codex: 0,
            claude: 0
        }
    );
    db.set_limits(Limits { claude: 2, ..SPLIT })?;
    let (owner, plan, ctx) = task(Engine::Claude);
    let id = db.start(&owner, "another", &plan, &ctx, 3)?;
    assert!(db.claim_queued(&owner, id, &ctx, 4)?.is_empty());
    assert_eq!(
        db.queue_status(&owner, id, 5)?["check-req"].state,
        QueueState::GlobalLimit
    );
    assert_eq!(db.available()?.claude, 1);
    assert!(matches!(
        db.reserve_session_at(&owner, "ordinary", Engine::Claude, 6),
        Err(Error::Capacity)
    ));
    let (codex, ticket) = held.pop().unwrap();
    db.complete(&codex, ticket, Completion::Interrupted, 7)?;
    assert_eq!(db.claim(&owner, id, &ctx, 8)?.len(), 1);
    assert_eq!(
        db.available()?,
        Limits {
            total: 0,
            codex: 1,
            claude: 0,
            pi: 0
        }
    );
    Ok(())
}

#[test]
fn ordinary_claude_and_managed_claude_compete_for_the_same_engine_across_connections() -> Result<()>
{
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("slots.sqlite");
    let mut db = Store::open(&path)?;
    let mut peer = Store::open(&path)?;
    db.set_limits(SPLIT)?;
    let (a, plan, ctx) = task(Engine::Claude);
    let (b, _, _) = task(Engine::Pi);
    let permit = peer
        .reserve_session_at(&b, "parent", Engine::Claude, 0)?
        .unwrap();
    let t = permit.ticket();
    peer.admit_session(&b, permit)?;
    let id = db.start(&a, "task", &plan, &ctx, 1)?;
    assert!(db.claim_queued(&a, id, &ctx, 2)?.is_empty());
    assert_eq!(
        db.queue_status(&a, id, 3)?["check-req"].state,
        QueueState::EngineLimit
    );
    let pi = db.reserve_session_at(&b, "spare", Engine::Pi, 4)?.unwrap();
    db.admit_session(&b, pi)?;
    peer.observe_session(&b, t, PauseRequested)?;
    assert!(db.claim(&a, id, &ctx, 5)?.is_empty());
    peer.observe_session(&b, t, PauseConfirmed)?;
    assert_eq!(db.available()?.claude, 1);
    // A real physical slot is free, but already has a first waiter.
    assert!(matches!(
        peer.resume_session_at(&b, t, 6),
        Err(Error::Capacity)
    ));
    assert!(matches!(
        peer.reserve_session_at(&b, "competing", Engine::Claude, 6),
        Err(Error::Capacity)
    ));
    peer.enqueue_resume(&b, t, 7)?;
    let job = db.claim(&a, id, &ctx, 8)?[0].ticket;
    db.complete(&a, job, Completion::Unknown, 9)?;
    assert_eq!(peer.available()?.claude, 0);
    assert!(matches!(
        peer.resume_session_at(&b, t, 10),
        Err(Error::Capacity)
    ));
    db.complete(&a, job, Completion::Interrupted, 11)?;
    let next = peer.resume_session_at(&b, t, 12)?;
    assert_eq!(next.ticket().generation, t.generation + 1);
    assert_eq!(db.available()?.claude, 0);
    assert_eq!(db.available()?.total, 1);
    Ok(())
}

#[test]
fn disabled_claude_prevents_partial_optional_delegation_without_hiding_other_engines() -> Result<()>
{
    let (owner, mut plan, mut ctx) = common::setup();
    let mut db = Store::memory()?;
    db.set_limits(Limits { claude: 0, ..SPLIT })?;
    plan.agents[0].engine = Engine::Claude;
    let (grant, caps) = ctx.routes.get_mut("req-reviewer").unwrap();
    grant.engine = Engine::Claude;
    grant.model = "mock-claude".into();
    caps.engine = Engine::Claude;
    caps.model.clone_from(&grant.model);
    let delegate = |db: &mut Store, now| {
        db.delegate(
            &owner,
            "group",
            &plan,
            &["check-req", "check-tests"],
            &ctx,
            now,
        )
    };
    assert!(matches!(delegate(&mut db, 1), Err(Error::Capacity)));
    assert!(db.runs(&owner)?.is_empty());
    assert_eq!(db.available()?, Limits { claude: 0, ..SPLIT });
    db.set_limits(SPLIT)?;
    let (_, jobs) = delegate(&mut db, 2)?;
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0].request.engine, Engine::Claude);
    assert_eq!(jobs[1].request.engine, Engine::Codex);
    assert_eq!(
        db.available()?,
        Limits {
            total: 1,
            pi: 1,
            codex: 0,
            claude: 0
        }
    );
    Ok(())
}
