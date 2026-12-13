//! Two independent SQLite connections emulate two windows. All inputs and
//! outcomes are synthetic. No process, provider or application is needed.
mod common;
use std::{path::Path, sync::Barrier, thread};

use agent_orchestration::*;

fn gated() -> (Owner, Flow, Context) {
    let (owner, mut bundle, ctx) = common::setup();
    bundle.workflow.tasks.truncate(1);
    bundle.workflow.finish.after = vec!["check-req".into()];
    let gate = Gate {
        prompt: "Approve this review?".into(),
        input: None,
        timeout_seconds: 30,
    };
    let rule = Rule {
        gate: Some(gate),
        ..Rule::default()
    };
    (
        owner,
        Flow {
            bundle,
            rules: [("check-req".into(), rule)].into(),
            optional: vec![],
        },
        ctx,
    )
}

fn race<T: Send>(
    path: &Path,
    action: impl Fn(&mut Store) -> Result<T> + Sync,
) -> Result<[Result<T>; 2]> {
    let connections = [Store::open(path)?, Store::open(path)?];
    let gate = Barrier::new(2);
    let action = &action;
    let gate = &gate;
    Ok(thread::scope(|scope| {
        connections
            .map(|mut db| {
                scope.spawn(move || {
                    gate.wait();
                    action(&mut db)
                })
            })
            .map(|worker| worker.join().expect("SQLite worker panicked"))
    }))
}

#[test]
fn concurrent_replies_consume_the_question_once() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("queue.sqlite");
    let (owner, flow, ctx) = gated();
    let mut db = Store::open(&path)?;
    let id = db.start_flow(&owner, "approve-once", &flow, &ctx, 1)?;
    let question = db.snapshot(&owner, id)?.tasks[0]
        .question
        .as_ref()
        .unwrap()
        .id;
    let results = race(&path, |connection| {
        connection.decide(&owner, id, question, Decision::Approve, 2)
    })?;
    assert!(matches!(
        results,
        [Ok(()), Err(Error::Stale)] | [Err(Error::Stale), Ok(())]
    ));
    assert_eq!(db.available()?, Limits::default());
    let batches = race(&path, |connection| connection.claim(&owner, id, &ctx, 3))?;
    let [first, second] = batches;
    assert_eq!(first?.len() + second?.len(), 1);
    let snapshot = db.snapshot(&owner, id)?;
    assert_eq!(snapshot.tasks[0].attempts.len(), 1);
    assert_eq!(snapshot.tasks[0].attempts[0].authorization, Some(question));
    Ok(())
}

#[test]
fn restart_keeps_a_decision_but_retry_needs_a_new_one() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("queue.sqlite");
    let (owner, flow, ctx) = gated();
    let mut db = Store::open(&path)?;
    let id = db.start_flow(&owner, "reopen", &flow, &ctx, 1)?;
    let old = db.snapshot(&owner, id)?.tasks[0]
        .question
        .as_ref()
        .unwrap()
        .id;
    db.decide(&owner, id, old, Decision::Approve, 2)?;
    drop(db);
    let mut db = Store::open(&path)?;
    let work = db.claim(&owner, id, &ctx, 3)?;
    assert_eq!(work.len(), 1);
    db.complete(&owner, work[0].ticket, Completion::Interrupted, 4)?;
    db.retry(&owner, work[0].ticket, &ctx, 5)?;
    drop(db);
    let mut db = Store::open(&path)?;
    let snapshot = db.snapshot(&owner, id)?;
    assert_eq!(snapshot.tasks[0].state, State::Awaiting);
    let fresh = snapshot.tasks[0].question.as_ref().unwrap();
    assert_ne!(fresh.id, old);
    assert!(!fresh.approved);
    assert!(matches!(
        db.decide(&owner, id, old, Decision::Approve, 6),
        Err(Error::Stale)
    ));
    assert!(db.claim(&owner, id, &ctx, 7)?.is_empty());
    db.decide(&owner, id, fresh.id, Decision::Approve, 8)?;
    let next = db.claim(&owner, id, &ctx, 9)?;
    assert_eq!(next.len(), 1);
    assert_ne!(next[0].ticket, work[0].ticket);
    Ok(())
}

#[test]
fn revoking_an_approved_turn_prevents_dispatch_after_reopen() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("queue.sqlite");
    let (owner, flow, ctx) = gated();
    let mut db = Store::open(&path)?;
    let id = db.start_flow(&owner, "revoke", &flow, &ctx, 1)?;
    let q = db.snapshot(&owner, id)?.tasks[0]
        .question
        .as_ref()
        .unwrap()
        .id;
    db.decide(&owner, id, q, Decision::Approve, 2)?;
    assert!(Store::open(&path)?.revoke_turn(&owner, 3)?.is_empty());
    drop(db);
    let mut db = Store::open(&path)?;
    assert!(db.decide(&owner, id, q, Decision::Approve, 4).is_err());
    assert!(db.claim(&owner, id, &ctx, 5)?.is_empty());
    assert!(db.inbox(&owner, id, 0)?.is_empty());
    let snapshot = db.snapshot(&owner, id)?;
    assert_eq!(snapshot.outcome, Some(Outcome::Cancelled));
    assert!(snapshot.tasks[0].attempts.is_empty());
    assert_eq!(db.available()?, Limits::default());
    Ok(())
}

