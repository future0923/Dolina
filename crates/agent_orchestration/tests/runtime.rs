mod common;

use std::{
    sync::{Arc, Barrier},
    thread,
};

use agent_orchestration::*;
use common::setup;

fn ok(value: &str) -> Completion {
    Completion::Success(value.to_owned())
}
fn sequential(plan: &mut Bundle) {
    plan.workflow.tasks[1].after = vec!["check-req".into()];
    plan.workflow.finish.after = vec!["check-tests".into()];
    plan.workflow.tasks.swap(0, 1);
}

#[test]
fn independent_workers_overlap_and_join_in_plan_order() -> Result<()> {
    let (owner, plan, ctx) = setup();
    let mut db = Store::memory()?;
    let run = db.start(&owner, "click", &plan, &ctx, 1)?;
    let (a, b) = std::sync::mpsc::sync_channel(0);
    let b = std::sync::Mutex::new(b);
    let n = db.run_batch(
        &owner,
        run,
        &ctx,
        || 5,
        |job| {
            let req = job.request;
            assert_eq!(req.inputs.len(), 2);
            assert_eq!(req.inputs["requirements"], "COMMON_32");
            assert!(!req.inputs.contains_key("other"));
            if req.engine == Engine::Pi {
                assert_eq!(req.inputs["patch"], "ONLY_PATCH_37");
                b.lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
                ok("patch")
            } else {
                assert_eq!(req.inputs["tests"], "ONLY_TESTS_82");
                a.send(()).unwrap();
                ok("tests")
            }
        },
    )?;
    assert_eq!(n, 2);
    let messages = db.inbox(&owner, run, 0)?;
    assert_eq!(messages.len(), 1);
    let report = &messages[0];
    assert_eq!(report.outcome, Outcome::Succeeded);
    assert_eq!(
        report
            .entries
            .iter()
            .map(|e| e.output.as_deref())
            .collect::<Vec<_>>(),
        [Some("patch"), Some("tests")]
    );
    assert!(db.inbox(&owner, run, 1)?.is_empty());
    assert!(db.claim(&owner, run, &ctx, 9)?.is_empty());
    Ok(())
}

#[test]
fn operation_id_and_parent_identity_are_not_interchangeable() -> Result<()> {
    let (owner, plan, mut ctx) = setup();
    let mut db = Store::memory()?;
    let run = db.start(&owner, "op", &plan, &ctx, 1)?;
    assert_eq!(db.start(&owner, "op", &plan, &ctx, 2)?, run);
    let work = db.claim(&owner, run, &ctx, 3)?;
    let foreign = Owner {
        turn: "different".into(),
        ..owner.clone()
    };
    assert!(matches!(db.snapshot(&foreign, run), Err(Error::NotFound)));
    assert!(matches!(
        db.complete(&foreign, work[0].ticket, ok("forged"), 4),
        Err(Error::NotFound)
    ));
    assert!(db.inbox(&foreign, run, 0)?.is_empty());
    ctx.inputs.insert("patch".into(), "replacement".into());
    assert!(matches!(
        db.start(&owner, "op", &plan, &ctx, 8),
        Err(Error::Conflict)
    ));
    assert_ne!(db.start(&foreign, "op", &plan, &ctx, 9)?, run);
    Ok(())
}

#[test]
fn two_connections_cannot_both_claim_the_last_slot() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("work.sqlite");
    let mut db = Store::open(&path)?;
    db.set_limits(Limits {
        total: 1,
        pi: 2,
        claude: 0,
        codex: 2,
    })?;
    let (owner, plan, ctx) = setup();
    let run = db.start(&owner, "run", &plan, &ctx, 1)?;
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let mut db = Store::open(&path).unwrap();
            let b = Arc::clone(&barrier);
            thread::spawn(move || {
                let (owner, _, ctx) = setup();
                b.wait();
                db.claim(&owner, run, &ctx, 2).unwrap()
            })
        })
        .collect();
    let work: Vec<_> = handles
        .into_iter()
        .flat_map(|h| h.join().unwrap())
        .collect();
    assert_eq!(work.len(), 1);
    assert_eq!(db.available()?.total, 0);
    db.complete(&owner, work[0].ticket, ok("one"), 3)?;
    assert!(matches!(
        db.complete(&owner, work[0].ticket, ok("again"), 3),
        Err(Error::Stale)
    ));
    let other = db.claim(&owner, run, &ctx, 4)?;
    assert_eq!(other.len(), 1);
    assert_ne!(work[0].request.task, other[0].request.task);
    db.complete(&owner, other[0].ticket, ok("two"), 5)?;
    assert_eq!(db.available()?.total, 1);
    assert_eq!(db.inbox(&owner, run, 0)?.len(), 1);
    Ok(())
}

