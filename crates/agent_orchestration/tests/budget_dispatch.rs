//! Local SQLite contention, host-supplied price ceilings and mock billing.
//! No provider or model calls.
mod common;
use agent_orchestration::*;
use std::{sync::Barrier, thread, time::Duration};

fn one_task(mut plan: Bundle) -> Bundle {
    plan.workflow.tasks.truncate(1);
    plan.workflow.finish.after = vec!["check-req".into()];
    plan
}

#[test]
fn two_hosts_one_last_hold_even_with_free_engine_slots() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let plan = one_task(plan);
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("spending.sqlite");
    let mut a = Store::open(&path)?;
    let mut b = Store::open(&path)?;
    a.set_execution_budget(&owner, 199, 100)?;
    let first = a.start(&owner, "a", &plan, &ctx, 1)?;
    let second = b.start(&owner, "b", &plan, &ctx, 1)?;
    let barrier = Barrier::new(2);
    let (left, right) = thread::scope(|scope| {
        let h = scope.spawn(|| {
            barrier.wait();
            a.claim(&owner, first, &ctx, 2)
        });
        barrier.wait();
        let other = b.claim(&owner, second, &ctx, 2);
        (h.join().unwrap(), other)
    });
    let mut jobs = left?;
    jobs.extend(right?);
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].cost_ceiling_microusd(), Some(100));
    assert_eq!(a.available()?.total, 1);
    let waiting = if jobs[0].ticket.run() == first {
        second
    } else {
        first
    };
    assert!(b.claim_queued(&owner, waiting, &ctx, 3)?.is_empty());
    assert_eq!(
        a.queue_status(&owner, waiting, 3)?["check-req"].state,
        QueueState::Budget
    );
    assert_eq!(a.execution_budget(&owner)?.unwrap().available_microusd, 99);
    a.discard_unsent(&owner, jobs[0].ticket, 4)?;
    assert_eq!(b.claim(&owner, waiting, &ctx, 5)?.len(), 1);
    Ok(())
}

#[test]
fn optional_batch_never_reserves_only_part_or_recharges_on_replay() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let mut db = Store::memory()?;
    db.set_execution_budget(&owner, 19, 10)?;
    let delegate = |db: &mut Store| {
        db.delegate(
            &owner,
            "auto",
            &plan,
            &["check-req", "check-tests"],
            &ctx,
            1,
        )
    };
    assert!(matches!(delegate(&mut db), Err(Error::Budget)));
    assert!(db.runs(&owner)?.is_empty());
    assert_eq!(db.available()?, Limits::default());
    assert_eq!(db.execution_budget(&owner)?.unwrap().held_microusd, 0);
    db.raise_execution_budget(&owner, 20)?;
    let (id, batch) = delegate(&mut db)?;
    assert_eq!(batch.len(), 2);
    assert!(batch.iter().all(|j| j.cost_ceiling_microusd() == Some(10)));
    assert!(delegate(&mut db)?.1.is_empty());
    assert_eq!(db.execution_budget(&owner)?.unwrap().held_microusd, 20);
    assert_eq!(db.attempt_charges(&owner, id)?.len(), 2);
    Ok(())
}

#[test]
fn sibling_waiting_for_the_last_funded_attempt_beats_direct_and_optional_work() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let plan = one_task(plan);
    let mut db = Store::memory()?;
    db.set_execution_budget(&owner, 10, 10)?;
    let earlier = db.start(&owner, "queued", &plan, &ctx, 1)?;
    let later = db.start(&owner, "direct", &plan, &ctx, 1)?;
    db.enqueue(&owner, earlier, &ctx, 2)?;
    assert_eq!(db.execution_budget(&owner)?.unwrap().held_microusd, 0);
    assert!(db.claim(&owner, later, &ctx, 3)?.is_empty());
    assert!(matches!(
        db.delegate(&owner, "auto", &plan, &["check-req"], &ctx, 3),
        Err(Error::Budget)
    ));
    db.enqueue(&owner, later, &ctx, 4)?;
    assert_eq!(
        db.queue_status(&owner, later, 4)?["check-req"].state,
        QueueState::Budget
    );
    assert_eq!(db.claim(&owner, earlier, &ctx, 5)?.len(), 1);
    assert_eq!(db.available()?.total, 1);
    Ok(())
}

