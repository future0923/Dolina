//! Real temporary SQLite databases. The child completions and parent driver
//! observations are scripted. No CLI, user session or provider is involved.
mod common;

use std::{path::Path, sync::Barrier, thread};

use agent_orchestration::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const REQ: &str = "check-req";
const TESTS: &str = "check-tests";
const FIRST: &str = "重试\n\"幂等\"。\n{\"task\":\"not-an-entry\"}";
const SECOND: &str = "PRIVATE_TEST_REPORT";

fn driver(db: &mut Store, owner: &Owner, operation: &str) -> Result<SessionTicket> {
    let permit = db
        .reserve_session(owner, operation, Engine::Pi)?
        .ok_or(Error::State)?;
    let ticket = permit.ticket();
    db.admit_session(owner, permit)?;
    Ok(ticket)
}

fn delivered(path: &Path) -> Result<(Store, Owner, Context, ParentPlan)> {
    let mut db = Store::open(path)?;
    let (owner, bundle, ctx) = common::setup();
    let run = db.start(&owner, "fixture", &bundle, &ctx, 1)?;
    // Complete in reverse order so execution timing cannot determine the report.
    let jobs = db.claim(&owner, run, &ctx, 2)?;
    assert_eq!(jobs.len(), 2);
    for job in jobs.into_iter().rev() {
        let output = match job.request.task.as_str() {
            REQ => FIRST,
            TESTS => SECOND,
            _ => return Err(Error::State),
        };
        db.complete(&owner, job.ticket, Completion::Success(output.into()), 3)?;
    }
    let session = driver(&mut db, &owner, "parent")?;
    let plan = ParentPlan {
        run,
        version: 1,
        session,
        outputs: [REQ.into(), TESTS.into()].into(),
        budget_bytes: 8192,
    };
    Ok((db, owner, ctx, plan))
}

fn delivery(run: Uuid) -> Attention {
    Attention::Delivery { run, version: 1 }
}

fn pending(run: Uuid, id: Uuid) -> Attention {
    Attention::ReconcileParent {
        run,
        version: 1,
        id,
    }
}

#[test]
fn preparation_selects_exact_outputs_counts_encoded_bytes_and_never_acknowledges() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (db, owner, ctx, mut plan) = delivered(&dir.path().join("budget.sqlite"))?;
    let report = db.prepare_parent_report(&owner, &plan, &ctx)?;
    let text = report.text();
    let entries = &db.inbox(&owner, plan.run, 0)?[0].entries;
    let expected = json!([
        {"task":REQ,"agent":"req-reviewer","revision":1,"engine":"pi",
         "attempt":entries[0].attempt.unwrap(),"output":FIRST},
        {"task":TESTS,"agent":"test-reviewer","revision":1,"engine":"codex",
         "attempt":entries[1].attempt.unwrap(),"output":SECOND}
    ]);
    assert_eq!(
        serde_json::from_str::<Value>(text)?,
        json!({
            "kind":"peregrine/parent-report/v1","id":report.id(),
            "run":plan.run,"version":1,"entries":expected
        })
    );
    assert!(matches!(
        db.parent_receipt(&owner, report.id()),
        Err(Error::NotFound)
    ));
    for private in ctx.inputs.values() {
        assert!(!text.contains(private));
    }
    assert_ne!(text.len(), text.chars().count());
    plan.budget_bytes = text.len() - 1;
    assert!(db.prepare_parent_report(&owner, &plan, &ctx).is_err());
    plan.budget_bytes += 1;
    assert_eq!(
        db.prepare_parent_report(&owner, &plan, &ctx)?.text().len(),
        plan.budget_bytes,
    );
    plan.outputs.remove(TESTS);
    let limited = db.prepare_parent_report(&owner, &plan, &ctx)?;
    assert!(!limited.text().contains(SECOND));
    assert!(!limited.text().contains("test-reviewer"));
    assert_eq!(
        serde_json::from_str::<Value>(limited.text())?["entries"],
        json!([expected[0]])
    );
    plan.outputs.insert("unknown".into());
    assert!(db.prepare_parent_report(&owner, &plan, &ctx).is_err());
    plan.outputs.clear();
    assert!(db.prepare_parent_report(&owner, &plan, &ctx).is_err());
    assert_eq!(db.attention(&owner, 4)?, [delivery(plan.run)]);
    Ok(())
}

