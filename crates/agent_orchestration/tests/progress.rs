mod common;

use std::{sync::Barrier, thread};

use agent_orchestration::*;
use uuid::Uuid;

fn start(db: &mut Store) -> Result<(Owner, Context, Ticket, Ticket)> {
    let (owner, plan, ctx) = common::setup();
    let run = db.start(&owner, "review", &plan, &ctx, 1)?;
    let jobs = db.claim(&owner, run, &ctx, 2)?;
    assert!(matches!(
        db.ask_member_question(&owner, jobs[0].ticket, Uuid::new_v4(), "too early", 2),
        Err(Error::Stale)
    ));
    db.admit(&owner, &jobs[0], &ctx, "a", 3)?;
    db.admit(&owner, &jobs[1], &ctx, "b", 3)?;
    Ok((owner, ctx, jobs[0].ticket, jobs[1].ticket))
}

#[test]
fn progress_is_silent_and_only_pending_question_handles_survive_reopen() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("private.sqlite");
    let mut db = Store::open(&path)?;
    let (owner, _, ticket, other) = start(&mut db)?;
    let before = db.snapshot(&owner, ticket.run())?;
    let progress = Uuid::new_v4();
    let question = Uuid::new_v4();
    assert!(db.report_progress(&owner, ticket, progress, "private progress", 4)?);
    assert!(!db.report_progress(&owner, ticket, progress, "private progress", 5)?);
    assert!(db.attention(&owner, 6)?.is_empty());
    assert!(matches!(
        db.ask_member_question(&owner, ticket, progress, "private progress", 6),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        db.answer_member_question(&owner, ticket, progress, "ok", 6),
        Err(Error::NotFound)
    ));
    assert!(db.ask_member_question(&owner, ticket, question, "private question", 7)?);
    assert_eq!(db.member_reply(&owner, ticket, question, 8)?, None);
    assert!(matches!(
        db.ask_member_question(&owner, ticket, question, "changed", 9),
        Err(Error::Conflict)
    ));
    drop(db);

    let mut db = Store::open(&path)?;
    let expected = Attention::Question { ticket, question };
    assert_eq!(db.attention(&owner, 10)?, std::slice::from_ref(&expected));
    assert_eq!(db.attention(&owner, 11)?, [expected]);
    assert!(db.answer_member_question(&owner, ticket, question, "private answer", 12)?);
    drop(db);

    let mut db = Store::open(path)?;
    assert!(!db.ask_member_question(&owner, ticket, question, "private question", 13)?);
    assert!(!db.answer_member_question(&owner, ticket, question, "private answer", 14)?);
    assert!(db.attention(&owner, 15)?.is_empty());
    assert!(db.inbox(&owner, ticket.run(), 0)?.is_empty());
    assert!(before == db.snapshot(&owner, ticket.run())?);
    let updates = db.member_updates(&owner, ticket, 15)?;
    assert_eq!(updates.len(), 2);
    assert_eq!(updates[0].kind, MemberUpdateKind::Progress);
    assert_eq!(updates[0].text, "private progress");
    assert_eq!(updates[0].posted_ms, 4);
    assert_eq!(updates[1].kind, MemberUpdateKind::Question);
    assert_eq!(updates[1].id, question);
    assert_eq!(updates[1].text, "private question");
    assert_eq!(updates[1].reply.as_deref(), Some("private answer"));
    assert!(!format!("{updates:?}").contains("private"));
    for active in [ticket, other] {
        db.complete(&owner, active, Completion::Success("report".into()), 16)?;
    }
    let deliveries = db.inbox(&owner, ticket.run(), 0)?;
    assert_eq!(deliveries.len(), 1);
    assert!(!serde_json::to_string(&deliveries)?.contains("private"));
    Ok(())
}

