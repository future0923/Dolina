mod common;

use std::{sync::Barrier, thread};

use agent_orchestration::*;
use uuid::Uuid;

fn gated() -> (Owner, Flow, Context) {
    let (owner, mut bundle, ctx) = common::setup();
    let optional = vec![bundle.workflow.tasks.pop().unwrap()];
    bundle.workflow.finish.after = vec!["check-req".into()];
    let rule = Rule {
        gate: Some(Gate {
            prompt: "PRIVATE QUESTION".into(),
            input: None,
            timeout_seconds: 5,
        }),
        ..Rule::default()
    };
    let flow = Flow {
        bundle,
        rules: [("check-req".into(), rule)].into(),
        optional,
    };
    (owner, flow, ctx)
}

fn delivered(db: &mut Store, owner: &Owner, operation: &str) -> Result<Uuid> {
    let (_, plan, ctx) = common::setup();
    let id = db.start(owner, operation, &plan, &ctx, 1)?;
    for job in db.claim(owner, id, &ctx, 2)? {
        db.complete(
            owner,
            job.ticket,
            Completion::Success("private report".into()),
            3,
        )?;
    }
    Ok(id)
}

#[test]
fn approval_and_seal_hints_are_non_consuming_and_expire() -> Result<()> {
    let (owner, flow, ctx) = gated();
    let mut db = Store::memory()?;
    let run = db.start_flow(&owner, "ask", &flow, &ctx, 20)?;
    let initial = db.snapshot(&owner, run)?;
    let question = initial.tasks[0].question.as_ref().unwrap().id;
    let ask = Attention::Awaiting {
        run,
        task: "check-req".into(),
        question,
        expires_ms: 5020,
    };
    assert_eq!(db.attention(&owner, 21)?, std::slice::from_ref(&ask));
    assert_eq!(db.attention(&owner, 5019)?, [ask]);
    assert!(matches!(
        db.attention(&owner, 5020)?.as_slice(),
        [Attention::Seal { run: id, .. }] if id == &run
    ));
    assert_eq!(db.snapshot(&owner, run)?.tasks[0].state, State::Awaiting);
    db.decide(&owner, run, question, Decision::Approve, 5020)
        .unwrap_err();
    assert_eq!(db.snapshot(&owner, run)?.tasks[0].state, State::Expired);
    assert_eq!(
        db.attention(&owner, 20)?,
        [Attention::Seal {
            run,
            deadline_ms: initial.deadline_ms,
        }]
    );
    assert!(db.attention(&owner, initial.deadline_ms)?.is_empty());
    assert!(db.inbox(&owner, run, 0)?.is_empty());
    db.seal(&owner, run, 5021)?;
    assert_eq!(
        db.attention(&owner, 5022)?,
        [Attention::Delivery { run, version: 1 }]
    );
    Ok(())
}

#[test]
fn reconciliation_survives_restart_and_only_seals_after_all_work() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("recovery.sqlite");
    let (owner, flow, ctx) = gated();
    let mut db = Store::open(&path)?;
    let run = db.start_flow(&owner, "check", &flow, &ctx, 1)?;
    let question = db.snapshot(&owner, run)?.tasks[0]
        .question
        .as_ref()
        .unwrap()
        .id;
    db.decide(&owner, run, question, Decision::Approve, 2)?;
    assert!(db.attention(&owner, 3)?.is_empty());
    let ticket = db.claim(&owner, run, &ctx, 4)?[0].ticket;
    db.bind(&owner, ticket, "private handle", 5)?;
    db.complete(&owner, ticket, Completion::Unknown, 6)?;
    drop(db);

    let mut db = Store::open(path)?;
    assert_eq!(
        db.attention(&owner, u64::MAX)?,
        [Attention::Uncertain {
            ticket,
            task: "check-req".into(),
        }]
    );
    db.complete(
        &owner,
        ticket,
        Completion::Success("private report".into()),
        7,
    )?;
    assert!(matches!(db.attention(&owner,8)?.as_slice(),[Attention::Seal{run: id,..}] if id==&run));
    db.append(&owner, run, "choose", &["check-tests"], &ctx, 9)?;
    assert!(db.attention(&owner, 10)?.is_empty());
    let next = db.claim(&owner, run, &ctx, 11)?[0].ticket;
    db.complete(&owner, next, Completion::Interrupted, 12)?;
    assert_eq!(
        db.attention(&owner, 13)?,
        [Attention::Delivery { run, version: 1 }]
    );
    Ok(())
}

