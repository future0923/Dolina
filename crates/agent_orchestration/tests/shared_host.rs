//! Multiple projects in one desktop profile share a single SQLite store.
//! Reuse every caller-supplied identifier except the trusted project identity.
mod common;
use agent_orchestration::{SessionEvent::*, *};
use uuid::Uuid;

fn projects() -> (Owner, Owner, Bundle, Context) {
    let (a, mut plan, ctx) = common::setup();
    let b = Owner {
        project: "project-2".into(),
        ..a.clone()
    };
    plan.workflow.tasks.truncate(1);
    plan.workflow.finish.after = vec![plan.workflow.tasks[0].id.clone()];
    (a, b, plan, ctx)
}

#[test]
fn unresolved_session_blocks_another_project_across_restart_until_its_own_exit() -> Result<()> {
    let (a, b, plan, ctx) = projects();
    let root = tempfile::tempdir()?;
    let path = root.path().join("host.sqlite");
    let mut first = Store::open(&path)?;
    let mut second = Store::open(&path)?;
    first.set_limits(Limits {
        total: 1,
        pi: 1,
        codex: 1,
        claude: 1,
    })?;
    let parent = first
        .reserve_session_at(&a, "parent", Engine::Claude, 1)?
        .unwrap();
    let ticket = parent.ticket();
    first.admit_session(&a, parent)?;
    let run = second.start(&b, "review", &plan, &ctx, 2)?;
    assert!(second.claim_queued(&b, run, &ctx, 3)?.is_empty());
    first.observe_session(&a, ticket, Uncertain)?;
    first.revoke_turn(&a, 4)?;
    drop((first, second));

    let mut db = Store::open(&path)?;
    assert!(db.session_should_stop(&a, ticket)?);
    assert!(db.session_leases(&b)?.is_empty());
    assert!(matches!(
        db.observe_session(&b, ticket, Exited),
        Err(Error::NotFound)
    ));
    // Queue priority may expire, but an uncertain process never times out of its slot.
    let now = QUEUE_LEASE_MS + 10;
    assert!(db.claim_queued(&b, run, &ctx, now)?.is_empty());
    assert_eq!(
        db.queue_status(&b, run, now)?["check-req"].state,
        QueueState::GlobalLimit
    );
    db.observe_session(&a, ticket, Exited)?;
    let jobs = db.claim(&b, run, &ctx, now + 1)?;
    assert_eq!(jobs.len(), 1);
    db.complete(&b, jobs[0].ticket, Completion::Success("B".into()), now + 2)?;
    assert_eq!(db.inbox(&b, run, 0)?.len(), 1);
    assert_eq!(db.available()?.total, 1);
    Ok(())
}

#[test]
fn same_operation_in_two_projects_separates_revocation_reports_and_charges() -> Result<()> {
    let (a, b, plan, ctx) = projects();
    let root = tempfile::tempdir()?;
    let path = root.path().join("host.sqlite");
    let mut first = Store::open(&path)?;
    let mut second = Store::open(&path)?;
    first.set_execution_budget(&a, 100, 100)?;
    second.set_execution_budget(&b, 50, 50)?;
    let ra = first.start(&a, "review", &plan, &ctx, 1)?;
    let rb = second.start(&b, "review", &plan, &ctx, 1)?;
    assert_ne!(ra, rb);
    let ta = first.claim(&a, ra, &ctx, 2)?[0].ticket;
    let tb = second.claim(&b, rb, &ctx, 2)?[0].ticket;
    assert_eq!(first.revoke_turn(&a, 3)?, vec![ta]);
    assert_eq!(second.available()?.total, 0);
    assert!(matches!(
        first.complete(&a, tb, Completion::Interrupted, 4),
        Err(Error::NotFound)
    ));
    second.complete(&b, tb, Completion::Success("private B".into()), 4)?;
    first.complete(&a, ta, Completion::Interrupted, 5)?;
    drop((first, second));

    let mut db = Store::open(&path)?;
    assert_eq!(db.runs(&a)?, vec![ra]);
    assert_eq!(db.runs(&b)?, vec![rb]);
    assert!(db.inbox(&a, rb, 0)?.is_empty());
    assert!(db.inbox(&b, ra, 0)?.is_empty());
    assert_eq!(db.inbox(&b, rb, 0)?.len(), 1);
    assert!(db.attempt_charges(&a, rb)?.is_empty());
    let receipt = Uuid::new_v4();
    assert!(matches!(
        db.settle_charge(&a, tb, receipt, 8),
        Err(Error::NotFound)
    ));
    assert!(db.settle_charge(&b, tb, receipt, 8)?);
    assert_eq!(db.execution_budget(&b)?.unwrap().available_microusd, 42);
    assert_eq!(db.execution_budget(&a)?.unwrap().held_microusd, 100);
    assert!(db.settle_charge(&a, ta, Uuid::new_v4(), 0)?);
    assert_eq!(db.execution_budget(&a)?.unwrap().available_microusd, 100);
    Ok(())
}