#[test]
fn unfunded_waiter_does_not_block_device_or_parent_resume_but_real_holders_do() -> Result<()> {
    let (a, plan, mut ctx) = common::setup();
    let b = Owner {
        session: "other".into(),
        ..a.clone()
    };
    let plan = one_task(plan);
    ctx.pools
        .insert("check-req".into(), ["device".into()].into());
    let mut db = Store::memory()?;
    db.set_pool_limit("device", 1)?;
    db.set_execution_budget(&a, 0, 10)?;
    let pause = db.reserve_session_at(&a, "parent", Engine::Pi, 0)?.unwrap();
    let t = pause.ticket();
    db.admit_session(&a, pause)?;
    db.observe_session(&a, t, SessionEvent::PauseRequested)?;
    db.observe_session(&a, t, SessionEvent::PauseConfirmed)?;
    let first = db.start(&a, "review", &plan, &ctx, 1)?;
    let next = db.start(&b, "review", &plan, &ctx, 1)?;
    db.enqueue(&a, first, &ctx, 2)?;
    db.enqueue_resume(&a, t, 2)?;
    assert!(db.claim_queued(&a, first, &ctx, 3)?.is_empty());
    let job = db.claim_queued(&b, next, &ctx, 3)?.remove(0);
    let _permit = db.resume_session_at(&a, t, 4)?;
    assert_eq!(db.available()?.total, 0);
    db.raise_execution_budget(&a, 10)?;
    assert_eq!(db.waiting_resources(&a, first, 5)?, ctx.pools);
    db.complete(&b, job.ticket, Completion::Interrupted, 6)?;
    let held = db.claim(&a, first, &ctx, 7)?.remove(0);
    assert_eq!(db.execution_budget(&a)?.unwrap().available_microusd, 0);
    let later = db.start(&b, "later", &plan, &ctx, 8)?;
    assert_eq!(db.waiting_resources(&b, later, 8)?, ctx.pools);
    db.complete(&a, held.ticket, Completion::Unknown, 9)?;
    assert_eq!(db.waiting_resources(&b, later, 9)?, ctx.pools);
    Ok(())
}

struct NoCostControl(Capabilities);
impl ManagedWorker for NoCostControl {
    fn capabilities(&self) -> Result<Capabilities> {
        Ok(self.0.clone())
    }
    fn start(&mut self, _: &str, _: &Request) -> Result<()> {
        panic!("unsupported route started")
    }
    fn poll(&mut self, _: Duration) -> Result<WorkerEvent> {
        panic!("polled before admission")
    }
    fn permit(&mut self) -> Result<()> {
        panic!("unsupported route released")
    }
    fn interrupt(&mut self) -> Result<()> {
        panic!("no worker exists")
    }
}

#[test]
fn worker_without_an_enforceable_ceiling_is_rejected_before_start_and_refunded() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let mut db = Store::memory()?;
    db.set_execution_budget(&owner, 10, 10)?;
    let id = db.start(&owner, "review", &plan, &ctx, 1)?;
    let jobs = db.claim_queued(&owner, id, &ctx, 2)?;
    assert_eq!(jobs.len(), 1);
    let job = jobs.into_iter().next().unwrap();
    let worker = NoCostControl(ctx.routes[&job.request.agent].1.clone());
    assert!(matches!(
        db.supervise(&owner, job, &ctx, worker, || 3),
        Err(Error::Budget)
    ));
    assert_eq!(db.execution_budget(&owner)?.unwrap().available_microusd, 10);
    assert_eq!(
        db.attempt_charges(&owner, id)?[0].state,
        ChargeState::Unsent
    );
    assert_eq!(db.available()?, Limits::default());
    Ok(())
}

#[test]
fn unmetered_shortcuts_cannot_launch_budgeted_work() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let mut db = Store::memory()?;
    db.set_execution_budget(&owner, 10, 10)?;
    let id = db.start(&owner, "review", &plan, &ctx, 1)?;
    assert!(matches!(
        db.run_batch(&owner, id, &ctx, || 2, |_| panic!("budget bypass")),
        Err(Error::Budget)
    ));
    assert!(db.attempt_charges(&owner, id)?.is_empty());
    let job = db.claim(&owner, id, &ctx, 3)?.remove(0);
    assert!(matches!(
        db.admit(&owner, &job, &ctx, "manual", 4),
        Err(Error::Budget)
    ));
    assert_eq!(db.attempt_charges(&owner, id)?[0].state, ChargeState::Held);
    db.discard_unsent(&owner, job.ticket, 5)?;
    assert_eq!(db.execution_budget(&owner)?.unwrap().held_microusd, 0);
    Ok(())
}

#[test]
fn substituted_ticket_cannot_retire_another_workers_reservation() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let mut db = Store::memory()?;
    db.set_execution_budget(&owner, 20, 10)?;
    let id = db.start(&owner, "review", &plan, &ctx, 1)?;
    let mut jobs = db.claim_queued(&owner, id, &ctx, 2)?;
    let mut first = jobs.remove(0);
    let original = first.ticket;
    let sibling = &jobs[0];
    first.ticket = sibling.ticket;
    let worker = NoCostControl(ctx.routes[&first.request.agent].1.clone());
    assert!(matches!(
        db.supervise(&owner, first, &ctx, worker, || 3),
        Err(Error::Unauthorized)
    ));
    let charges = db.attempt_charges(&owner, id)?;
    assert_eq!(charges[0].ticket, original);
    assert_eq!(charges[0].state, ChargeState::Unsent);
    assert_eq!(charges[1].state, ChargeState::Held);
    assert_eq!(charges[1].ticket, sibling.ticket);
    assert_eq!(db.execution_budget(&owner)?.unwrap().held_microusd, 10);
    db.discard_unsent(&owner, sibling.ticket, 4)?;
    Ok(())
}