#[test]
fn a_restart_requires_exact_driver_evidence_and_advances_the_cursor_once() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("restart.sqlite");
    let (mut db, owner, ctx, plan) = delivered(&path)?;
    let report = db.prepare_parent_report(&owner, &plan, &ctx)?;
    let id = report.id();
    let session = plan.session;
    db.send_parent_report(&owner, &report, &ctx)?;
    assert!(db.send_parent_report(&owner, &report, &ctx).is_err());
    assert!(db.acknowledge(&owner, plan.run, 1).is_err());
    let observed = report.text().to_owned();
    drop((db, report));

    let mut db = Store::open(&path)?;
    assert_eq!(db.attention(&owner, 5)?, [pending(plan.run, id)]);
    let receipt = db.parent_receipt(&owner, id)?;
    assert_eq!(receipt.id, id);
    assert_eq!(receipt.run, plan.run);
    assert_eq!(receipt.version, 1);
    assert_eq!(receipt.session, session);
    assert_eq!(receipt.state, ParentReceiptState::Pending);
    let digest: [u8; 32] = Sha256::digest(&observed).into();
    assert_eq!(receipt.digest, digest);
    let other = driver(&mut db, &owner, "other")?;
    let wrong_generation = SessionTicket {
        generation: session.generation + 1,
        ..session
    };
    for wrong in [other, wrong_generation] {
        assert!(
            db.confirm_parent_report(&owner, id, wrong, &observed)
                .is_err()
        );
    }
    assert!(
        db.confirm_parent_report(&owner, Uuid::new_v4(), session, &observed)
            .is_err()
    );
    for invalid in [
        String::new(),
        format!("{observed}\n"),
        observed.replace(SECOND, "altered"),
    ] {
        assert!(
            db.confirm_parent_report(&owner, id, session, &invalid)
                .is_err()
        );
    }
    assert!(db.discard_unsent_report(&owner, id, session).is_err());
    db.observe_session(&owner, session, SessionEvent::Exited)?;
    assert_eq!(db.attention(&owner, 6)?, [pending(plan.run, id)]);
    assert!(db.confirm_parent_report(&owner, id, session, &observed)?);
    drop(db);

    let mut db = Store::open(&path)?;
    assert!(!db.confirm_parent_report(&owner, id, session, &observed)?);
    assert_eq!(
        db.parent_receipt(&owner, id)?.state,
        ParentReceiptState::Received
    );
    assert!(!db.acknowledge(&owner, plan.run, 1)?);
    assert!(db.discard_unsent_report(&owner, id, session).is_err());
    assert!(db.attention(&owner, 7)?.is_empty());
    assert_eq!(db.inbox(&owner, plan.run, 0)?[0].entries.len(), 2);
    Ok(())
}

#[test]
fn a_prepared_report_is_not_permission_to_send_after_route_or_turn_revocation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("revoke.sqlite");
    let (mut db, owner, mut ctx, plan) = delivered(&path)?;
    let report = db.prepare_parent_report(&owner, &plan, &ctx)?;
    let route = ctx.routes.remove("req-reviewer").unwrap();
    assert!(db.prepare_parent_report(&owner, &plan, &ctx).is_err());
    assert!(db.send_parent_report(&owner, &report, &ctx).is_err());
    ctx.routes.insert("req-reviewer".into(), route);
    let old = ctx.inputs.insert("tests".into(), "changed".into()).unwrap();
    assert!(db.send_parent_report(&owner, &report, &ctx).is_err());
    ctx.inputs.insert("tests".into(), old);
    assert_eq!(db.attention(&owner, 4)?, [delivery(plan.run)]);
    Store::open(&path)?.revoke_turn(&owner, 5)?;
    assert!(db.send_parent_report(&owner, &report, &ctx).is_err());
    assert!(db.prepare_parent_report(&owner, &plan, &ctx).is_err());
    assert!(db.attention(&owner, 6)?.is_empty());
    Ok(())
}