#[test]
fn capacity_is_shared_across_runs_and_blocked_engine_does_not_block_others() -> Result<()> {
    let (owner, plan, ctx) = setup();
    let mut db = Store::memory()?;
    db.set_limits(Limits {
        total: 2,
        pi: 0,
        claude: 0,
        codex: 1,
    })?;
    let first = db.start(&owner, "a", &plan, &ctx, 1)?;
    let second = db.start(&owner, "b", &plan, &ctx, 1)?;
    let job = db.claim(&owner, first, &ctx, 2)?.pop().unwrap();
    assert_eq!(job.request.engine, Engine::Codex);
    assert!(db.claim(&owner, second, &ctx, 2)?.is_empty());
    db.set_limits(Limits {
        total: 1,
        pi: 1,
        claude: 0,
        codex: 1,
    })?;
    assert!(db.claim(&owner, second, &ctx, 3)?.is_empty());
    db.complete(&owner, job.ticket, ok("done"), 4)?;
    assert_eq!(db.claim(&owner, second, &ctx, 5)?.len(), 1);
    Ok(())
}

#[test]
fn atomic_preflight_and_fingerprints_prevent_partial_or_changed_launches() -> Result<()> {
    let (owner, plan, mut ctx) = setup();
    let mut db = Store::memory()?;
    let original = ctx.inputs.remove("tests").unwrap();
    assert!(matches!(
        db.start(&owner, "run", &plan, &ctx, 1),
        Err(Error::Policy(PolicyError::InputMissing))
    ));
    assert!(db.runs(&owner)?.is_empty());
    ctx.inputs.insert("tests".into(), original.clone());
    let run = db.start(&owner, "run", &plan, &ctx, 2)?;
    ctx.inputs.insert("tests".into(), "changed".into());
    assert!(matches!(
        db.claim(&owner, run, &ctx, 3),
        Err(Error::Unauthorized)
    ));
    assert!(
        db.snapshot(&owner, run)?
            .tasks
            .iter()
            .all(|t| t.attempts.is_empty())
    );
    assert_eq!(db.available()?, Limits::default());
    ctx.inputs.insert("tests".into(), original);
    ctx.routes
        .get_mut("test-reviewer")
        .unwrap()
        .1
        .extra_tools
        .insert("view_image".into());
    assert!(matches!(
        db.claim(&owner, run, &ctx, 4),
        Err(Error::Policy(PolicyError::Tools))
    ));
    assert_eq!(db.available()?, Limits::default());
    Ok(())
}