#[test]
fn owner_attempt_and_turn_revocation_protect_every_body() -> Result<()> {
    let mut db = Store::memory()?;
    let (owner, _, ticket, sibling) = start(&mut db)?;
    let question = Uuid::new_v4();
    let other = Owner {
        stage: "foreign".into(),
        ..owner.clone()
    };
    db.ask_member_question(&owner, ticket, question, "private", 4)?;
    assert!(db.attention(&other, 5)?.is_empty());
    assert!(matches!(
        db.member_updates(&other, ticket, 5),
        Err(Error::NotFound)
    ));
    assert!(matches!(
        db.report_progress(&other, ticket, Uuid::new_v4(), "x", 5),
        Err(Error::NotFound)
    ));
    assert!(matches!(
        db.answer_member_question(&other, ticket, question, "x", 5),
        Err(Error::NotFound)
    ));
    assert!(matches!(
        db.ask_member_question(&owner, sibling, question, "private", 5),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        db.answer_member_question(&owner, sibling, question, "x", 5),
        Err(Error::NotFound)
    ));
    assert!(db.answer_member_question(&owner, ticket, question, "secret", 6)?);
    assert!(db.member_updates(&owner, sibling, 6)?.is_empty());
    for (who, job) in [(&other, ticket), (&owner, sibling)] {
        assert!(matches!(
            db.member_reply(who, job, question, 6),
            Err(Error::NotFound)
        ));
    }
    let pending = Uuid::new_v4();
    db.ask_member_question(&owner, sibling, pending, "new", 7)?;
    db.revoke_turn(&owner, 8)?;
    assert!(db.attention(&owner, 9)?.is_empty());
    assert!(
        db.answer_member_question(&owner, sibling, pending, "x", 9)
            .is_err()
    );
    assert!(db.member_reply(&owner, ticket, question, 9).is_err());
    assert!(db.member_updates(&owner, ticket, 9).is_err());
    Ok(())
}

#[test]
fn racing_connections_commit_one_immutable_answer() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("race.sqlite");
    let mut db = Store::open(&path)?;
    let (owner, _, ticket, _) = start(&mut db)?;
    let id = Uuid::new_v4();
    db.ask_member_question(&owner, ticket, id, "which?", 4)?;
    let barrier = Barrier::new(2);
    let wait = &barrier;
    let who = &owner;
    let connections = [(Store::open(&path)?, "a"), (Store::open(&path)?, "b")];
    let results = thread::scope(|s| {
        connections
            .map(|(mut db, text)| {
                s.spawn(move || {
                    wait.wait();
                    db.answer_member_question(who, ticket, id, text, 5)
                })
            })
            .map(|handle| handle.join().unwrap())
    });
    let winner = match results {
        [Ok(true), Err(Error::Conflict)] => "a",
        [Err(Error::Conflict), Ok(true)] => "b",
        _ => panic!("expected one first answer and one conflict"),
    };
    assert_eq!(
        db.member_reply(&owner, ticket, id, 6)?.as_deref(),
        Some(winner)
    );
    assert!(!db.answer_member_question(&owner, ticket, id, winner, 7)?);
    assert!(db.attention(&owner, 8)?.is_empty());
    Ok(())
}

#[test]
fn unresolved_questions_do_not_follow_retries_stops_or_unknown_outcomes() -> Result<()> {
    let mut db = Store::memory()?;
    let (owner, ctx, ticket, sibling) = start(&mut db)?;
    let id = Uuid::new_v4();
    db.ask_member_question(&owner, ticket, id, "first", 4)?;
    db.complete(&owner, ticket, Completion::Interrupted, 5)?;
    assert!(db.attention(&owner, 6)?.is_empty());
    db.retry(&owner, ticket, &ctx, 7)?;
    let next = db.claim(&owner, ticket.run(), &ctx, 8)?.pop().unwrap();
    db.admit(&owner, &next, &ctx, "retry", 9)?;
    assert!(db.attention(&owner, 9)?.is_empty());
    assert!(matches!(
        db.answer_member_question(&owner, ticket, id, "late", 10),
        Err(Error::Stale)
    ));
    assert!(matches!(
        db.member_reply(&owner, next.ticket, id, 10),
        Err(Error::NotFound)
    ));
    assert!(matches!(
        db.ask_member_question(&owner, next.ticket, id, "first", 10),
        Err(Error::Conflict)
    ));
    let new_id = Uuid::new_v4();
    db.ask_member_question(&owner, next.ticket, new_id, "second", 11)?;
    db.ask_member_question(&owner, sibling, Uuid::new_v4(), "third", 11)?;
    assert_eq!(db.attention(&owner, 11)?.len(), 2);
    db.stop(
        &owner,
        ticket.run(),
        Some("check-req"),
        StopReason::User,
        12,
    )?;
    assert!(matches!(
        db.answer_member_question(&owner, next.ticket, new_id, "late", 12),
        Err(Error::Stale)
    ));
    db.complete(&owner, sibling, Completion::Unknown, 13)?;
    assert!(
        matches!(db.attention(&owner, 14)?.as_slice(), [Attention::Uncertain{ticket: t,..}] if *t == sibling)
    );
    assert!(matches!(
        db.member_updates(&owner, sibling, 14),
        Err(Error::Stale)
    ));
    Ok(())
}

