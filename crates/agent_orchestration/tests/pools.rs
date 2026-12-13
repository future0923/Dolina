//! Host resources are synthetic. No real ports, processes or credentials.
mod common;
use agent_orchestration::*;

fn pooled() -> (Owner, Bundle, Context) {
    let (owner, mut plan, mut ctx) = common::setup();
    plan.workflow.tasks.truncate(1);
    plan.workflow.finish.after = vec!["check-req".into()];
    ctx.pools
        .insert("check-req".into(), ["device".into()].into());
    (owner, plan, ctx)
}
#[test]
fn fifo_survives_reopen_and_uncertain_holders_keep_their_place() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("pools.sqlite");
    let (owner, plan, ctx) = pooled();
    let other = Owner {
        turn: "peer".into(),
        ..owner.clone()
    };
    let mut db = Store::open(&path)?;
    db.set_pool_limit("device", 1)?;
    let first = db.start(&owner, "first", &plan, &ctx, 1)?;
    let next = db.start(&other, "second", &plan, &ctx, 2)?;
    drop(db);
    let mut second = Store::open(&path)?;
    let mut db = Store::open(&path)?;
    assert_eq!(second.waiting_resources(&other, next, 3)?, ctx.pools);
    assert!(second.waiting_resources(&owner, next, 3).is_err());
    assert!(second.claim(&other, next, &ctx, 3)?.is_empty());
    let ticket = db.claim(&owner, first, &ctx, 4)?[0].ticket;
    db.complete(&owner, ticket, Completion::Unknown, 5)?;
    assert_eq!(second.available()?.total, 1);
    assert!(second.claim(&other, next, &ctx, 6)?.is_empty());
    db.revoke_turn(&owner, 7)?;
    assert!(second.claim(&other, next, &ctx, 8)?.is_empty());
    db.complete(&owner, ticket, Completion::Interrupted, 9)?;
    assert_eq!(second.claim(&other, next, &ctx, 10)?.len(), 1);
    Ok(())
}

#[test]
fn requirements_are_atomic_pinned_and_shared_with_optional_delegation() -> Result<()> {
    let (owner, plan, mut ctx) = common::setup();
    let mut db = Store::memory()?;
    db.set_pool_limit("device", 1)?;
    ctx.pools
        .insert("check-req".into(), ["device".into(), "build".into()].into());
    ctx.pools
        .insert("check-tests".into(), ["device".into()].into());
    assert!(db.start(&owner, "unknown", &plan, &ctx, 1).is_err());
    assert!(db.runs(&owner)?.is_empty());
    db.set_pool_limit("build", 0)?;
    assert!(matches!(
        db.delegate(
            &owner,
            "batch",
            &plan,
            &["check-req", "check-tests"],
            &ctx,
            1
        ),
        Err(Error::Capacity)
    ));
    assert!(db.runs(&owner)?.is_empty());
    let id = db.start(&owner, "explicit", &plan, &ctx, 2)?;
    let waits = db.waiting_resources(&owner, id, 3)?;
    assert!(waits["check-req"].contains("build"));
    assert!(waits["check-tests"].contains("device"));
    assert!(db.claim(&owner, id, &ctx, 3)?.is_empty());
    assert_eq!(db.available()?, Limits::default());
    db.set_pool_limit("build", 1)?;
    let required = ctx.pools.remove("check-req").unwrap();
    assert!(matches!(
        db.claim(&owner, id, &ctx, 4),
        Err(Error::Unauthorized)
    ));
    ctx.pools.insert("check-req".into(), required);
    let jobs = db.claim(&owner, id, &ctx, 5)?;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].request.task, "check-req");
    db.complete(&owner, jobs[0].ticket, Completion::Interrupted, 6)?;
    assert_eq!(
        db.claim(&owner, id, &ctx, 7)?[0].request.task,
        "check-tests"
    );
    Ok(())
}

#[test]
fn pending_approval_takes_no_resource_and_expiry_cannot_block_other_owners() -> Result<()> {
    let (owner, plan, ctx) = pooled();
    let flow = Flow {
        bundle: plan.clone(),
        rules: [(
            "check-req".into(),
            Rule {
                gate: Some(Gate {
                    prompt: "Proceed?".into(),
                    input: None,
                    timeout_seconds: 1,
                }),
                ..Default::default()
            },
        )]
        .into(),
        optional: vec![],
    };
    let mut db = Store::memory()?;
    db.set_pool_limit("device", 1)?;
    let first = db.start_flow(&owner, "blocked", &flow, &ctx, 1)?;
    let q = db.snapshot(&owner, first)?.tasks[0]
        .question
        .as_ref()
        .unwrap()
        .id;
    let second = db.start(&owner, "second", &plan, &ctx, 2)?;
    let job = db.claim(&owner, second, &ctx, 3)?[0].ticket;
    db.decide(&owner, first, q, Decision::Approve, 4)?;
    let third = db.start(&owner, "third", &plan, &ctx, 5)?;
    db.complete(&owner, job, Completion::Interrupted, 6)?;
    assert!(db.claim(&owner, third, &ctx, 7)?.is_empty());
    assert_eq!(db.claim(&owner, third, &ctx, 1001)?.len(), 1);
    assert!(db.claim(&owner, first, &ctx, 1002)?.is_empty());
    assert_eq!(db.snapshot(&owner, first)?.tasks[0].state, State::Expired);
    Ok(())
}

#[test]
fn new_round_requeues_behind_peers_and_unrelated_work_can_run() -> Result<()> {
    let (owner, plan, ctx) = pooled();
    let flow = Flow {
        bundle: plan.clone(),
        rules: [(
            "check-req".into(),
            Rule {
                repeat: Some(Repeat {
                    field: "done".into(),
                    until: Scalar::Bool(true),
                    max_rounds: 3,
                    feedback: None,
                }),
                ..Default::default()
            },
        )]
        .into(),
        optional: vec![],
    };
    let mut db = Store::memory()?;
    db.set_pool_limit("device", 1)?;
    let first = db.start_flow(&owner, "first", &flow, &ctx, 1)?;
    let job = db.claim(&owner, first, &ctx, 2)?[0].ticket;
    let second = db.start(&owner, "second", &plan, &ctx, 3)?;
    let (_, _, free) = common::setup();
    let unrelated = db.start(&owner, "third", &plan, &free, 4)?;
    assert_eq!(db.claim(&owner, unrelated, &free, 5)?.len(), 1);
    db.complete(
        &owner,
        job,
        Completion::Success(r#"{"done":false}"#.into()),
        6,
    )?;
    assert!(db.claim(&owner, first, &ctx, 7)?.is_empty());
    assert_eq!(db.claim(&owner, second, &ctx, 8)?.len(), 1);
    Ok(())
}

#[test]
fn misspelled_task_id_cannot_drop_a_resource_requirement() -> Result<()> {
    let (owner, plan, mut ctx) = pooled();
    let mut db = Store::memory()?;
    db.set_pool_limit("device", 0)?;
    ctx.pools.insert("typo".into(), ["device".into()].into());
    assert!(db.start(&owner, "invalid", &plan, &ctx, 1).is_err());
    assert!(db.runs(&owner)?.is_empty());
    Ok(())
}
