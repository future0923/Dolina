//! Real SQLite transactions, synthetic host contexts and confirmed exits.
//! Queue order must be independent of which connection polls first.
mod common;

use agent_orchestration::*;
use std::{sync::Barrier, thread};

const ONE: Limits = Limits {
    total: 1,
    pi: 1,
    claude: 0,
    codex: 1,
};
const SPLIT: Limits = Limits { total: 2, ..ONE };

fn peer(owner: &Owner) -> Owner {
    Owner {
        turn: "peer".into(),
        ..owner.clone()
    }
}

fn pi_only(mut plan: Bundle) -> Bundle {
    plan.workflow.tasks.truncate(1);
    plan.workflow.finish.after = vec!["check-req".into()];
    plan
}

#[test]
fn competing_connections_award_the_last_slot_to_the_queued_owner() -> Result<()> {
    let (a, plan, ctx) = common::setup();
    let b = peer(&a);
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("race.sqlite");
    let mut first = Store::open(&path)?;
    let mut second = Store::open(&path)?;
    first.set_limits(ONE)?;
    // Submission order is deliberately the reverse of scheduling intent.
    let rb = second.start(&b, "review", &plan, &ctx, 1)?;
    let ra = first.start(&a, "review", &plan, &ctx, 2)?;
    first.enqueue(&a, ra, &ctx, 3)?;
    second.enqueue(&b, rb, &ctx, 4)?;
    let gate = Barrier::new(2);
    let (a_jobs, b_jobs) = thread::scope(|scope| {
        let worker = scope.spawn(|| {
            gate.wait();
            first.claim(&a, ra, &ctx, 5)
        });
        gate.wait();
        let jobs = second.claim(&b, rb, &ctx, 5);
        (worker.join().unwrap(), jobs)
    });
    let jobs = a_jobs?;
    assert_eq!(jobs.len(), 1);
    assert!(b_jobs?.is_empty());
    assert_eq!(second.available()?.total, 0);
    first.complete(&a, jobs[0].ticket, Completion::Interrupted, 6)?;
    assert!(first.claim(&a, ra, &ctx, 7)?.is_empty());
    assert_eq!(second.claim(&b, rb, &ctx, 7)?.len(), 1);
    Ok(())
}

#[test]
fn reopening_preserves_owner_rotation_then_rotates_sibling_runs() -> Result<()> {
    let (a, plan, ctx) = common::setup();
    let b = peer(&a);
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("rotation.sqlite");
    let mut db = Store::open(&path)?;
    db.set_limits(ONE)?;
    let a1 = db.start(&a, "first", &plan, &ctx, 1)?;
    let a2 = db.start(&a, "second", &plan, &ctx, 1)?;
    let rb = db.start(&b, "peer", &plan, &ctx, 1)?;
    db.enqueue(&a, a1, &ctx, 2)?;
    db.enqueue(&a, a2, &ctx, 3)?;
    db.enqueue(&b, rb, &ctx, 4)?;
    let first = db.claim(&a, a1, &ctx, 5)?[0].ticket;
    db.complete(&a, first, Completion::Interrupted, 6)?;
    drop(db);

    let mut db = Store::open(&path)?;
    // A second run gives A no extra turn ahead of B.
    assert!(db.claim(&a, a2, &ctx, 7)?.is_empty());
    assert!(db.claim(&a, a1, &ctx, 7)?.is_empty());
    let next = db.claim(&b, rb, &ctx, 8)?[0].ticket;
    db.complete(&b, next, Completion::Interrupted, 9)?;
    // A is next, but its second run has not had a turn yet.
    assert!(db.claim(&a, a1, &ctx, 10)?.is_empty());
    assert!(db.claim(&b, rb, &ctx, 10)?.is_empty());
    assert_eq!(db.claim(&a, a2, &ctx, 10)?.len(), 1);
    Ok(())
}

