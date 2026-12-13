//! Offline. The trusted host simulates verified exits and synthetic billing
//! receipts. Tests use actual reservations, transactions and persisted balances.
mod common;

use agent_orchestration::{ChargeState::*, *};
use uuid::Uuid;

const CEILING: u64 = 100;

fn peer(owner: &Owner) -> Owner {
    Owner {
        turn: "different-turn".into(),
        ..owner.clone()
    }
}

fn check(db: &Store, owner: &Owner, limit: u64, held: u64, billed: u64) -> Result<()> {
    let budget = db.execution_budget(owner)?.expect("configured budget");
    let available = limit.saturating_sub(billed).saturating_sub(held);
    assert_eq!(
        budget,
        ExecutionBudget {
            limit_microusd: limit,
            per_attempt_microusd: CEILING,
            held_microusd: held,
            billed_microusd: billed,
            available_microusd: available,
        }
    );
    assert_eq!(budget.affordable_attempts(), (available / CEILING) as usize);
    Ok(())
}

#[test]
fn opt_in_must_precede_the_first_run_and_replay_cannot_reset_or_replace_it() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let other = peer(&owner);
    let mut db = Store::memory()?;
    assert_eq!(db.execution_budget(&owner)?, None);
    assert!(matches!(
        db.raise_execution_budget(&owner, 10),
        Err(Error::State)
    ));
    for (cap, ceiling) in [(10, 0), (u64::MAX, 1), (1, u64::MAX)] {
        assert!(matches!(
            db.set_execution_budget(&owner, cap, ceiling),
            Err(Error::Invalid(_))
        ));
    }
    assert_eq!(db.execution_budget(&owner)?, None);
    db.set_execution_budget(&owner, 200, CEILING)?;
    db.set_execution_budget(&owner, 200, CEILING)?;
    let run = db.start(&owner, "first", &plan, &ctx, 1)?;
    let jobs = db.claim(&owner, run, &ctx, 2)?;
    assert_eq!(jobs.len(), 2);
    db.complete(&owner, jobs[0].ticket, Completion::Interrupted, 3)?;
    db.settle_charge(&owner, jobs[0].ticket, Uuid::new_v4(), 23)?;
    db.set_execution_budget(&owner, 200, CEILING)?;
    for (cap, ceiling) in [(201, CEILING), (199, CEILING), (200, CEILING + 1)] {
        assert!(matches!(
            db.set_execution_budget(&owner, cap, ceiling),
            Err(Error::Conflict)
        ));
    }
    check(&db, &owner, 200, 100, 23)?;

    let unpriced = db.start(&other, "first", &plan, &ctx, 4)?;
    assert!(matches!(
        db.set_execution_budget(&other, 100, CEILING),
        Err(Error::State)
    ));
    let free = db.claim(&other, unpriced, &ctx, 5)?.remove(0);
    db.complete(&other, free.ticket, Completion::Interrupted, 6)?;
    assert!(db.attempt_charges(&other, unpriced)?.is_empty());
    assert_eq!(db.execution_budget(&other)?, None);
    assert!(matches!(
        db.settle_charge(&other, free.ticket, Uuid::new_v4(), 1),
        Err(Error::NotFound)
    ));
    Ok(())
}