#[test]
fn restart_never_resends_and_retry_preserves_the_successful_sibling() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("runs.sqlite");
    let (owner, plan, mut ctx) = setup();
    let mut db = Store::open(&path)?;
    let id = db.start(&owner, "run", &plan, &ctx, 10)?;
    let work = db.claim(&owner, id, &ctx, 12)?;
    let (one, two) = (work[0].ticket, work[1].ticket);
    db.complete(&owner, one, ok("retained"), 13)?;
    drop(db);
    let mut db = Store::open(&path)?;
    assert_eq!(db.runs(&owner)?, [id]);
    assert!(db.claim(&owner, id, &ctx, 14)?.is_empty());
    assert_eq!(db.snapshot(&owner, id)?.tasks[1].state, State::Dispatching);
    db.complete(&owner, two, Completion::Unknown, 15)?;
    db.bind(&owner, two, "native-second", 16)?;
    let pending = db.snapshot(&owner, id)?;
    assert_eq!(pending.tasks[1].state, State::Uncertain);
    assert_eq!(
        pending.tasks[1].current().unwrap().native.as_deref(),
        Some("native-second")
    );
    assert!(matches!(db.retry(&owner, two, &ctx, 17), Err(Error::State)));
    assert_eq!(db.available()?.total, 1);
    assert!(db.inbox(&owner, id, 0)?.is_empty());
    db.complete(&owner, two, Completion::Interrupted, 18)?;
    let first = db.inbox(&owner, id, 0)?;
    assert_eq!(first[0].outcome, Outcome::Partial);
    ctx.inputs.remove("patch");
    ctx.routes.remove("req-reviewer");
    db.retry(&owner, two, &ctx, 19)?;
    let retry = db.claim(&owner, id, &ctx, 20)?;
    assert_eq!(retry.len(), 1);
    let fresh = retry[0].ticket;
    assert_ne!(two, fresh);
    assert!(matches!(
        db.complete(&owner, two, ok("late"), 21),
        Err(Error::Stale)
    ));
    db.complete(&owner, fresh, ok("new"), 22)?;
    let versions = db.inbox(&owner, id, 0)?;
    assert_eq!(versions.len(), 2);
    assert!(versions[0] == first[0]);
    assert_eq!(versions[1].entries[0].attempt, Some(one.attempt()));
    assert_eq!(versions[1].entries[1].output.as_deref(), Some("new"));
    assert_eq!(versions[1].outcome, Outcome::Succeeded);
    let status = db.snapshot(&owner, id)?;
    assert_eq!(status.tasks[0].attempts.len(), 1);
    assert_eq!(status.tasks[1].attempts.len(), 2);
    let bytes = std::fs::read(path)?;
    for private in ["ONLY_PATCH_37", "ONLY_TESTS_82", "NEVER_SENT_10"] {
        assert!(
            !bytes
                .windows(private.len())
                .any(|v| v == private.as_bytes())
        );
    }
    Ok(())
}

#[test]
fn retry_only_reopens_dependencies_not_revoked_nodes() -> Result<()> {
    for revoke in [false, true] {
        let (owner, mut plan, ctx) = setup();
        sequential(&mut plan);
        let mut db = Store::memory()?;
        let id = db.start(&owner, "dag", &plan, &ctx, 1)?;
        let original = db.claim(&owner, id, &ctx, 2)?.pop().unwrap();
        db.complete(
            &owner,
            original.ticket,
            Completion::Failed("internal".into()),
            3,
        )?;
        assert_eq!(db.snapshot(&owner, id)?.tasks[0].state, State::Skipped);
        if revoke {
            db.stop(&owner, id, Some("check-tests"), StopReason::Revoked, 4)?;
        }
        db.retry(&owner, original.ticket, &ctx, 5)?;
        let next = db.claim(&owner, id, &ctx, 6)?;
        assert_eq!(next.len(), 1);
        db.complete(&owner, next[0].ticket, ok("sensitive"), 7)?;
        let remaining = db.claim(&owner, id, &ctx, 8)?;
        if revoke {
            assert!(remaining.is_empty());
        } else {
            assert_eq!(remaining.len(), 1);
            assert!(
                !remaining[0]
                    .request
                    .inputs
                    .values()
                    .any(|v| v == "sensitive")
            );
            db.complete(&owner, remaining[0].ticket, ok("done"), 9)?;
            assert_eq!(db.snapshot(&owner, id)?.outcome, Some(Outcome::Succeeded));
        }
    }
    Ok(())
}