#[test]
fn parent_identity_and_lease_generation_are_checked_at_every_boundary() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut db, owner, ctx, mut plan) = delivered(&dir.path().join("driver.sqlite"))?;
    let old = db.prepare_parent_report(&owner, &plan, &ctx)?;
    let stranger = Owner {
        turn: "different".into(),
        ..owner.clone()
    };
    let original = plan.session;
    let foreign = driver(&mut db, &stranger, "other")?;
    assert!(db.prepare_parent_report(&stranger, &plan, &ctx).is_err());
    assert!(db.send_parent_report(&stranger, &old, &ctx).is_err());
    plan.session = foreign;
    assert!(db.prepare_parent_report(&owner, &plan, &ctx).is_err());
    plan.session = original;
    db.observe_session(&owner, original, SessionEvent::PauseRequested)?;
    assert!(db.send_parent_report(&owner, &old, &ctx).is_err());
    db.observe_session(&owner, original, SessionEvent::PauseConfirmed)?;
    assert!(db.prepare_parent_report(&owner, &plan, &ctx).is_err());
    let resumed = db.resume_session(&owner, original)?;
    let current = resumed.ticket();
    plan.session = current;
    assert!(db.prepare_parent_report(&owner, &plan, &ctx).is_err());
    db.admit_session(&owner, resumed)?;
    assert!(db.send_parent_report(&owner, &old, &ctx).is_err());
    let report = db.prepare_parent_report(&owner, &plan, &ctx)?;
    db.send_parent_report(&owner, &report, &ctx)?;
    for (who, lease) in [
        (&owner, original),
        (&stranger, current),
        (&stranger, foreign),
    ] {
        assert!(
            db.confirm_parent_report(who, report.id(), lease, report.text())
                .is_err()
        );
    }
    assert!(db.attention(&stranger, 6)?.is_empty());
    assert!(matches!(
        db.parent_receipt(&stranger, report.id()),
        Err(Error::NotFound)
    ));
    assert!(db.confirm_parent_report(&owner, report.id(), current, report.text())?);
    Ok(())
}

#[test]
fn only_confirmed_exit_and_an_explicit_unsent_decision_allow_replacement() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("discard.sqlite");
    let (mut db, owner, ctx, mut plan) = delivered(&path)?;
    let old = db.prepare_parent_report(&owner, &plan, &ctx)?;
    let session = plan.session;
    db.send_parent_report(&owner, &old, &ctx)?;
    for event in [SessionEvent::StopRequested, SessionEvent::Uncertain] {
        db.observe_session(&owner, session, event)?;
        assert!(db.discard_unsent_report(&owner, old.id(), session).is_err());
    }
    db.observe_session(&owner, session, SessionEvent::Exited)?;
    plan.session = driver(&mut db, &owner, "replacement")?;
    assert!(
        db.discard_unsent_report(&owner, old.id(), plan.session)
            .is_err()
    );
    assert_eq!(db.attention(&owner, 7)?, [pending(plan.run, old.id())]);
    db.discard_unsent_report(&owner, old.id(), session)?;
    drop(db);

    let mut db = Store::open(&path)?;
    assert_eq!(db.attention(&owner, 8)?, [delivery(plan.run)]);
    assert_eq!(
        db.parent_receipt(&owner, old.id())?.state,
        ParentReceiptState::Unsent
    );
    let replacement = db.prepare_parent_report(&owner, &plan, &ctx)?;
    assert_ne!(old.id(), replacement.id());
    assert!(db.send_parent_report(&owner, &old, &ctx).is_err());
    db.send_parent_report(&owner, &replacement, &ctx)?;
    assert!(
        db.confirm_parent_report(&owner, old.id(), session, old.text())
            .is_err()
    );
    assert_eq!(
        db.attention(&owner, 9)?,
        [pending(plan.run, replacement.id())]
    );
    assert!(db.confirm_parent_report(
        &owner,
        replacement.id(),
        plan.session,
        replacement.text(),
    )?);
    Ok(())
}