#[test]
fn raising_an_absolute_limit_is_idempotent_and_preserves_existing_reservations() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let mut db = Store::memory()?;
    db.set_execution_budget(&owner, 0, CEILING)?;
    let run = db.start(&owner, "review", &plan, &ctx, 1)?;
    assert!(db.claim(&owner, run, &ctx, 2)?.is_empty());
    assert!(db.attempt_charges(&owner, run)?.is_empty());
    db.raise_execution_budget(&owner, 199)?;
    db.raise_execution_budget(&owner, 199)?;
    assert_eq!(db.claim(&owner, run, &ctx, 3)?.len(), 1);
    assert!(matches!(
        db.raise_execution_budget(&owner, 198),
        Err(Error::State)
    ));
    assert!(matches!(
        db.raise_execution_budget(&owner, u64::MAX),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        db.set_execution_budget(&owner, 0, CEILING),
        Err(Error::Conflict)
    ));
    check(&db, &owner, 199, 100, 0)?;
    assert!(db.claim(&owner, run, &ctx, 4)?.is_empty());
    db.raise_execution_budget(&owner, 200)?;
    db.raise_execution_budget(&owner, 200)?;
    assert_eq!(db.claim(&owner, run, &ctx, 5)?.len(), 1);
    check(&db, &owner, 200, 200, 0)?;
    Ok(())
}

#[test]
fn receipt_identity_is_global_but_costs_and_tickets_are_scoped_after_restart() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let other = peer(&owner);
    let root = tempfile::tempdir()?;
    let path = root.path().join("ledger.sqlite");
    let mut db = Store::open(&path)?;
    db.set_execution_budget(&owner, 200, CEILING)?;
    db.set_execution_budget(&other, 100, CEILING)?;
    let run = db.start(&owner, "review", &plan, &ctx, 1)?;
    let jobs = db.claim(&owner, run, &ctx, 2)?;
    let (first, second) = (jobs[0].ticket, jobs[1].ticket);
    for job in jobs {
        db.complete(&owner, job.ticket, Completion::Success("ok".into()), 3)?;
    }
    let peer_run = db.start(&other, "review", &plan, &ctx, 4)?;
    let foreign = db.claim(&other, peer_run, &ctx, 5)?[0].ticket;
    db.complete(&other, foreign, Completion::Interrupted, 6)?;
    assert!(db.attempt_charges(&other, run)?.is_empty());
    assert!(db.attempt_charges(&owner, peer_run)?.is_empty());
    assert!(matches!(
        db.settle_charge(&other, first, Uuid::new_v4(), 70),
        Err(Error::NotFound)
    ));
    assert!(matches!(
        db.settle_charge(&owner, first, Uuid::nil(), 70),
        Err(Error::Invalid(_))
    ));
    let receipt = Uuid::new_v4();
    assert!(db.settle_charge(&owner, first, receipt, 70)?);
    drop(db);

    let mut db = Store::open(&path)?;
    assert!(!db.settle_charge(&owner, first, receipt, 70)?);
    assert!(matches!(
        db.settle_charge(&owner, first, receipt, 71),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        db.settle_charge(&owner, first, Uuid::new_v4(), 70),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        db.settle_charge(&owner, second, receipt, 70),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        db.settle_charge(&other, foreign, receipt, 70),
        Err(Error::Conflict)
    ));
    check(&db, &owner, 200, 100, 70)?;
    check(&db, &other, 100, 100, 0)?;
    assert!(db.settle_charge(&owner, second, Uuid::new_v4(), 0)?);
    assert_eq!(
        db.attempt_charges(&owner, run)?,
        [
            AttemptCharge {
                ticket: first,
                ceiling_microusd: CEILING,
                state: Billed {
                    actual_microusd: 70
                }
            },
            AttemptCharge {
                ticket: second,
                ceiling_microusd: CEILING,
                state: Billed { actual_microusd: 0 }
            }
        ]
    );
    check(&db, &owner, 200, 0, 70)?;
    Ok(())
}

