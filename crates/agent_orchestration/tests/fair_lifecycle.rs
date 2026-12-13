//! Offline: real SQLite stores, deterministic host clocks and synthetic workers.
mod common;
#[path = "common/flow.rs"]
mod flow_fixture;
use agent_orchestration::{QueueState::*, SessionEvent::*, *};

const ONE: Limits = Limits {
    total: 1,
    pi: 1,
    claude: 0,
    codex: 1,
};

fn peer(owner: &Owner) -> Owner {
    Owner {
        project: "other".into(),
        ..owner.clone()
    }
}

fn single() -> (Owner, Bundle, Context) {
    let (a, mut plan, ctx) = common::setup();
    plan.workflow.tasks.truncate(1);
    plan.workflow.finish.after = vec!["check-req".into()];
    (a, plan, ctx)
}

#[test]
fn renewal_preserves_position_and_expiry_does_not_need_a_live_host() -> Result<()> {
    let (a, plan, ctx) = single();
    let b = peer(&a);
    let mut db = Store::memory()?;
    db.set_limits(ONE)?;
    let ra = db.start(&a, "review", &plan, &ctx, 0)?;
    let rb = db.start(&b, "review", &plan, &ctx, 0)?;
    db.enqueue(&a, ra, &ctx, 1)?;
    db.enqueue(&b, rb, &ctx, 2)?;
    db.enqueue(&a, ra, &ctx, 10)?;
    assert_eq!(db.available()?, ONE);
    assert_eq!(
        db.queue_status(&a, ra, 11)?["check-req"],
        QueueEntry {
            state: Next,
            expires_ms: 10 + QUEUE_LEASE_MS,
        }
    );
    assert_eq!(db.queue_status(&b, rb, 12)?["check-req"].state, WaitingTurn);
    assert!(
        db.claim_queued(&b, rb, &ctx, 9 + QUEUE_LEASE_MS)?
            .is_empty()
    );
    assert!(db.queue_status(&a, ra, 10 + QUEUE_LEASE_MS)?.is_empty());
    // Expired A is a fresh arrival even if it polls before B.
    assert!(
        db.claim_queued(&a, ra, &ctx, 10 + QUEUE_LEASE_MS)?
            .is_empty()
    );
    assert_eq!(db.claim(&b, rb, &ctx, 10 + QUEUE_LEASE_MS)?.len(), 1);
    assert_eq!(
        db.queue_status(&a, ra, 11 + QUEUE_LEASE_MS)?["check-req"].state,
        GlobalLimit
    );
    Ok(())
}

#[test]
fn withdrawal_is_scoped_and_does_not_cancel_the_run_or_renew_on_reads() -> Result<()> {
    let (a, plan, ctx) = single();
    let b = peer(&a);
    let mut db = Store::memory()?;
    db.set_limits(ONE)?;
    let id = db.start(&a, "private", &plan, &ctx, 0)?;
    db.enqueue(&a, id, &ctx, 1)?;
    assert!(matches!(db.queue_status(&b, id, 2), Err(Error::NotFound)));
    assert!(matches!(db.enqueue(&b, id, &ctx, 2), Err(Error::NotFound)));
    assert!(matches!(db.withdraw(&b, id, 2), Err(Error::NotFound)));
    assert_eq!(
        db.queue_status(&a, id, 1000)?["check-req"].expires_ms,
        1 + QUEUE_LEASE_MS
    );
    db.withdraw(&a, id, 1001)?;
    db.withdraw(&a, id, 1002)?;
    assert!(db.queue_status(&a, id, 1003)?.is_empty());
    assert_eq!(db.snapshot(&a, id)?.tasks[0].state, State::Pending);
    assert_eq!(db.claim(&a, id, &ctx, 1004)?.len(), 1);
    Ok(())
}

#[test]
fn changing_grants_invalidates_wait_instead_of_retaining_priority() -> Result<()> {
    let (a, plan, ctx) = single();
    let b = peer(&a);
    let mut db = Store::memory()?;
    db.set_limits(ONE)?;
    let ra = db.start(&a, "review", &plan, &ctx, 0)?;
    let rb = db.start(&b, "review", &plan, &ctx, 0)?;
    db.enqueue(&a, ra, &ctx, 1)?;
    db.enqueue(&b, rb, &ctx, 2)?;
    let mut invalid = common::setup().2;
    invalid.routes.clear();
    assert!(matches!(
        db.claim(&a, ra, &invalid, 3),
        Err(Error::Unauthorized)
    ));
    assert!(db.queue_status(&a, ra, 4)?.is_empty());
    assert!(db.snapshot(&a, ra)?.tasks[0].attempts.is_empty());
    assert!(db.claim_queued(&a, ra, &ctx, 5)?.is_empty());
    assert_eq!(db.claim(&b, rb, &ctx, 6)?.len(), 1);
    Ok(())
}