#[test]
fn bounds_and_expiry_apply_even_after_clock_rollback() -> Result<()> {
    let mut db = Store::memory()?;
    let (owner, _, ticket, _) = start(&mut db)?;
    let id = Uuid::new_v4();
    for bad in ["", "   ", "x\0y", &"汉".repeat(1366)] {
        assert!(matches!(
            db.ask_member_question(&owner, ticket, id, bad, 4),
            Err(Error::Invalid(_))
        ));
    }
    assert!(
        db.report_progress(&owner, ticket, Uuid::nil(), "x", 4)
            .is_err()
    );
    assert!(
        db.report_progress(&owner, ticket, id, &"x".repeat(513), 4)
            .is_err()
    );
    db.ask_member_question(&owner, ticket, id, &"x".repeat(4096), 5)?;
    assert!(
        db.answer_member_question(&owner, ticket, id, &"x".repeat(4097), 6)
            .is_err()
    );
    let deadline = db.snapshot(&owner, ticket.run())?.tasks[0]
        .current()
        .unwrap()
        .deadline_ms;
    assert_eq!(db.attention(&owner, deadline - 1)?.len(), 1);
    assert!(db.attention(&owner, deadline)?.is_empty());
    assert!(matches!(
        db.answer_member_question(&owner, ticket, id, "late", deadline),
        Err(Error::Stale)
    ));
    assert!(db.attention(&owner, 7)?.is_empty());
    assert!(matches!(
        db.answer_member_question(&owner, ticket, id, "late", 7),
        Err(Error::Stale)
    ));
    Ok(())
}

#[test]
fn even_an_identical_id_and_approval_text_cannot_satisfy_a_gate() -> Result<()> {
    let (owner, bundle, ctx) = common::setup();
    let rule = Rule {
        gate: Some(Gate {
            prompt: "approve?".into(),
            input: None,
            timeout_seconds: 30,
        }),
        ..Rule::default()
    };
    let flow = Flow {
        bundle,
        rules: [("check-tests".into(), rule)].into(),
        optional: vec![],
    };
    let mut db = Store::memory()?;
    let run = db.start_flow(&owner, "gated", &flow, &ctx, 1)?;
    let question = db.snapshot(&owner, run)?.tasks[1]
        .question
        .as_ref()
        .unwrap()
        .id;
    let job = db.claim(&owner, run, &ctx, 2)?.pop().unwrap();
    db.admit(&owner, &job, &ctx, "private", 3)?;
    db.ask_member_question(&owner, job.ticket, question, "approve?", 4)?;
    assert_eq!(db.attention(&owner, 4)?.len(), 2);
    db.answer_member_question(&owner, job.ticket, question, "Approve", 5)?;
    assert!(
        matches!(db.attention(&owner, 6)?.as_slice(), [Attention::Awaiting { question: q,.. }] if *q == question)
    );
    assert!(db.claim(&owner, run, &ctx, 7)?.is_empty());
    db.decide(&owner, run, question, Decision::Approve, 8)?;
    let second = db.claim(&owner, run, &ctx, 9)?.pop().unwrap();
    assert!(!second.request.inputs.values().any(|v| v == "Approve"));
    Ok(())
}