#[test]
fn separate_windows_cannot_both_send_even_with_different_projections() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("race.sqlite");
    let (mut db, owner, ctx, mut plan) = delivered(&path)?;
    let mut peer = Store::open(&path)?;
    let full = db.prepare_parent_report(&owner, &plan, &ctx)?;
    plan.outputs.remove(TESTS);
    let partial = peer.prepare_parent_report(&owner, &plan, &ctx)?;
    let barrier = Barrier::new(2);
    let (left, right) = thread::scope(|scope| {
        let worker = scope.spawn(|| {
            barrier.wait();
            peer.send_parent_report(&owner, &partial, &ctx)
        });
        barrier.wait();
        (
            db.send_parent_report(&owner, &full, &ctx),
            worker.join().unwrap(),
        )
    });
    let (winner, loser) = match (left, right) {
        (Ok(()), Err(_)) => (&full, &partial),
        (Err(_), Ok(())) => (&partial, &full),
        _ => panic!("expected exactly one permitted send"),
    };
    assert_eq!(db.attention(&owner, 5)?, [pending(plan.run, winner.id())]);
    assert!(
        peer.confirm_parent_report(&owner, loser.id(), plan.session, loser.text())
            .is_err()
    );
    assert!(db.confirm_parent_report(&owner, winner.id(), plan.session, winner.text())?);
    assert!(peer.send_parent_report(&owner, loser, &ctx).is_err());
    Ok(())
}

#[test]
fn transaction_failures_deny_send_or_preserve_the_same_reconciliation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("commit.sqlite");
    let (mut db, owner, ctx, plan) = delivered(&path)?;
    let report = db.prepare_parent_report(&owner, &plan, &ctx)?;
    let raw = rusqlite::Connection::open(&path)?;
    raw.execute_batch(
        "CREATE TRIGGER fail_send BEFORE INSERT ON parent_sends
         BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
    )?;
    assert!(matches!(
        db.send_parent_report(&owner, &report, &ctx),
        Err(Error::Storage(_))
    ));
    assert_eq!(db.attention(&owner, 4)?, [delivery(plan.run)]);
    assert!(matches!(
        db.parent_receipt(&owner, report.id()),
        Err(Error::NotFound)
    ));
    raw.execute_batch("DROP TRIGGER fail_send")?;
    db.send_parent_report(&owner, &report, &ctx)?;
    raw.execute_batch(
        "CREATE TRIGGER fail_confirmation BEFORE INSERT ON inbox_cursor
         BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
    )?;
    assert!(matches!(
        db.confirm_parent_report(&owner, report.id(), plan.session, report.text()),
        Err(Error::Storage(_))
    ));
    drop(db);
    raw.execute_batch("DROP TRIGGER fail_confirmation")?;
    let mut db = Store::open(&path)?;
    assert_eq!(db.attention(&owner, 5)?, [pending(plan.run, report.id())]);
    assert_eq!(
        db.parent_receipt(&owner, report.id())?.state,
        ParentReceiptState::Pending
    );
    assert!(db.send_parent_report(&owner, &report, &ctx).is_err());
    assert!(db.confirm_parent_report(&owner, report.id(), plan.session, report.text())?);
    assert!(db.attention(&owner, 6)?.is_empty());
    Ok(())
}