#[test]
fn running_uncertain_and_revoked_attempts_remain_held_until_exit_and_settlement() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let mut db = Store::memory()?;
    db.set_execution_budget(&owner, 100, CEILING)?;
    let run = db.start(&owner, "review", &plan, &ctx, 1)?;
    let ticket = db.claim(&owner, run, &ctx, 2)?[0].ticket;
    let receipt = Uuid::new_v4();
    let pending = |db: &mut Store| -> Result<()> {
        assert!(matches!(
            db.settle_charge(&owner, ticket, receipt, 19),
            Err(Error::State)
        ));
        assert_eq!(db.attempt_charges(&owner, run)?[0].state, Held);
        check(db, &owner, 100, 100, 0)
    };
    pending(&mut db)?;
    db.bind(&owner, ticket, "native", 3)?;
    pending(&mut db)?;
    db.complete(&owner, ticket, Completion::Unknown, 4)?;
    pending(&mut db)?;
    assert_eq!(db.revoke_turn(&owner, 5)?, vec![ticket]);
    pending(&mut db)?;
    assert!(matches!(
        db.raise_execution_budget(&owner, 300),
        Err(Error::Unauthorized)
    ));
    assert!(matches!(
        db.set_execution_budget(&owner, 100, CEILING),
        Err(Error::Unauthorized)
    ));
    db.complete(&owner, ticket, Completion::Interrupted, 6)?;
    assert_eq!(db.available()?, Limits::default());
    check(&db, &owner, 100, 100, 0)?;
    assert!(db.settle_charge(&owner, ticket, receipt, 19)?);
    assert!(!db.settle_charge(&owner, ticket, receipt, 19)?);
    check(&db, &owner, 100, 0, 19)?;
    assert!(db.inbox(&owner, run, 0)?.is_empty());
    Ok(())
}

#[test]
fn overage_is_not_clamped_and_only_a_full_new_ceiling_opens_a_slot() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let mut db = Store::memory()?;
    db.set_execution_budget(&owner, 100, CEILING)?;
    let run = db.start(&owner, "review", &plan, &ctx, 1)?;
    let ticket = db.claim(&owner, run, &ctx, 2)?[0].ticket;
    db.complete(&owner, ticket, Completion::Success("ok".into()), 3)?;
    assert_eq!(db.available()?, Limits::default());
    assert!(db.claim(&owner, run, &ctx, 4)?.is_empty());
    check(&db, &owner, 100, 100, 0)?;
    assert!(db.settle_charge(&owner, ticket, Uuid::new_v4(), 151)?);
    check(&db, &owner, 100, 0, 151)?;
    assert_eq!(
        db.attempt_charges(&owner, run)?[0].state,
        Billed {
            actual_microusd: 151
        }
    );
    db.raise_execution_budget(&owner, 250)?;
    assert!(db.claim(&owner, run, &ctx, 5)?.is_empty());
    db.raise_execution_budget(&owner, 251)?;
    assert_eq!(db.claim(&owner, run, &ctx, 6)?.len(), 1);
    check(&db, &owner, 251, 100, 151)?;
    Ok(())
}

#[test]
fn only_a_proven_unsent_dispatch_refunds_its_hold_without_a_receipt() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let mut db = Store::memory()?;
    db.set_execution_budget(&owner, 200, CEILING)?;
    let run = db.start(&owner, "review", &plan, &ctx, 1)?;
    let jobs = db.claim(&owner, run, &ctx, 2)?;
    let (bound, unsent) = (jobs[0].ticket, jobs[1].ticket);
    db.bind(&owner, bound, "native", 3)?;
    db.stop_group(&owner, run, StopReason::User, 4)?;
    assert!(db.discard_unsent(&owner, bound, 5).is_err());
    check(&db, &owner, 200, 200, 0)?;
    db.discard_unsent(&owner, unsent, 6)?;
    assert!(db.discard_unsent(&owner, unsent, 7).is_err());
    assert!(matches!(
        db.settle_charge(&owner, unsent, Uuid::new_v4(), 0),
        Err(Error::Conflict)
    ));
    let charges = db.attempt_charges(&owner, run)?;
    assert_eq!(charges[0].state, Held);
    assert_eq!(charges[1].state, Unsent);
    check(&db, &owner, 200, 100, 0)?;
    db.observe_group_stop(&owner, bound, "native", StopObservation::ExitConfirmed, 8)?;
    assert_eq!(db.available()?, Limits::default());
    check(&db, &owner, 200, 100, 0)?;
    assert!(db.settle_charge(&owner, bound, Uuid::new_v4(), 0)?);
    assert_eq!(
        db.attempt_charges(&owner, run)?[0].state,
        Billed { actual_microusd: 0 }
    );
    check(&db, &owner, 200, 0, 0)?;
    Ok(())
}