#[test]
fn stop_is_durable_late_bind_does_not_restore_the_task() -> Result<()> {
    let (owner, plan, ctx) = setup();
    let mut db = Store::memory()?;
    let run = db.start(&owner, "run", &plan, &ctx, 0)?;
    let work = db.claim(&owner, run, &ctx, 1)?;
    db.stop(&owner, run, None, StopReason::User, 2)?;
    assert_eq!(db.available()?.total, 0);
    db.bind(&owner, work[0].ticket, "native-1", 3)?;
    assert!(matches!(
        db.bind(&owner, work[0].ticket, "other", 4),
        Err(Error::Conflict)
    ));
    assert_eq!(db.snapshot(&owner, run)?.tasks[0].state, State::Stopping);
    db.complete(&owner, work[0].ticket, ok("late"), 5)?;
    db.complete(&owner, work[1].ticket, Completion::Interrupted, 6)?;
    let status = db.snapshot(&owner, run)?;
    assert_eq!(status.outcome, Some(Outcome::Cancelled));
    assert!(
        status
            .tasks
            .iter()
            .all(|t| t.state == State::Cancelled && t.current().unwrap().output.is_none())
    );
    assert!(db.inbox(&owner, run, 0)?.is_empty());
    assert_eq!(db.available()?.total, 2);
    assert!(matches!(
        db.retry(&owner, work[1].ticket, &ctx, 7),
        Err(Error::State)
    ));
    Ok(())
}

#[test]
fn deadline_needs_exit_and_a_user_stop_supersedes_timeout() -> Result<()> {
    let (owner, mut plan, ctx) = setup();
    plan.workflow.tasks[0].timeout_seconds = 1;
    let mut db = Store::memory()?;
    let id = db.start(&owner, "req", &plan, &ctx, 100)?;
    let work = db.claim(&owner, id, &ctx, 200)?;
    let first = work[0].ticket;
    assert_eq!(work[0].deadline_ms, 1200);
    db.bind(&owner, first, "late", 1200)?;
    assert_eq!(db.snapshot(&owner, id)?.tasks[0].state, State::Stopping);
    assert_eq!(db.available()?.total, 0);
    db.stop(&owner, id, Some("check-req"), StopReason::Revoked, 1201)?;
    db.complete(&owner, first, Completion::Interrupted, 1210)?;
    assert!(matches!(
        db.retry(&owner, first, &ctx, 1211),
        Err(Error::State)
    ));
    assert_eq!(db.snapshot(&owner, id)?.tasks[0].state, State::Cancelled);
    db.tick(&owner, id, 600100)?;
    assert_eq!(db.available()?.total, 1);
    db.complete(&owner, work[1].ticket, ok("late at deadline"), 1020)?;
    assert_eq!(db.snapshot(&owner, id)?.tasks[1].state, State::TimedOut);
    assert!(matches!(
        db.retry(&owner, work[1].ticket, &ctx, 1250),
        Err(Error::State)
    ));
    assert_eq!(db.inbox(&owner, id, 0)?[0].outcome, Outcome::Failed);
    Ok(())
}

#[test]
fn agent_selected_batch_is_immediate_scoped_and_idempotent() -> Result<()> {
    let (owner, menu, ctx) = setup();
    let mut db = Store::memory()?;
    let roles = ["check-tests", "check-req"];
    db.set_limits(Limits {
        total: 1,
        pi: 1,
        claude: 0,
        codex: 1,
    })?;
    assert!(matches!(
        db.delegate(&owner, "choose", &menu, &roles, &ctx, 1),
        Err(Error::Capacity)
    ));
    assert_eq!(db.available()?.total, 1);
    assert!(db.runs(&owner)?.is_empty());
    for invalid in [&["anything"][..], &["check-req", "check-req"][..], &[][..]] {
        assert!(
            db.delegate(&owner, "choose", &menu, invalid, &ctx, 2)
                .is_err()
        );
    }
    let (id, work) = db.delegate(&owner, "choose", &menu, &roles[0..1], &ctx, 3)?;
    assert_eq!(work.len(), 1);
    assert_eq!(work[0].request.agent, "test-reviewer");
    assert!(!work[0].request.inputs.contains_key("patch"));
    let (same, replayed) = db.delegate(&owner, "choose", &menu, &roles[0..1], &ctx, 4)?;
    assert_eq!(id, same);
    assert!(replayed.is_empty());
    assert!(matches!(
        db.delegate(&owner, "choose", &menu, &roles[1..], &ctx, 5),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        db.start(&owner, "choose", &menu, &ctx, 6),
        Err(Error::Conflict)
    ));
    db.complete(&owner, work[0].ticket, ok("allowed"), 7)?;
    let report = db.inbox(&owner, id, 0)?;
    assert_eq!(report[0].entries.len(), 1);
    assert_eq!(report[0].entries[0].task, "check-tests");
    Ok(())
}

