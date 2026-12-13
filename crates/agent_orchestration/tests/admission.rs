//! Synthetic dispatches only. No worker, model or credential is needed.
mod common;
#[path = "common/flow.rs"]
mod flow_fixture;

use std::{sync::Barrier, thread};

use agent_orchestration::*;

fn reserve(db: &mut Store) -> Result<(Owner, Context, Dispatch)> {
    let (owner, mut plan, ctx) = common::setup();
    plan.workflow.tasks.truncate(1);
    plan.workflow.finish.after = vec!["check-req".into()];
    let id = db.start(&owner, "review", &plan, &ctx, 1)?;
    let job = db.claim(&owner, id, &ctx, 2)?.pop().unwrap();
    Ok((owner, ctx, job))
}

#[test]
fn every_request_field_and_the_deadline_are_bound() -> Result<()> {
    let edits: &[fn(&mut Dispatch)] = &[
        |j| j.request.agent.push('x'),
        |j| j.request.revision += 1,
        |j| j.request.task.push('x'),
        |j| j.request.engine = Engine::Codex,
        |j| j.request.model.push('x'),
        |j| j.request.agent_instructions.push('x'),
        |j| j.request.task_instructions.push('x'),
        |j| j.request.inputs.get_mut("patch").unwrap().push('x'),
        |j| {
            j.request.tools.insert(Tool::Read);
        },
        |j| j.request.access = Access::ReadOnly,
        |j| j.request.scope = Some("different".into()),
        |j| j.request.timeout_seconds += 1,
        |j| j.deadline_ms += 1,
    ];
    for edit in edits {
        let mut db = Store::memory()?;
        let (owner, ctx, mut job) = reserve(&mut db)?;
        edit(&mut job);
        assert!(matches!(
            db.admit(&owner, &job, &ctx, "native", 3),
            Err(Error::Unauthorized)
        ));
        let snapshot = db.snapshot(&owner, job.ticket.run())?;
        let attempt = snapshot.tasks[0].current().unwrap();
        assert_eq!(attempt.state, State::Dispatching);
        assert!(attempt.native.is_none());
        db.discard_unsent(&owner, job.ticket, 4)?;
        assert_eq!(db.available()?, Limits::default());
    }
    Ok(())
}

#[test]
fn changed_materials_routes_and_newly_exposed_tools_deny_admission() -> Result<()> {
    let mut db = Store::memory()?;
    let (owner, mut ctx, job) = reserve(&mut db)?;
    ctx.inputs.insert("patch".into(), "replacement".into());
    assert!(matches!(
        db.admit(&owner, &job, &ctx, "alt", 4),
        Err(Error::Unauthorized)
    ));
    ctx.inputs.insert("patch".into(), "ONLY_PATCH_37".into());
    let (grant, cap) = ctx.routes.get_mut(&job.request.agent).unwrap();
    grant.model = "other".into();
    cap.model = "other".into();
    assert!(matches!(
        db.admit(&owner, &job, &ctx, "alt", 5),
        Err(Error::Unauthorized)
    ));
    let (_, _, mut fresh) = common::setup();
    fresh
        .routes
        .get_mut(&job.request.agent)
        .unwrap()
        .1
        .extra_tools
        .insert("view_image".into());
    assert!(matches!(
        db.admit(&owner, &job, &fresh, "alt", 6),
        Err(Error::Policy(PolicyError::Tools))
    ));
    fresh.routes.clear();
    assert!(matches!(
        db.admit(&owner, &job, &fresh, "alt", 7),
        Err(Error::Unauthorized)
    ));
    db.discard_unsent(&owner, job.ticket, 8)?;
    assert_eq!(
        db.snapshot(&owner, job.ticket.run())?.tasks[0].state,
        State::Failed
    );
    Ok(())
}