#[test]
fn a_pending_report_blocks_replacing_the_original_generation_until_reconciled() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("resume.sqlite");
    let (mut db, owner, ctx, plan) = delivered(&path)?;
    let report = db.prepare_parent_report(&owner, &plan, &ctx)?;
    db.send_parent_report(&owner, &report, &ctx)?;
    db.observe_session(&owner, plan.session, SessionEvent::PauseRequested)?;
    db.observe_session(&owner, plan.session, SessionEvent::PauseConfirmed)?;
    drop(db);

    let mut db = Store::open(&path)?;
    assert!(matches!(
        db.enqueue_resume(&owner, plan.session, 6),
        Err(Error::State)
    ));
    assert!(matches!(
        db.resume_session(&owner, plan.session),
        Err(Error::State)
    ));
    assert_eq!(db.session_leases(&owner)?[0].ticket, plan.session);
    assert_eq!(db.available()?, Limits::default());
    assert!(
        db.discard_unsent_report(&owner, report.id(), plan.session)
            .is_err()
    );
    assert!(db.confirm_parent_report(&owner, report.id(), plan.session, report.text())?);
    let permit = db.resume_session(&owner, plan.session)?;
    assert_eq!(permit.ticket().generation, plan.session.generation + 1);
    db.admit_session(&owner, permit)?;
    Ok(())
}

#[test]
fn upgrading_v3_keeps_the_inbox_and_leases_without_inventing_a_transmission() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("upgrade.sqlite");
    let (db, owner, ctx, plan) = delivered(&path)?;
    let history = db.inbox(&owner, plan.run, 0)?;
    let leases = db.session_leases(&owner)?;
    drop(db);
    let raw = rusqlite::Connection::open(&path)?;
    raw.execute_batch("DROP TABLE parent_sends; PRAGMA user_version=3;")?;
    let mut db = Store::open(&path)?;
    assert_eq!(
        raw.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))?,
        6
    );
    assert_eq!(
        raw.query_row("SELECT count(*) FROM parent_sends", [], |r| r
            .get::<_, u32>(0))?,
        0
    );
    assert!(db.inbox(&owner, plan.run, 0)? == history);
    assert_eq!(db.session_leases(&owner)?, leases);
    assert_eq!(db.attention(&owner, 4)?, [delivery(plan.run)]);
    let report = db.prepare_parent_report(&owner, &plan, &ctx)?;
    db.send_parent_report(&owner, &report, &ctx)?;
    assert!(db.confirm_parent_report(&owner, report.id(), plan.session, report.text())?);
    Ok(())
}

#[test]
fn failed_branches_and_stale_retries_cannot_be_forwarded_or_skip_a_version() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut db = Store::open(dir.path().join("retry.sqlite"))?;
    let (owner, bundle, ctx) = common::setup();
    let run = db.start(&owner, "partial", &bundle, &ctx, 1)?;
    let jobs = db.claim(&owner, run, &ctx, 2)?;
    db.complete(&owner, jobs[0].ticket, Completion::Success(FIRST.into()), 3)?;
    db.complete(&owner, jobs[1].ticket, Completion::Interrupted, 4)?;
    let mut plan = ParentPlan {
        run,
        version: 1,
        session: driver(&mut db, &owner, "parent")?,
        outputs: [REQ.into(), TESTS.into()].into(),
        budget_bytes: 8192,
    };
    assert!(db.prepare_parent_report(&owner, &plan, &ctx).is_err());
    plan.outputs.remove(TESTS);
    let preview = db.prepare_parent_report(&owner, &plan, &ctx)?;
    db.retry(&owner, jobs[1].ticket, &ctx, 5)?;
    assert!(db.send_parent_report(&owner, &preview, &ctx).is_err());
    let retry = db.claim(&owner, run, &ctx, 6)?[0].ticket;
    db.complete(&owner, retry, Completion::Success(SECOND.into()), 7)?;
    assert!(db.send_parent_report(&owner, &preview, &ctx).is_err());
    plan.version = 2;
    plan.outputs.insert(TESTS.into());
    assert!(db.prepare_parent_report(&owner, &plan, &ctx).is_err());
    assert!(db.acknowledge(&owner, run, 1)?);
    let current = db.prepare_parent_report(&owner, &plan, &ctx)?;
    assert_eq!(
        serde_json::from_str::<Value>(current.text())?["entries"][1]["attempt"],
        json!(retry.attempt())
    );
    db.send_parent_report(&owner, &current, &ctx)?;
    assert!(db.confirm_parent_report(&owner, current.id(), plan.session, current.text())?);
    assert!(db.attention(&owner, 8)?.is_empty());
    Ok(())
}