#[test]
fn all_success_reports_failure_without_discarding_good_evidence() -> Result<()> {
    let (owner, mut plan, ctx) = setup();
    plan.workflow.finish.join = Join::AllSuccess;
    let mut db = Store::memory()?;
    let id = db.start(&owner, "strict", &plan, &ctx, 1)?;
    let work = db.claim(&owner, id, &ctx, 2)?;
    db.complete(
        &owner,
        work[1].ticket,
        Completion::Failed("sensitive".into()),
        3,
    )?;
    assert!(db.inbox(&owner, id, 0)?.is_empty());
    db.complete(&owner, work[0].ticket, ok("good"), 4)?;
    let messages = db.inbox(&owner, id, 0)?;
    assert_eq!(messages[0].outcome, Outcome::Failed);
    assert_eq!(messages[0].entries[0].output.as_deref(), Some("good"));
    assert!(messages[0].entries[1].output.is_none());
    Ok(())
}

#[test]
fn invalid_terminal_text_does_not_strand_slots() -> Result<()> {
    let (owner, plan, ctx) = setup();
    let mut db = Store::memory()?;
    let id = db.start(&owner, "bad", &plan, &ctx, 1)?;
    db.run_batch(
        &owner,
        id,
        &ctx,
        || 2,
        |dispatch| {
            if dispatch.request.engine == Engine::Pi {
                ok("  ")
            } else {
                Completion::Success("a".repeat(65537))
            }
        },
    )?;
    assert_eq!(db.available()?.total, 2);
    let status = db.snapshot(&owner, id)?;
    assert!(
        status
            .tasks
            .iter()
            .all(|t| t.current().unwrap().failure == Some(Failure::InvalidOutput))
    );
    assert_eq!(status.outcome, Some(Outcome::Failed));
    Ok(())
}

#[test]
fn panicked_executor_is_held_unknown_other_result_survives() -> Result<()> {
    let (owner, plan, ctx) = setup();
    let mut db = Store::memory()?;
    let id = db.start(&owner, "panic", &plan, &ctx, 1)?;
    db.run_batch(
        &owner,
        id,
        &ctx,
        || 3,
        |job| {
            if job.request.engine == Engine::Pi {
                panic!("mock process lost")
            }
            ok("retained")
        },
    )?;
    let s = db.snapshot(&owner, id)?;
    assert_eq!(s.tasks[0].state, State::Uncertain);
    assert_eq!(s.tasks[1].state, State::Succeeded);
    assert_eq!(db.available()?.total, 1);
    assert!(db.inbox(&owner, id, 0)?.is_empty());
    Ok(())
}

#[test]
fn inbox_write_failure_rolls_back_final_state_and_slot_release() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("transactions.sqlite");
    let mut db = Store::open(&path)?;
    let (owner, plan, ctx) = setup();
    let run = db.start(&owner, "op", &plan, &ctx, 1)?;
    let claims = db.claim(&owner, run, &ctx, 2)?;
    db.complete(&owner, claims[1].ticket, ok("preserved"), 3)?;
    let other = rusqlite::Connection::open(&path)?;
    other.execute_batch("CREATE TRIGGER fail_delivery BEFORE INSERT ON inbox BEGIN SELECT RAISE(ABORT, 'fixture'); END;")?;
    assert!(matches!(
        db.complete(&owner, claims[0].ticket, ok("recoverable"), 4),
        Err(Error::Storage(_))
    ));
    drop(db);
    let mut db = Store::open(&path)?;
    assert_eq!(db.available()?.total, 1);
    assert!(db.inbox(&owner, run, 0)?.is_empty());
    assert!(db.claim(&owner, run, &ctx, 5)?.is_empty());
    other.execute_batch("DROP TRIGGER fail_delivery")?;
    db.complete(&owner, claims[0].ticket, ok("recoverable"), 6)?;
    assert_eq!(db.inbox(&owner, run, 0)?.len(), 1);
    assert_eq!(db.available()?.total, 2);
    Ok(())
}