fn gated(db: &mut Store) -> Result<(Owner, Context, Dispatch, u64)> {
    let (owner, mut flow, mut ctx) = flow_fixture::setup();
    flow.rules
        .get_mut("fix-plan")
        .unwrap()
        .gate
        .as_mut()
        .unwrap()
        .timeout_seconds = 1;
    let id = db.start_flow(&owner, "review", &flow, &ctx, 0)?;
    let jobs = db.claim(&owner, id, &ctx, 1)?;
    db.complete(
        &owner,
        jobs[0].ticket,
        Completion::Success(r#"{"needs-fix":true,"finding":"reuse key"}"#.into()),
        2,
    )?;
    db.complete(
        &owner,
        jobs[1].ticket,
        Completion::Success(r#"{"coverage":"retry"}"#.into()),
        3,
    )?;
    let snapshot = db.snapshot(&owner, id)?;
    let q = snapshot.tasks[2].question.as_ref().unwrap();
    db.decide(&owner, id, q.id, Decision::Provide("private note 123"), 4)?;
    ctx.answers.insert(q.id, "private note 123".into());
    let job = db.claim(&owner, id, &ctx, 5)?.pop().unwrap();
    assert!(q.expires_ms < job.deadline_ms);
    Ok((owner, ctx, job, q.expires_ms))
}

#[test]
fn approval_and_materialized_fields_stay_pinned_after_claim() -> Result<()> {
    let mut db = Store::memory()?;
    let (owner, mut ctx, mut job, expiry) = gated(&mut db)?;
    for key in ["note", "issue", "gaps"] {
        let text = job.request.inputs.get_mut(key).unwrap();
        text.push('x');
        assert!(matches!(
            db.admit(&owner, &job, &ctx, "denied", 8),
            Err(Error::Unauthorized)
        ));
        job.request.inputs.get_mut(key).unwrap().pop();
    }
    let transfers = std::mem::take(&mut ctx.transfers);
    assert!(matches!(
        db.admit(&owner, &job, &ctx, "denied", 8),
        Err(Error::Unauthorized)
    ));
    ctx.transfers = transfers;
    ctx.answers.values_mut().next().unwrap().push('x');
    assert!(matches!(
        db.admit(&owner, &job, &ctx, "denied", 8),
        Err(Error::Unauthorized)
    ));
    ctx.answers.values_mut().next().unwrap().pop();
    db.admit(&owner, &job, &ctx, "approved", expiry - 1)?;
    assert!(!db.should_interrupt(&owner, job.ticket, expiry)?);
    Ok(())
}

#[test]
fn expiry_survives_reopen_and_clock_rollback_without_leaking_answers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("jobs.sqlite");
    let (owner, ctx, job, expiry) = gated(&mut Store::open(&path)?)?;
    let ticket = job.ticket;
    let mut db = Store::open(&path)?;
    assert!(db.should_interrupt(&owner, ticket, expiry)?);
    assert!(matches!(
        db.admit(&owner, &job, &ctx, "late", expiry),
        Err(Error::Unauthorized)
    ));
    drop(db);
    let mut db = Store::open(&path)?;
    assert!(db.admit(&owner, &job, &ctx, "earlier", expiry - 1).is_err());
    db.discard_unsent(&owner, ticket, expiry)?;
    assert_eq!(
        db.snapshot(&owner, ticket.run())?.tasks[2].state,
        State::Expired
    );
    assert_eq!(db.available()?, Limits::default());
    assert!(!String::from_utf8_lossy(&std::fs::read(path)?).contains("private note 123"));
    Ok(())
}

#[test]
fn concurrent_final_release_has_only_one_winner_including_after_restart() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("jobs.sqlite");
    let (owner, ctx, job) = reserve(&mut Store::open(&path)?)?;
    let connections = [Store::open(&path)?, Store::open(&path)?];
    let start = Barrier::new(2);
    let contenders = ["worker-a", "worker-b"];
    let releases = thread::scope(|scope| {
        let (barrier, owner, ctx, job) = (&start, &owner, &ctx, &job);
        let mut names = contenders.iter();
        connections
            .map(|mut db| {
                let native = *names.next().unwrap();
                scope.spawn(move || {
                    barrier.wait();
                    db.admit(owner, job, ctx, native, 3)
                })
            })
            .map(|handle| handle.join().unwrap())
    });
    assert!(matches!(
        releases,
        [Ok(()), Err(Error::State)] | [Err(Error::State), Ok(())]
    ));
    let native = contenders[usize::from(releases[1].is_ok())];
    let mut db = Store::open(&path)?;
    let ticket = job.ticket;
    let snapshot = db.snapshot(&owner, ticket.run())?;
    let a = snapshot.tasks[0].current().unwrap();
    assert_eq!(a.native.as_deref(), Some(native));
    assert_eq!(a.state, State::Running);
    assert!(db.admit(&owner, &job, &ctx, native, 4).is_err());
    assert!(db.discard_unsent(&owner, ticket, 5).is_err());
    assert!(!db.should_interrupt(&owner, ticket, 6)?);
    db.stop(&owner, ticket.run(), None, StopReason::User, 7)?;
    assert!(db.should_interrupt(&owner, ticket, 8)?);
    assert!(db.discard_unsent(&owner, ticket, 9).is_err());
    assert_eq!(db.available()?.total, 1);
    db.complete(&owner, ticket, Completion::Interrupted, 10)?;
    assert_eq!(db.available()?, Limits::default());
    Ok(())
}