#[test]
fn a_comparison_requires_an_explicit_choice_and_excludes_the_losing_text() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut db = Store::open(dir.path().join("comparison.sqlite"))?;
    let (owner, mut bundle, mut ctx) = common::setup();
    bundle.workflow.inputs = vec!["requirements".into(), "baseline".into()];
    ctx.inputs.insert("baseline".into(), "revision-1".into());
    for task in &mut bundle.workflow.tasks {
        task.input = bundle.workflow.inputs.clone();
        task.instructions = "Compare against the baseline.".into();
        ctx.routes
            .get_mut(&task.agent)
            .unwrap()
            .0
            .inputs
            .insert("baseline".into());
    }
    let run = db.start_comparison(&owner, "compare", &bundle, &ctx, 1)?;
    for job in db.claim(&owner, run, &ctx, 2)? {
        let text = if job.request.task == REQ {
            FIRST
        } else {
            SECOND
        };
        db.complete(&owner, job.ticket, Completion::Success(text.into()), 3)?;
    }
    let mut plan = ParentPlan {
        run,
        version: 1,
        session: driver(&mut db, &owner, "parent")?,
        outputs: [REQ.into()].into(),
        budget_bytes: 8192,
    };
    assert!(db.prepare_parent_report(&owner, &plan, &ctx).is_err());
    let view = db.compare(&owner, run, &ctx)?;
    assert!(db.choose(&owner, &view, view.candidates[0].ticket, &ctx)?);
    plan.outputs.insert(TESTS.into());
    assert!(db.prepare_parent_report(&owner, &plan, &ctx).is_err());
    plan.outputs.remove(TESTS);
    let winner = db.prepare_parent_report(&owner, &plan, &ctx)?;
    assert!(!winner.text().contains(SECOND));
    assert_eq!(
        serde_json::from_str::<Value>(winner.text())?["entries"][0]["output"],
        FIRST
    );
    db.send_parent_report(&owner, &winner, &ctx)?;
    assert!(db.confirm_parent_report(&owner, winner.id(), plan.session, winner.text())?);
    Ok(())
}

#[test]
fn a_parent_generation_has_only_one_unresolved_transmission_across_runs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut db, owner, ctx, plan) = delivered(&dir.path().join("two-runs.sqlite"))?;
    let (_, mut bundle, _) = common::setup();
    bundle.workflow.tasks.truncate(1);
    bundle.workflow.finish.after = vec![REQ.into()];
    let run = db.start(&owner, "other", &bundle, &ctx, 5)?;
    let next_job = db.claim(&owner, run, &ctx, 6)?.pop().ok_or(Error::State)?;
    db.complete(
        &owner,
        next_job.ticket,
        Completion::Success("next".into()),
        7,
    )?;
    let other = ParentPlan {
        run,
        outputs: [REQ.into()].into(),
        ..plan.clone()
    };
    let first = db.prepare_parent_report(&owner, &plan, &ctx)?;
    let second = db.prepare_parent_report(&owner, &other, &ctx)?;
    db.send_parent_report(&owner, &first, &ctx)?;
    assert!(db.send_parent_report(&owner, &second, &ctx).is_err());
    assert_eq!(
        db.attention(&owner, 8)?,
        [pending(plan.run, first.id()), delivery(run)]
    );
    assert!(db.confirm_parent_report(&owner, first.id(), plan.session, first.text())?);
    db.send_parent_report(&owner, &second, &ctx)?;
    assert!(db.confirm_parent_report(&owner, second.id(), plan.session, second.text())?);
    assert!(db.attention(&owner, 9)?.is_empty());
    Ok(())
}