#[test]
fn polling_second_owner_first_cannot_steal_the_first_owners_engine() -> Result<()> {
    let (a, plan, ctx) = common::setup();
    let b = peer(&a);
    let mut db = Store::memory()?;
    db.set_limits(SPLIT)?;
    let ra = db.start(&a, "review", &plan, &ctx, 1)?;
    let rb = db.start(&b, "review", &plan, &ctx, 1)?;
    db.enqueue(&a, ra, &ctx, 2)?;
    db.enqueue(&b, rb, &ctx, 3)?;
    // Both plans put Pi first. A scalar cap of one per turn would be insufficient.
    let jobs = db.claim(&b, rb, &ctx, 4)?;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].request.engine, Engine::Codex);
    let jobs = db.claim(&a, ra, &ctx, 4)?;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].request.engine, Engine::Pi);
    assert_eq!(db.available()?.total, 0);
    Ok(())
}

#[test]
fn pool_blockage_yields_global_capacity_without_overriding_resource_fifo() -> Result<()> {
    let (a, plan, mut pooled) = common::setup();
    let b = peer(&a);
    let (_, _, plain) = common::setup();
    let plan = pi_only(plan);
    pooled
        .pools
        .insert("check-req".into(), ["device".into()].into());
    let mut db = Store::memory()?;
    db.set_limits(ONE)?;
    db.set_pool_limit("device", 0)?;
    let head = db.start(&a, "first-device", &plan, &pooled, 1)?;
    let tail = db.start(&b, "second-device", &plan, &pooled, 2)?;
    let other = db.start(&b, "no-device", &plan, &plain, 3)?;
    // Fair queue order conflicts with the older, fixed device queue.
    db.enqueue(&b, tail, &pooled, 4)?;
    db.enqueue(&a, head, &pooled, 5)?;
    let job = db.claim(&b, other, &plain, 6)?[0].ticket;
    db.complete(&b, job, Completion::Interrupted, 7)?;
    db.set_pool_limit("device", 1)?;
    assert!(db.claim(&b, tail, &pooled, 8)?.is_empty());
    let job = db.claim(&a, head, &pooled, 9)?[0].ticket;
    db.complete(&a, job, Completion::Interrupted, 10)?;
    assert_eq!(db.claim(&b, tail, &pooled, 11)?.len(), 1);
    Ok(())
}

#[test]
fn disabled_engine_yields_to_direct_work_then_recovers_its_turn() -> Result<()> {
    let (a, plan, ctx) = common::setup();
    let b = peer(&a);
    let mut db = Store::memory()?;
    db.set_limits(Limits { pi: 0, ..ONE })?;
    let ra = db.start(&a, "pi", &pi_only(plan.clone()), &ctx, 1)?;
    let rb = db.start(&b, "both", &plan, &ctx, 1)?;
    db.enqueue(&a, ra, &ctx, 2)?;
    let jobs = db.claim(&b, rb, &ctx, 3)?;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].request.engine, Engine::Codex);
    db.complete(&b, jobs[0].ticket, Completion::Interrupted, 4)?;
    db.set_limits(ONE)?;
    assert!(db.claim(&b, rb, &ctx, 5)?.is_empty());
    assert_eq!(db.claim(&a, ra, &ctx, 6)?.len(), 1);
    Ok(())
}

#[test]
fn a_full_team_does_not_reserve_more_than_its_local_parallel_limit() -> Result<()> {
    let (a, mut plan, ctx) = common::setup();
    let b = peer(&a);
    let mut db = Store::memory()?;
    plan.team.max_parallel = 1;
    let ra = db.start(&a, "serial", &plan, &ctx, 1)?;
    let rb = db.start(&b, "direct", &plan, &ctx, 1)?;
    db.enqueue(&a, ra, &ctx, 2)?;
    assert_eq!(db.claim(&a, ra, &ctx, 3)?.len(), 1);
    assert_eq!(db.claim(&b, rb, &ctx, 4)?.len(), 1);
    assert_eq!(db.available()?.total, 0);
    Ok(())
}

#[test]
fn optional_batch_cannot_jump_the_queue_or_consume_a_partial_reservation() -> Result<()> {
    let (a, plan, ctx) = common::setup();
    let b = peer(&a);
    let mut db = Store::memory()?;
    db.set_limits(SPLIT)?;
    let ra = db.start(&a, "pi", &pi_only(plan.clone()), &ctx, 1)?;
    db.enqueue(&a, ra, &ctx, 2)?;
    let delegate = |db: &mut Store, now| {
        db.delegate(
            &b,
            "optional",
            &plan,
            &["check-req", "check-tests"],
            &ctx,
            now,
        )
    };
    assert!(matches!(delegate(&mut db, 3), Err(Error::Capacity)));
    assert!(db.runs(&b)?.is_empty());
    assert_eq!(db.available()?, SPLIT);
    let job = db.claim(&a, ra, &ctx, 4)?[0].ticket;
    db.complete(&a, job, Completion::Interrupted, 5)?;
    let (id, jobs) = delegate(&mut db, 6)?;
    assert_eq!(jobs.len(), 2);
    assert_eq!(db.runs(&b)?, vec![id]);
    let (replay, jobs) = delegate(&mut db, 7)?;
    assert_eq!(replay, id);
    assert!(jobs.is_empty());
    Ok(())
}