#[test]
fn stopped_or_revoked_waiters_leave_but_an_uncertain_worker_holds_capacity() -> Result<()> {
    let (a, plan, ctx) = common::setup();
    let b = peer(&a);
    let mut db = Store::memory()?;
    db.set_limits(ONE)?;
    let ra = db.start(&a, "review", &plan, &ctx, 0)?;
    let rb = db.start(&b, "review", &plan, &ctx, 0)?;
    db.enqueue(&a, ra, &ctx, 1)?;
    db.enqueue(&b, rb, &ctx, 2)?;
    db.stop(&a, ra, Some("check-tests"), StopReason::User, 3)?;
    assert_eq!(db.queue_status(&a, ra, 4)?.len(), 1);
    let t = db.claim(&a, ra, &ctx, 5)?[0].ticket;
    let pending = db.start(&a, "other", &plan, &ctx, 6)?;
    db.enqueue(&a, pending, &ctx, 7)?;
    db.complete(&a, t, Completion::Unknown, 8)?;
    assert_eq!(db.revoke_turn(&a, 9)?, vec![t]);
    assert!(matches!(
        db.queue_status(&a, pending, 10),
        Err(Error::NotFound)
    ));
    assert!(matches!(
        db.enqueue(&a, pending, &ctx, 11),
        Err(Error::Unauthorized)
    ));
    assert!(
        db.claim_queued(&b, rb, &ctx, QUEUE_LEASE_MS + 30)?
            .is_empty()
    );
    assert_eq!(db.available()?.total, 0);
    db.complete(&a, t, Completion::Interrupted, QUEUE_LEASE_MS + 31)?;
    assert_eq!(db.claim(&b, rb, &ctx, QUEUE_LEASE_MS + 32)?.len(), 1);
    Ok(())
}

#[test]
fn an_interrupted_attempt_rejoins_behind_other_turns_and_uses_a_new_ticket() -> Result<()> {
    let (a, plan, ctx) = single();
    let b = peer(&a);
    let mut db = Store::memory()?;
    db.set_limits(ONE)?;
    let ra = db.start(&a, "review", &plan, &ctx, 0)?;
    let rb = db.start(&b, "review", &plan, &ctx, 0)?;
    let t = db.claim_queued(&a, ra, &ctx, 1)?[0].ticket;
    assert!(db.claim_queued(&b, rb, &ctx, 2)?.is_empty());
    db.complete(&a, t, Completion::Interrupted, 3)?;
    db.retry(&a, t, &ctx, 4)?;
    assert!(db.queue_status(&a, ra, 5)?.is_empty());
    assert!(db.claim_queued(&a, ra, &ctx, 6)?.is_empty());
    let next = db.claim(&b, rb, &ctx, 7)?[0].ticket;
    db.complete(&b, next, Completion::Interrupted, 8)?;
    assert_ne!(db.claim(&a, ra, &ctx, 9)?[0].ticket, t);
    Ok(())
}

#[test]
fn answer_must_be_rehydrated_and_its_deadline_wins_over_the_lease() -> Result<()> {
    let (a, mut flow, mut ctx) = flow_fixture::setup();
    flow.rules
        .get_mut("fix-plan")
        .unwrap()
        .gate
        .as_mut()
        .unwrap()
        .timeout_seconds = 1;
    let b = peer(&a);
    let mut db = Store::memory()?;
    let ra = db.start_flow(&a, "review", &flow, &ctx, 0)?;
    let jobs = db.claim_queued(&a, ra, &ctx, 1)?;
    for (i, output) in [
        r#"{"needs-fix":true,"finding":"retry"}"#,
        r#"{"coverage":"tests"}"#,
    ]
    .iter()
    .enumerate()
    {
        db.complete(
            &a,
            jobs[i].ticket,
            Completion::Success(output.to_string()),
            2,
        )?;
    }
    let q = db.snapshot(&a, ra)?.tasks[2].question.as_ref().unwrap().id;
    db.enqueue(&a, ra, &ctx, 3)?;
    assert!(db.queue_status(&a, ra, 4)?.is_empty());
    db.decide(&a, ra, q, Decision::Provide("review limits"), 5)?;
    assert!(matches!(
        db.enqueue(&a, ra, &ctx, 6),
        Err(Error::Unauthorized)
    ));
    ctx.answers.insert(q, "review limits".into());
    db.enqueue(&a, ra, &ctx, 7)?;
    assert_eq!(db.queue_status(&a, ra, 8)?["fix-plan"].expires_ms, 1002);
    ctx.answers.insert(q, "altered".into());
    assert!(matches!(
        db.claim_queued(&a, ra, &ctx, 9),
        Err(Error::Unauthorized)
    ));
    assert!(db.queue_status(&a, ra, 10)?.is_empty());
    ctx.answers.insert(q, "review limits".into());
    db.enqueue(&a, ra, &ctx, 11)?;
    let (_, plan, plain) = single();
    db.set_limits(ONE)?;
    let rb = db.start(&b, "plain", &plan, &plain, 12)?;
    assert!(db.claim(&b, rb, &plain, 1001)?.is_empty());
    assert_eq!(db.claim(&b, rb, &plain, 1002)?.len(), 1);
    assert!(db.claim(&a, ra, &ctx, 1003)?.is_empty());
    assert_eq!(db.snapshot(&a, ra)?.tasks[2].state, State::Expired);
    Ok(())
}