#[test]
fn late_receipt_for_an_earlier_try_cannot_settle_its_running_replacement() -> Result<()> {
    let (owner, mut plan, ctx) = common::setup();
    plan.workflow.tasks.truncate(1);
    plan.workflow.finish.after = vec!["check-req".into()];
    let root = tempfile::tempdir()?;
    let path = root.path().join("retry.sqlite");
    let mut db = Store::open(&path)?;
    db.set_execution_budget(&owner, 200, CEILING)?;
    let run = db.start(&owner, "review", &plan, &ctx, 1)?;
    let old = db.claim(&owner, run, &ctx, 2)?[0].ticket;
    db.complete(&owner, old, Completion::Interrupted, 3)?;
    db.retry(&owner, old, &ctx, 4)?;
    let new = db.claim(&owner, run, &ctx, 5)?[0].ticket;
    assert_ne!(old, new);
    db.bind(&owner, new, "replacement", 6)?;
    drop(db);
    let mut db = Store::open(&path)?;
    assert_eq!(db.start(&owner, "review", &plan, &ctx, 7)?, run);
    assert!(db.claim(&owner, run, &ctx, 8)?.is_empty());
    check(&db, &owner, 200, 200, 0)?;
    let receipt = Uuid::new_v4();
    assert!(db.settle_charge(&owner, old, receipt, 38)?);
    assert!(!db.settle_charge(&owner, old, receipt, 38)?);
    check(&db, &owner, 200, 100, 38)?;
    let charges = db.attempt_charges(&owner, run)?;
    assert_eq!(charges.len(), 2);
    assert_eq!(charges[0].ticket, old);
    assert_eq!(
        charges[0].state,
        Billed {
            actual_microusd: 38
        }
    );
    assert_eq!(charges[1].ticket, new);
    assert_eq!(charges[1].state, Held);
    assert_eq!(db.snapshot(&owner, run)?.tasks[0].state, State::Running);
    db.complete(&owner, new, Completion::Success("ok".into()), 9)?;
    assert!(db.settle_charge(&owner, new, Uuid::new_v4(), 22)?);
    check(&db, &owner, 200, 0, 60)?;
    Ok(())
}

#[test]
fn invalid_or_overflowing_currency_totals_do_not_consume_the_receipt_or_release_a_hold()
-> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let mut db = Store::memory()?;
    db.set_execution_budget(&owner, 200, CEILING)?;
    let run = db.start(&owner, "review", &plan, &ctx, 1)?;
    let jobs = db.claim(&owner, run, &ctx, 2)?;
    let (a, b) = (jobs[0].ticket, jobs[1].ticket);
    db.complete(&owner, a, Completion::Interrupted, 3)?;
    db.complete(&owner, b, Completion::Interrupted, 4)?;
    let maximum = i64::MAX as u64;
    let receipt = Uuid::new_v4();
    assert!(matches!(
        db.settle_charge(&owner, a, receipt, u64::MAX),
        Err(Error::Invalid(_))
    ));
    assert!(db.settle_charge(&owner, a, receipt, maximum - 7)?);
    let second = Uuid::new_v4();
    assert!(matches!(
        db.settle_charge(&owner, b, second, 8),
        Err(Error::Invalid(_))
    ));
    check(&db, &owner, 200, 100, maximum - 7)?;
    assert_eq!(db.attempt_charges(&owner, run)?[1].state, Held);
    assert!(db.settle_charge(&owner, b, second, 7)?);
    check(&db, &owner, 200, 0, maximum)?;
    Ok(())
}