#[test]
fn only_contiguous_versions_advance_the_cursor_and_reports_remain_readable() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("inbox.sqlite");
    let (owner, plan, ctx) = common::setup();
    let mut db = Store::open(&path)?;
    let run = db.start(&owner, "first", &plan, &ctx, 1)?;
    assert!(matches!(db.acknowledge(&owner, run, 1), Err(Error::State)));
    let jobs = db.claim(&owner, run, &ctx, 2)?;
    let ticket = jobs[0].ticket;
    db.complete(&owner, ticket, Completion::Interrupted, 3)?;
    db.complete(
        &owner,
        jobs[1].ticket,
        Completion::Success("kept".into()),
        4,
    )?;
    db.retry(&owner, ticket, &ctx, 5)?;
    let first = Attention::Delivery { run, version: 1 };
    assert_eq!(db.attention(&owner, 6)?, std::slice::from_ref(&first));
    let retry = db.claim(&owner, run, &ctx, 7)?[0].ticket;
    db.complete(&owner, retry, Completion::Success("new".into()), 8)?;
    let other = delivered(&mut db, &owner, "second")?;
    let second = Attention::Delivery { run, version: 2 };
    let independent = Attention::Delivery {
        run: other,
        version: 1,
    };
    for version in [0, 2, 3, u32::MAX] {
        assert!(matches!(
            db.acknowledge(&owner, run, version),
            Err(Error::State)
        ));
    }
    assert_eq!(
        db.attention(&owner, 9)?,
        [first, second.clone(), independent.clone()]
    );
    assert!(db.acknowledge(&owner, run, 1)?);
    drop(db);

    let mut db = Store::open(path)?;
    assert_eq!(db.attention(&owner, 10)?, [second, independent.clone()]);
    assert!(!db.acknowledge(&owner, run, 1)?);
    assert!(db.acknowledge(&owner, run, 2)?);
    assert!(!db.acknowledge(&owner, run, 1)?);
    assert_eq!(db.attention(&owner, 11)?, [independent]);
    assert_eq!(db.inbox(&owner, run, 0)?.len(), 2);
    Ok(())
}

#[test]
fn simultaneous_acknowledgements_have_one_winner() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("race.sqlite");
    let (owner, _, _) = common::setup();
    let mut db = Store::open(&path)?;
    let run = delivered(&mut db, &owner, "race")?;
    let barrier = Barrier::new(2);
    let connections = [Store::open(&path)?, Store::open(&path)?];
    let who = &owner;
    let wait = &barrier;
    let [a, b] = thread::scope(|scope| {
        connections
            .map(|mut reader| {
                scope.spawn(move || {
                    wait.wait();
                    reader.acknowledge(who, run, 1)
                })
            })
            .map(|t| t.join().unwrap())
    });
    assert_ne!(a?, b?);
    assert!(db.attention(&owner, 10)?.is_empty());
    Ok(())
}

#[test]
fn full_parent_identity_and_revocation_protect_actions_and_cursors() -> Result<()> {
    let (owner, flow, ctx) = gated();
    let mut db = Store::memory()?;
    let run = delivered(&mut db, &owner, "delivery")?;
    db.start_flow(&owner, "pending", &flow, &ctx, 9)?;
    assert_eq!(db.attention(&owner, 10)?.len(), 2);
    for stranger in [
        Owner {
            project: "other".into(),
            ..owner.clone()
        },
        Owner {
            session: "other".into(),
            ..owner.clone()
        },
        Owner {
            stage: "other".into(),
            ..owner.clone()
        },
        Owner {
            turn: "other".into(),
            ..owner.clone()
        },
    ] {
        assert!(db.attention(&stranger, 10)?.is_empty());
        assert!(matches!(
            db.acknowledge(&stranger, run, 1),
            Err(Error::NotFound)
        ));
    }
    let other = Owner {
        turn: "other".into(),
        ..owner.clone()
    };
    let unaffected = delivered(&mut db, &other, "delivery")?;
    db.revoke_turn(&owner, 11)?;
    assert!(db.attention(&owner, 12)?.is_empty());
    assert!(matches!(
        db.acknowledge(&owner, run, 1),
        Err(Error::NotFound)
    ));
    assert_eq!(
        db.attention(&other, 12)?,
        [Attention::Delivery {
            run: unaffected,
            version: 1
        }]
    );
    assert!(db.acknowledge(&other, unaffected, 1)?);
    Ok(())
}

#[test]
fn quiet_progress_does_not_wake_a_parent_but_a_question_does() -> Result<()> {
    use std::time::Duration;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("notify.sqlite");
    let (owner, plan, ctx) = common::setup();
    let mut db = Store::open(&path)?;
    let observer = Store::open(&path)?;
    let run = db.start(&owner, "team", &plan, &ctx, 1)?;
    let job = db.claim(&owner, run, &ctx, 2)?.remove(0);
    db.admit(&owner, &job, &ctx, "session", 3)?;
    db.report_progress(&owner, job.ticket, Uuid::new_v4(), "running", 4)?;
    assert!(
        observer
            .wait_for_attention(&owner, &[], Duration::ZERO, || 4)?
            .is_none()
    );
    let question = Uuid::new_v4();
    let items = thread::scope(|scope| -> Result<_> {
        let actor =
            scope.spawn(|| db.ask_member_question(&owner, job.ticket, question, "Which case?", 5));
        let items = observer.wait_for_attention(&owner, &[], Duration::from_secs(2), || 6)?;
        assert!(actor.join().unwrap()?);
        Ok(items.unwrap())
    })?;
    assert_eq!(
        items,
        [Attention::Question {
            ticket: job.ticket,
            question
        }]
    );
    db.answer_member_question(&owner, job.ticket, question, "timeout", 7)?;
    assert_eq!(
        observer.wait_for_attention(&owner, &items, Duration::ZERO, || 8)?,
        Some(vec![])
    );
    Ok(())
}