#[test]
fn ordinary_reserve_and_resume_only_use_surplus_and_never_advance_on_denial() -> Result<()> {
    let (a, plan, ctx) = single();
    let b = peer(&a);
    let mut db = Store::memory()?;
    db.set_limits(Limits { total: 2, ..ONE })?;
    let p = db
        .reserve_session_at(&b, "existing", Engine::Pi, 0)?
        .unwrap();
    let t = p.ticket();
    db.admit_session(&b, p)?;
    db.observe_session(&b, t, PauseRequested)?;
    db.observe_session(&b, t, PauseConfirmed)?;
    let ra = db.start(&a, "review", &plan, &ctx, 1)?;
    db.enqueue(&a, ra, &ctx, 2)?;
    assert!(matches!(
        db.reserve_session_at(&b, "new", Engine::Pi, 3),
        Err(Error::Capacity)
    ));
    assert!(matches!(
        db.resume_session_at(&b, t, 4),
        Err(Error::Capacity)
    ));
    let lease = db.session_leases(&b)?;
    assert_eq!(lease.len(), 1);
    assert_eq!(lease[0].ticket, t);
    assert_eq!(lease[0].state, SessionState::Paused);
    let _other = db
        .reserve_session_at(&b, "other", Engine::Codex, 5)?
        .unwrap();
    let job = db.claim(&a, ra, &ctx, 6)?[0].ticket;
    db.complete(&a, job, Completion::Interrupted, 7)?;
    assert_eq!(
        db.resume_session_at(&b, t, 8)?.ticket().generation,
        t.generation + 1
    );
    Ok(())
}

#[test]
fn v4_upgrade_preserves_holder_and_creates_no_phantom_waiter() -> Result<()> {
    let (a, plan, ctx) = common::setup();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("upgrade.sqlite");
    let mut db = Store::open(&path)?;
    db.set_limits(ONE)?;
    let id = db.start(&a, "review", &plan, &ctx, 0)?;
    let job = db.claim(&a, id, &ctx, 1)?[0].ticket;
    drop(db);
    let raw = rusqlite::Connection::open(&path)?;
    raw.execute_batch("DROP TABLE fair_tasks; DROP TABLE fair_runs; DROP TABLE fair_owners; PRAGMA user_version=4;")?;
    let mut db = Store::open(&path)?;
    assert_eq!(
        raw.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
        6
    );
    assert!(db.queue_status(&a, id, 2)?.is_empty());
    assert!(db.claim_queued(&a, id, &ctx, 3)?.is_empty());
    assert_eq!(db.available()?.total, 0);
    db.complete(&a, job, Completion::Interrupted, 4)?;
    assert_eq!(db.claim(&a, id, &ctx, 5)?[0].request.task, "check-tests");
    Ok(())
}

#[test]
fn status_explains_resource_engine_and_team_limits_without_reserving_a_slot() -> Result<()> {
    let (a, mut plan, mut ctx) = common::setup();
    plan.team.max_parallel = 1;
    ctx.pools
        .insert("check-req".into(), ["device".into()].into());
    let mut db = Store::memory()?;
    db.set_pool_limit("device", 0)?;
    db.set_limits(Limits {
        codex: 0,
        ..Limits::default()
    })?;
    let id = db.start(&a, "review", &plan, &ctx, 1)?;
    assert!(db.claim_queued(&a, id, &ctx, 2)?.is_empty());
    let waits = db.queue_status(&a, id, 3)?;
    assert_eq!(waits["check-req"].state, Resource);
    assert_eq!(waits["check-tests"].state, EngineLimit);
    assert_eq!(db.available()?.total, 2);
    db.set_pool_limit("device", 1)?;
    assert_eq!(db.queue_status(&a, id, 4)?["check-req"].state, Next);
    let job = db.claim(&a, id, &ctx, 5)?[0].ticket;
    db.set_limits(Limits::default())?;
    let waits = db.queue_status(&a, id, 6)?;
    assert_eq!(waits.len(), 1);
    assert_eq!(waits["check-tests"].state, TeamLimit);
    db.complete(&a, job, Completion::Interrupted, 7)?;
    assert_eq!(db.queue_status(&a, id, 8)?["check-tests"].state, Next);
    Ok(())
}

#[test]
fn elapsed_lease_cannot_revive_with_a_backwards_host_clock() -> Result<()> {
    let (a, plan, ctx) = single();
    let b = peer(&a);
    let mut db = Store::memory()?;
    db.set_limits(ONE)?;
    let id = db.start(&a, "review", &plan, &ctx, 1)?;
    let rb = db.start(&b, "review", &plan, &ctx, 1)?;
    db.enqueue(&a, id, &ctx, 2)?;
    db.tick(&a, id, 2 + QUEUE_LEASE_MS)?;
    assert!(db.queue_status(&a, id, 3)?.is_empty());
    assert_eq!(db.claim(&b, rb, &ctx, 4)?.len(), 1);
    Ok(())
}