#[test]
fn odd_slot_rotates_after_reopen_even_when_the_same_window_always_polls_first() -> Result<()> {
    let (a, mut plan, ctx) = common::setup();
    let b = peer(&a);
    let template = &plan.workflow.tasks[0];
    plan.workflow.tasks = (0..6)
        .map(|index| Task {
            id: format!("review-{index}"),
            ..template.clone()
        })
        .collect();
    plan.workflow.finish.after = plan.workflow.tasks.iter().map(|t| t.id.clone()).collect();
    plan.team.max_tasks = 6;
    plan.team.max_parallel = 3;

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("odd-slot.sqlite");
    let mut db = Store::open(&path)?;
    db.set_limits(Limits {
        total: 3,
        pi: 3,
        claude: 0,
        codex: 0,
    })?;
    let ra = db.start(&a, "review", &plan, &ctx, 1)?;
    let rb = db.start(&b, "review", &plan, &ctx, 1)?;
    db.enqueue(&a, ra, &ctx, 2)?;
    db.enqueue(&b, rb, &ctx, 3)?;
    drop(db);

    // Both windows restart between rounds, while both queues stay backlogged.
    // Rotating once per claim call instead of per job always gives A the odd slot.
    for (now, expected) in [(4, (2, 1)), (6, (1, 2))] {
        let mut first = Store::open(&path)?;
        let mut second = Store::open(&path)?;
        let a_jobs = first.claim(&a, ra, &ctx, now)?;
        let b_jobs = second.claim(&b, rb, &ctx, now)?;
        assert_eq!((a_jobs.len(), b_jobs.len()), expected);
        assert_eq!(first.available()?.total, 0);
        for job in a_jobs {
            first.complete(&a, job.ticket, Completion::Interrupted, now + 1)?;
        }
        for job in b_jobs {
            second.complete(&b, job.ticket, Completion::Interrupted, now + 1)?;
        }
        assert_eq!(second.available()?.total, 3);
    }
    Ok(())
}

#[test]
fn newly_approved_sibling_uses_spare_capacity_while_queued_task_waits_for_device() -> Result<()> {
    let (owner, bundle, mut ctx) = common::setup();
    ctx.pools
        .insert("check-req".into(), ["device".into()].into());
    let flow = Flow {
        bundle,
        rules: [(
            "check-tests".into(),
            Rule {
                gate: Some(Gate {
                    prompt: "Run the tests review?".into(),
                    input: None,
                    timeout_seconds: 30,
                }),
                ..Rule::default()
            },
        )]
        .into(),
        optional: vec![],
    };
    let mut db = Store::memory()?;
    db.set_limits(ONE)?;
    db.set_pool_limit("device", 0)?;
    let run = db.start_flow(&owner, "review", &flow, &ctx, 1)?;
    let question = db.snapshot(&owner, run)?.tasks[1]
        .question
        .as_ref()
        .unwrap()
        .id;
    db.enqueue(&owner, run, &ctx, 2)?;
    assert!(db.claim(&owner, run, &ctx, 3)?.is_empty());
    db.decide(&owner, run, question, Decision::Approve, 4)?;
    // Do not refresh the queue. Only check-req was ready when we enqueued.
    let jobs = db.claim(&owner, run, &ctx, 5)?;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].request.task, "check-tests");
    assert_eq!(db.waiting_resources(&owner, run, 5)?, ctx.pools);
    db.complete(&owner, jobs[0].ticket, Completion::Interrupted, 6)?;
    db.set_pool_limit("device", 1)?;
    assert_eq!(db.claim(&owner, run, &ctx, 7)?[0].request.task, "check-req");
    Ok(())
}