#[test]
fn timeout_poll_is_read_only_and_discard_observes_the_stop_reason() -> Result<()> {
    let mut db = Store::memory()?;
    let (owner, ctx, job) = reserve(&mut db)?;
    let ticket = job.ticket;
    assert!(!db.should_interrupt(&owner, ticket, job.deadline_ms - 1)?);
    assert!(db.should_interrupt(&owner, ticket, job.deadline_ms)?);
    assert_eq!(
        db.snapshot(&owner, ticket.run())?.tasks[0].state,
        State::Dispatching
    );
    assert!(
        db.admit(&owner, &job, &ctx, "late", job.deadline_ms)
            .is_err()
    );
    assert_eq!(
        db.snapshot(&owner, ticket.run())?.tasks[0].state,
        State::Stopping
    );
    db.discard_unsent(&owner, ticket, job.deadline_ms)?;
    assert_eq!(
        db.snapshot(&owner, ticket.run())?.tasks[0].state,
        State::TimedOut
    );
    assert!(db.discard_unsent(&owner, ticket, job.deadline_ms).is_err());
    assert_eq!(db.available()?, Limits::default());
    Ok(())
}

#[test]
fn revocation_is_visible_across_connections_before_network_send() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("jobs.sqlite");
    let mut db = Store::open(&path)?;
    let (owner, ctx, job) = reserve(&mut db)?;
    let ticket = job.ticket;
    let mut foreign = owner.clone();
    foreign.turn.push('x');
    assert!(matches!(
        db.admit(&foreign, &job, &ctx, "native", 3),
        Err(Error::NotFound)
    ));
    assert_eq!(Store::open(&path)?.revoke_turn(&owner, 4)?, vec![ticket]);
    assert!(db.should_interrupt(&owner, ticket, 5)?);
    assert!(matches!(
        db.admit(&owner, &job, &ctx, "native", 6),
        Err(Error::Unauthorized)
    ));
    db.discard_unsent(&owner, ticket, 7)?;
    assert_eq!(
        db.snapshot(&owner, ticket.run())?.tasks[0].state,
        State::Cancelled
    );
    assert!(db.inbox(&owner, ticket.run(), 0)?.is_empty());
    assert_eq!(db.available()?, Limits::default());
    Ok(())
}

#[test]
fn uncertain_or_stale_tickets_cannot_launch_or_release_slots() -> Result<()> {
    let mut db = Store::memory()?;
    let (owner, ctx, job) = reserve(&mut db)?;
    let ticket = job.ticket;
    db.complete(&owner, ticket, Completion::Unknown, 3)?;
    assert!(db.should_interrupt(&owner, ticket, 4)?);
    assert!(db.admit(&owner, &job, &ctx, "native", 4).is_err());
    assert!(db.discard_unsent(&owner, ticket, 4).is_err());
    assert_eq!(db.available()?.total, 1);
    db.complete(&owner, ticket, Completion::Interrupted, 5)?;
    db.retry(&owner, ticket, &ctx, 6)?;
    let retry = db.claim(&owner, ticket.run(), &ctx, 7)?.pop().unwrap();
    assert!(db.admit(&owner, &job, &ctx, "stale", 8).is_err());
    assert!(db.discard_unsent(&owner, ticket, 8).is_err());
    assert!(db.should_interrupt(&owner, ticket, 8)?);
    assert!(!db.should_interrupt(&owner, retry.ticket, 8)?);
    db.admit(&owner, &retry, &ctx, "retry", 9)?;
    Ok(())
}

#[test]
fn a_user_stop_before_binding_and_a_late_binding_have_distinct_cleanup_paths() -> Result<()> {
    for late in [false, true] {
        let mut db = Store::memory()?;
        let (owner, ctx, job) = reserve(&mut db)?;
        let ticket = job.ticket;
        db.stop(
            &owner,
            ticket.run(),
            Some(&job.request.task),
            StopReason::User,
            3,
        )?;
        assert!(db.should_interrupt(&owner, ticket, 4)?);
        assert!(db.admit(&owner, &job, &ctx, "never", 4).is_err());
        if late {
            db.bind(&owner, ticket, "observed", 5)?;
            assert!(db.discard_unsent(&owner, ticket, 6).is_err());
            assert_eq!(db.available()?.total, 1);
            db.complete(&owner, ticket, Completion::Interrupted, 7)?;
        } else {
            db.discard_unsent(&owner, ticket, 6)?;
        }
        assert_eq!(db.available()?, Limits::default());
        assert_eq!(
            db.snapshot(&owner, ticket.run())?.tasks[0].state,
            State::Cancelled
        );
    }
    Ok(())
}