#[test]
fn approved_work_that_expired_while_queued_is_not_redispatched() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("queue.sqlite");
    let (owner, flow, ctx) = gated();
    let mut db = Store::open(&path)?;
    let id = db.start_flow(&owner, "expired", &flow, &ctx, 1)?;
    let status = db.snapshot(&owner, id)?;
    let q = status.tasks[0].question.as_ref().unwrap();
    db.decide(&owner, id, q.id, Decision::Approve, 2)?;
    db.set_limits(Limits {
        total: 0,
        ..Limits::default()
    })?;
    assert!(db.claim(&owner, id, &ctx, 3)?.is_empty());
    drop(db);
    let mut db = Store::open(&path)?;
    db.set_limits(Limits::default())?;
    assert!(db.claim(&owner, id, &ctx, q.expires_ms)?.is_empty());
    assert_eq!(db.snapshot(&owner, id)?.tasks[0].state, State::Expired);
    assert!(db.claim(&owner, id, &ctx, 3)?.is_empty());
    assert_eq!(db.inbox(&owner, id, 0)?.len(), 1);
    Ok(())
}

#[test]
fn simultaneous_template_append_is_idempotent_and_cannot_change_identity() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("queue.sqlite");
    let (owner, mut flow, ctx) = gated();
    flow.bundle.team.max_tasks = 3;
    flow.optional = ["first", "second"]
        .into_iter()
        .map(|name| Task {
            id: name.into(),
            after: vec!["check-req".into()],
            ..flow.bundle.workflow.tasks[0].clone()
        })
        .collect();
    let mut db = Store::open(&path)?;
    let id = db.start_flow(&owner, "extend", &flow, &ctx, 1)?;
    let [a, b] = race(&path, |connection| {
        connection.append(&owner, id, "op", &["first"], &ctx, 2)
    })?;
    assert_ne!(a?, b?);
    drop(db);
    let mut db = Store::open(&path)?;
    assert!(!db.append(&owner, id, "op", &["first"], &ctx, 3)?);
    assert!(matches!(
        db.append(&owner, id, "op", &["second"], &ctx, 4),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        db.append(&owner, id, "different", &["first"], &ctx, 4),
        Err(Error::Conflict)
    ));
    assert_eq!(db.snapshot(&owner, id)?.tasks.len(), 2);
    let results = race(&path, |connection| {
        connection.append(&owner, id, "new", &["second"], &ctx, 5)
    })?;
    assert!(matches!(
        results,
        [Ok(true), Ok(false)] | [Ok(false), Ok(true)]
    ));
    let snapshot = db.snapshot(&owner, id)?;
    assert!(!snapshot.accepting);
    assert_eq!(
        snapshot
            .tasks
            .iter()
            .map(|t| t.id.as_str())
            .collect::<Vec<_>>(),
        ["check-req", "first", "second"]
    );
    assert!(db.claim(&owner, id, &ctx, 6)?.is_empty());
    Ok(())
}

#[test]
fn published_gate_cannot_be_stripped_via_explicit_or_optional_submission() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("queue.sqlite");
    let (owner, flow, ctx) = gated();
    Store::open(&path)?.publish_flow(&owner.project, &flow)?;
    let mut db = Store::open(&path)?;
    assert!(matches!(
        db.start(&owner, "bare", &flow.bundle, &ctx, 1),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        db.delegate(&owner, "bare", &flow.bundle, &["check-req"], &ctx, 1),
        Err(Error::Conflict)
    ));
    assert!(db.runs(&owner)?.is_empty());
    assert_eq!(db.available()?, Limits::default());
    let id = db.start_flow(&owner, "bare", &flow, &ctx, 2)?;
    assert_eq!(db.snapshot(&owner, id)?.tasks[0].state, State::Awaiting);
    Ok(())
}

#[test]
fn drafts_cannot_redefine_a_published_member_or_team_under_a_new_workflow_id() -> Result<()> {
    let (owner, mut flow, ctx) = gated();
    let mut db = Store::memory()?;
    db.publish_flow(&owner.project, &flow)?;
    flow.bundle.workflow.id = "draft".into();
    let mut altered = flow.clone();
    altered.bundle.agents[0].instructions = "Changed instructions".into();
    assert!(matches!(
        db.start_flow(&owner, "first", &altered, &ctx, 1),
        Err(Error::Conflict)
    ));
    let mut different = flow.bundle.clone();
    different.team.max_parallel = 1;
    assert!(matches!(
        db.start(&owner, "second", &different, &ctx, 1),
        Err(Error::Conflict)
    ));
    assert!(db.runs(&owner)?.is_empty());
    db.start_flow(&owner, "valid", &flow, &ctx, 2)?;
    Ok(())
}