#[cfg(all(feature = "driver-session", target_os = "macos"))]
#[test]
fn native_receipt_checks_the_append_even_after_sender_exit() -> Result<()> {
    use agent_core::{NativeResume, Output};
    use std::fs;
    for transmitted in [true, false] {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let path = base.join("db");
        let sessions = base.join("sessions");
        fs::create_dir(&sessions)?;
        let file = sessions.join("one.jsonl");
        let head = concat!(
            "{\"type\":\"session\",\"id\":\"one\"}\n",
            "{\"type\":\"message\",\"id\":\"a\",\"parentId\":null,\"message\":{\"role\":\"user\",\"content\":\"ask\"}}\n",
            "{\"type\":\"message\",\"id\":\"b\",\"parentId\":\"a\",\"message\":{\"role\":\"assistant\",\"content\":\"answer\"}}\n"
        );
        fs::write(&file, head)?;
        let native = NativeResume::Provider {
            id: "one".into(),
            path: Some(file.clone()),
        };
        let (mut db, owner, ctx, mut plan) = delivered(&path)?;
        db.observe_session(&owner, plan.session, SessionEvent::PauseRequested)?;
        db.confirm_pi_pause(
            &owner,
            plan.session,
            &Output::Exit(Some(0)),
            &native,
            &sessions,
        )?;
        let next = db.resume_pi_session(&owner, plan.session, &native, &sessions)?;
        plan.session = next.ticket();
        db.admit_session(&owner, next)?;
        let report = db.prepare_parent_report(&owner, &plan, &ctx)?;
        let id = report.id();
        assert!(db.send_parent_report(&owner, &report, &ctx).is_err());
        fs::write(&file, head.replace("answer", "changed"))?;
        assert!(
            db.send_pi_parent_report(&owner, &report, &ctx, &native, &sessions)
                .is_err()
        );
        assert!(matches!(
            db.parent_receipt(&owner, id),
            Err(Error::NotFound)
        ));
        fs::write(&file, head)?;
        db.send_pi_parent_report(&owner, &report, &ctx, &native, &sessions)?;
        assert!(
            db.confirm_pi_parent_report(&owner, id, &native, &sessions)
                .is_err()
        );
        assert!(
            db.discard_unsent_pi_report(&owner, id, plan.session, &native, &sessions)
                .is_err()
        );
        db.observe_session(&owner, plan.session, SessionEvent::Exited)?;
        drop(db);
        let mut db = Store::open(&path)?;
        assert!(
            db.confirm_parent_report(&owner, id, plan.session, report.text())
                .is_err()
        );
        assert!(db.discard_unsent_report(&owner, id, plan.session).is_err());
        if !transmitted {
            db.discard_unsent_pi_report(&owner, id, plan.session, &native, &sessions)?;
            assert_eq!(
                db.parent_receipt(&owner, id)?.state,
                ParentReceiptState::Unsent
            );
            assert_eq!(db.attention(&owner, 9)?, [delivery(plan.run)]);
            continue;
        }
        let append = |text: &str| {
            let row = json!({"type":"message","id":"c","parentId":"b",
                "message":{"role":"user","content":[{"type":"text","text":text}]}});
            fs::write(&file, format!("{head}{row}\n"))
        };
        append("wrong report")?;
        assert!(
            db.confirm_pi_parent_report(&owner, id, &native, &sessions)
                .is_err()
        );
        assert_eq!(db.attention(&owner, 9)?, [pending(plan.run, id)]);
        append(report.text())?;
        assert!(
            db.discard_unsent_pi_report(&owner, id, plan.session, &native, &sessions)
                .is_err()
        );
        assert!(db.confirm_pi_parent_report(&owner, id, &native, &sessions)?);
        assert!(!db.confirm_pi_parent_report(&owner, id, &native, &sessions)?);
        assert!(db.attention(&owner, 9)?.is_empty());
    }
    Ok(())
}