#[test]
fn one_autonomous_batch_per_turn_even_with_different_operation_ids() -> Result<()> {
    let (owner, menu, ctx) = setup();
    let mut db = Store::memory()?;
    let (_, jobs) = db.delegate(&owner, "batch-one", &menu, &["check-req"], &ctx, 1)?;
    db.complete(&owner, jobs[0].ticket, ok("done"), 2)?;
    assert!(matches!(
        db.delegate(&owner, "batch-two", &menu, &["check-req"], &ctx, 3),
        Err(Error::Conflict)
    ));
    assert_eq!(db.runs(&owner)?.len(), 1);
    let another = Owner {
        turn: "next-turn".into(),
        ..owner
    };
    assert_eq!(
        db.delegate(&another, "batch-two", &menu, &["check-req"], &ctx, 4)?
            .1
            .len(),
        1
    );
    Ok(())
}

#[test]
fn revoke_turn_withdraws_old_deliveries_and_freezes_pending_and_active_runs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("scope.sqlite");
    let (owner, plan, ctx) = setup();
    let mut db = Store::open(&path)?;
    let first = db.start(&owner, "one", &plan, &ctx, 1)?;
    db.run_batch(&owner, first, &ctx, || 2, |_| ok("confidential"))?;
    assert_eq!(db.inbox(&owner, first, 0)?.len(), 1);
    let second = db.start(&owner, "two", &plan, &ctx, 3)?;
    let pending = db.start(&owner, "pending", &plan, &ctx, 4)?;
    let jobs = db.claim(&owner, second, &ctx, 5)?;
    let interrupts = db.revoke_turn(&owner, 6)?;
    assert_eq!(interrupts.len(), 2);
    assert!(jobs.iter().all(|j| interrupts.contains(&j.ticket)));
    drop(db);
    let mut db = Store::open(&path)?;
    assert!(db.inbox(&owner, first, 0)?.is_empty());
    assert!(db.claim(&owner, pending, &ctx, 7)?.is_empty());
    assert!(matches!(
        db.start(&owner, "third", &plan, &ctx, 8),
        Err(Error::Unauthorized)
    ));
    assert!(matches!(
        db.delegate(&owner, "fourth", &plan, &["check-req"], &ctx, 9),
        Err(Error::Unauthorized)
    ));
    assert_eq!(db.available()?.total, 0);
    for ticket in interrupts {
        db.complete(&owner, ticket, ok("late"), 10)?;
    }
    assert_eq!(db.available()?.total, 2);
    assert_eq!(
        db.snapshot(&owner, second)?.outcome,
        Some(Outcome::Cancelled)
    );
    assert!(db.revoke_turn(&owner, 11)?.is_empty());
    Ok(())
}

#[test]
fn existing_foreign_database_is_not_repurposed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("unrelated.sqlite");
    let other = rusqlite::Connection::open(&path)?;
    other.execute_batch("CREATE TABLE existing_data (id TEXT PRIMARY KEY)")?;
    assert!(matches!(Store::open(&path), Err(Error::Invalid(_))));
    assert_eq!(
        other.query_row("PRAGMA application_id", [], |r| r.get::<_, u32>(0))?,
        0
    );
    assert_eq!(
        other.query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type='table'",
            [],
            |r| r.get::<_, u32>(0)
        )?,
        1
    );
    Ok(())
}

#[test]
fn expired_pending_work_is_never_claimed() -> Result<()> {
    let (owner, plan, ctx) = setup();
    let mut db = Store::memory()?;
    let run = db.start(&owner, "late", &plan, &ctx, 100)?;
    assert!(db.claim(&owner, run, &ctx, 600100)?.is_empty());
    let s = db.snapshot(&owner, run)?;
    assert_eq!(s.outcome, Some(Outcome::Failed));
    assert!(
        s.tasks
            .iter()
            .all(|t| t.state == State::TimedOut && t.attempts.is_empty())
    );
    assert_eq!(db.available()?.total, 2);
    Ok(())
}
