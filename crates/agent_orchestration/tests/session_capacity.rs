//! Ordinary engine events are host attestations simulated offline. Competing
//! hosts use independent SQLite connections and the actual managed queue.
mod common;
use agent_orchestration::{SessionEvent::*, *};
use std::{sync::Barrier, thread};

const ONE: Limits = Limits {
    total: 1,
    pi: 1,
    claude: 0,
    codex: 1,
};

fn reserve(db: &mut Store, owner: &Owner, operation: &str) -> Result<SessionPermit> {
    db.reserve_session(owner, operation, Engine::Pi)?
        .ok_or(Error::Conflict)
}

#[test]
fn replay_never_grants_a_second_launch_and_distinct_owners_are_isolated() -> Result<()> {
    let (owner, _, _) = common::setup();
    let peer = Owner {
        turn: "peer".into(),
        ..owner.clone()
    };
    let mut db = Store::memory()?;
    assert!(matches!(
        reserve(&mut db, &owner, " "),
        Err(Error::Invalid(_))
    ));
    let permit = reserve(&mut db, &owner, "request")?;
    let ticket = permit.ticket();
    assert!(db.session_should_stop(&owner, ticket)?);
    assert!(db.reserve_session(&owner, "request", Engine::Pi)?.is_none());
    assert!(matches!(
        db.reserve_session(&owner, "request", Engine::Codex),
        Err(Error::Conflict)
    ));
    assert!(db.session_leases(&peer)?.is_empty());
    assert!(matches!(
        db.observe_session(&peer, ticket, Exited),
        Err(Error::NotFound)
    ));
    let other = reserve(&mut db, &peer, "request")?;
    assert_ne!(ticket, other.ticket());
    assert_eq!(db.available()?.total, 0);
    db.admit_session(&owner, permit)?;
    assert!(!db.session_should_stop(&owner, ticket)?);
    db.observe_session(&owner, ticket, Exited)?;
    db.observe_session(&owner, ticket, Exited)?;
    assert!(db.reserve_session(&owner, "request", Engine::Pi)?.is_none());
    assert_eq!(db.available()?.total, 1);
    db.observe_session(&peer, other.ticket(), Exited)?;
    assert!(matches!(db.admit_session(&peer, other), Err(Error::State)));
    assert_eq!(db.available()?, Limits::default());
    Ok(())
}

#[test]
fn one_slot_requires_confirmed_pause_then_explicit_resume_with_a_new_generation() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let mut db = Store::memory()?;
    db.set_limits(ONE)?;
    let permit = reserve(&mut db, &owner, "parent")?;
    let ticket = permit.ticket();
    db.admit_session(&owner, permit)?;
    let delegate = |db: &mut Store| db.delegate(&owner, "child", &plan, &["check-req"], &ctx, 1);
    assert!(matches!(delegate(&mut db), Err(Error::Capacity)));
    assert!(db.runs(&owner)?.is_empty());
    assert!(matches!(
        db.observe_session(&owner, ticket, PauseConfirmed),
        Err(Error::State)
    ));
    db.observe_session(&owner, ticket, PauseRequested)?;
    assert!(db.session_should_stop(&owner, ticket)?);
    assert_eq!(db.available()?.total, 0);
    assert!(matches!(delegate(&mut db), Err(Error::Capacity)));
    db.observe_session(&owner, ticket, PauseConfirmed)?;
    assert_eq!(db.available()?, ONE);
    let (_, jobs) = delegate(&mut db)?;
    assert_eq!(jobs.len(), 1);
    assert!(matches!(
        db.resume_session(&owner, ticket),
        Err(Error::Capacity)
    ));
    assert_eq!(db.session_leases(&owner)?[0].state, SessionState::Paused);
    db.complete(&owner, jobs[0].ticket, Completion::Success("ok".into()), 2)?;
    let next = db.resume_session(&owner, ticket)?;
    let next_id = next.ticket();
    assert_eq!(next_id.id, ticket.id);
    assert_eq!(next_id.generation, ticket.generation + 1);
    assert!(matches!(
        db.resume_session(&owner, ticket),
        Err(Error::Stale)
    ));
    for event in [PauseConfirmed, StopRequested, Exited, Uncertain] {
        assert!(matches!(
            db.observe_session(&owner, ticket, event),
            Err(Error::Stale)
        ));
    }
    db.admit_session(&owner, next)?;
    assert_eq!(db.available()?.total, 0);
    db.observe_session(&owner, next_id, Exited)?;
    assert_eq!(db.available()?, ONE);
    Ok(())
}

#[test]
fn disconnects_survive_reopen_and_revocation_without_implying_an_exit() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("leases.sqlite");
    let mut db = Store::open(&path)?;
    db.set_limits(ONE)?;
    let permit = reserve(&mut db, &owner, "ordinary")?;
    let ticket = permit.ticket();
    db.admit_session(&owner, permit)?;
    db.observe_session(&owner, ticket, PauseRequested)?;
    db.observe_session(&owner, ticket, StopRequested)?;
    assert!(matches!(
        db.observe_session(&owner, ticket, PauseConfirmed),
        Err(Error::State)
    ));
    db.observe_session(&owner, ticket, Uncertain)?;
    drop(db);
    let mut db = Store::open(&path)?;
    let peer = Owner {
        turn: "peer".into(),
        ..owner.clone()
    };
    let run = db.start(&peer, "other", &plan, &ctx, 1)?;
    assert_eq!(db.session_leases(&owner)?[0].state, SessionState::Uncertain);
    assert!(db.session_should_stop(&owner, ticket)?);
    assert!(db.claim(&peer, run, &ctx, 2)?.is_empty());
    db.revoke_turn(&owner, 3)?;
    assert!(db.session_leases(&owner)?[0].revoked);
    assert!(db.claim(&peer, run, &ctx, 4)?.is_empty());
    assert!(matches!(
        db.resume_session(&owner, ticket),
        Err(Error::Unauthorized)
    ));
    db.observe_session(&owner, ticket, Exited)?;
    assert_eq!(db.claim(&peer, run, &ctx, 5)?.len(), 1);
    Ok(())
}

#[test]
fn revoke_fences_before_admission_while_running_and_while_paused() -> Result<()> {
    let (owner, _, _) = common::setup();
    for state in [
        SessionState::Reserved,
        SessionState::Running,
        SessionState::Paused,
    ] {
        let mut db = Store::memory()?;
        let permit = reserve(&mut db, &owner, "parent")?;
        let ticket = permit.ticket();
        if state == SessionState::Reserved {
            db.revoke_turn(&owner, 1)?;
            assert!(matches!(
                db.admit_session(&owner, permit),
                Err(Error::Unauthorized)
            ));
        } else {
            db.admit_session(&owner, permit)?;
            if state == SessionState::Paused {
                db.observe_session(&owner, ticket, PauseRequested)?;
                db.observe_session(&owner, ticket, PauseConfirmed)?;
            }
            db.revoke_turn(&owner, 1)?;
        }
        assert!(db.session_should_stop(&owner, ticket)?);
        assert!(matches!(
            reserve(&mut db, &owner, "new"),
            Err(Error::Unauthorized)
        ));
        assert!(matches!(
            db.resume_session(&owner, ticket),
            Err(Error::Unauthorized)
        ));
        assert_eq!(
            db.available()?.total,
            if state == SessionState::Paused { 2 } else { 1 }
        );
        db.observe_session(&owner, ticket, Exited)?;
        assert_eq!(db.available()?, Limits::default());
    }
    Ok(())
}

#[test]
fn engine_caps_and_capacity_reductions_include_both_kinds_of_active_work() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let mut db = Store::memory()?;
    db.set_limits(Limits {
        total: 3,
        pi: 1,
        claude: 0,
        codex: 1,
    })?;
    let parent = reserve(&mut db, &owner, "pi")?;
    let run = db.start(&owner, "workflow", &plan, &ctx, 1)?;
    let jobs = db.claim(&owner, run, &ctx, 2)?;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].request.engine, Engine::Codex);
    assert_eq!(
        db.available()?,
        Limits {
            total: 1,
            pi: 0,
            claude: 0,
            codex: 0
        }
    );
    assert!(matches!(
        db.reserve_session(&owner, "bad", Engine::Codex),
        Err(Error::Capacity)
    ));
    db.set_limits(ONE)?;
    assert_eq!(db.available()?.total, 0);
    db.observe_session(&owner, parent.ticket(), Exited)?;
    assert_eq!(db.available()?.total, 0);
    db.complete(&owner, jobs[0].ticket, Completion::Interrupted, 3)?;
    assert_eq!(db.available()?, ONE);
    assert_eq!(db.claim(&owner, run, &ctx, 4)?.len(), 1);
    Ok(())
}

#[test]
fn ordinary_and_managed_connections_race_for_the_same_last_slot() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("shared.sqlite");
    let mut ordinary = Store::open(&path)?;
    let mut managed = Store::open(&path)?;
    managed.set_limits(ONE)?;
    let run = managed.start(&owner, "child", &plan, &ctx, 1)?;
    let barrier = Barrier::new(2);
    let (permit, jobs) = thread::scope(|scope| {
        let reserve = scope.spawn(|| {
            barrier.wait();
            ordinary.reserve_session(&owner, "parent", Engine::Pi)
        });
        barrier.wait();
        let jobs = managed.claim(&owner, run, &ctx, 2);
        (reserve.join().unwrap(), jobs)
    });
    let jobs = jobs?;
    match permit {
        Err(Error::Capacity) => {
            assert_eq!(jobs.len(), 1);
            assert!(ordinary.session_leases(&owner)?.is_empty());
        }
        Ok(Some(_)) => assert!(jobs.is_empty()),
        _ => panic!("unexpected capacity decision"),
    }
    assert_eq!(ordinary.available()?.total, 0);
    assert_eq!(managed.available()?.total, 0);
    Ok(())
}

#[test]
fn multiple_parents_can_yield_and_racing_resumes_do_not_double_grant() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("resume.sqlite");
    let mut db = Store::open(&path)?;
    let mut other = Store::open(&path)?;
    let another = Owner {
        session: "another".into(),
        ..owner.clone()
    };
    let start = |db: &mut Store, o: &Owner| -> Result<SessionTicket> {
        let permit = reserve(db, o, "parent")?;
        let ticket = permit.ticket();
        db.admit_session(o, permit)?;
        Ok(ticket)
    };
    let first = start(&mut db, &owner)?;
    let second = start(&mut other, &another)?;
    let run = db.start(&owner, "batch", &plan, &ctx, 1)?;
    assert!(db.claim(&owner, run, &ctx, 2)?.is_empty());
    for (o, t) in [(&owner, first), (&another, second)] {
        db.observe_session(o, t, PauseRequested)?;
        db.observe_session(o, t, PauseConfirmed)?;
    }
    let jobs = db.claim(&owner, run, &ctx, 3)?;
    assert_eq!(jobs.len(), 2);
    for job in jobs {
        db.complete(&owner, job.ticket, Completion::Success("ok".into()), 4)?;
    }
    let barrier = Barrier::new(2);
    let (left, right) = thread::scope(|scope| {
        let second = scope.spawn(|| {
            barrier.wait();
            other.resume_session(&owner, first)
        });
        barrier.wait();
        (db.resume_session(&owner, first), second.join().unwrap())
    });
    assert!(matches!(
        (left, right),
        (Ok(_), Err(Error::Stale)) | (Err(Error::Stale), Ok(_))
    ));
    assert_eq!(db.available()?.total, 1);
    assert_eq!(db.session_leases(&owner)?[0].ticket.generation, 2);
    Ok(())
}

#[test]
fn simultaneous_reservations_for_one_intent_never_grant_two_launches() -> Result<()> {
    let (owner, _, _) = common::setup();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("replay.sqlite");
    let mut db = Store::open(&path)?;
    let mut other = Store::open(&path)?;
    assert!(matches!(
        reserve(&mut db, &owner, "turn\0alias"),
        Err(Error::Invalid(_))
    ));
    let barrier = Barrier::new(2);
    let (left, right) = thread::scope(|scope| {
        let peer = scope.spawn(|| {
            barrier.wait();
            other.reserve_session(&owner, "turn", Engine::Codex)
        });
        barrier.wait();
        (
            db.reserve_session(&owner, "turn", Engine::Codex),
            peer.join().unwrap(),
        )
    });
    let permit = match (left?, right?) {
        (Some(permit), None) | (None, Some(permit)) => permit,
        _ => panic!("expected exactly one permit"),
    };
    let ticket = permit.ticket();
    // A crash before admission cannot silently retry the stored intent.
    drop((permit, db, other));
    let mut db = Store::open(&path)?;
    assert!(db.reserve_session(&owner, "turn", Engine::Codex)?.is_none());
    assert_eq!(db.session_leases(&owner)?[0].ticket, ticket);
    assert_eq!(db.available()?.codex, 1);
    db.observe_session(&owner, ticket, Exited)?;
    assert_eq!(db.available()?, Limits::default());
    Ok(())
}

#[test]
fn schema_upgrade_keeps_active_work_and_unknown_versions_are_left_alone() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("older.sqlite");
    let mut db = Store::open(&path)?;
    db.set_limits(ONE)?;
    let id = db.start(&owner, "existing", &plan, &ctx, 1)?;
    let ticket = db.claim(&owner, id, &ctx, 2)?[0].ticket;
    drop(db);
    // Simulate the previous PGOR layout without any v2 tables.
    {
        let old = rusqlite::Connection::open(&path)?;
        old.execute_batch(
            "DROP TABLE session_leases;
            DROP TABLE IF EXISTS signed_approvals;
            DROP TABLE IF EXISTS project_approvers;
            PRAGMA user_version=1;",
        )?;
    }
    let mut db = Store::open(&path)?;
    assert!(matches!(
        reserve(&mut db, &owner, "parent"),
        Err(Error::Capacity)
    ));
    assert_eq!(
        db.snapshot(&owner, id)?.tasks[0].current().unwrap().ticket,
        ticket
    );
    db.complete(&owner, ticket, Completion::Interrupted, 3)?;
    let _permit = reserve(&mut db, &owner, "parent")?;
    drop(db);
    let raw = rusqlite::Connection::open(&path)?;
    let version = || raw.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0));
    assert_eq!(version()?, 6);
    raw.execute_batch("PRAGMA user_version=9999;")?;
    assert!(matches!(Store::open(&path), Err(Error::Invalid(_))));
    assert_eq!(version()?, 9999);
    Ok(())
}

#[test]
fn paused_checkpoint_cannot_be_downgraded_by_a_build_without_a_driver() -> Result<()> {
    let (owner, _, _) = common::setup();
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("db");
    let mut db = Store::open(&path)?;
    let permit = reserve(&mut db, &owner, "parent")?;
    let ticket = permit.ticket();
    db.admit_session(&owner, permit)?;
    db.observe_session(&owner, ticket, PauseRequested)?;
    db.observe_session(&owner, ticket, PauseConfirmed)?;
    drop(db);
    let raw = rusqlite::Connection::open(&path)?;
    raw.execute(
        "UPDATE session_leases SET body=json_set(body,'$.pi_checkpoint',json(?1))",
        [serde_json::to_string(&[4u8; 32])?],
    )?;
    drop(raw);
    let mut db = Store::open(&path)?;
    db.observe_session(&owner, ticket, PauseConfirmed)?;
    assert_eq!(db.session_leases(&owner)?[0].pi_checkpoint, Some([4; 32]));
    assert!(matches!(
        db.resume_session(&owner, ticket),
        Err(Error::Unauthorized)
    ));
    assert_eq!(db.session_leases(&owner)?[0].ticket, ticket);
    assert_eq!(db.available()?, Limits::default());
    Ok(())
}

#[cfg(all(target_os = "macos", feature = "driver-session"))]
#[test]
fn native_pause_and_resume_are_scoped_to_a_live_pi_lease() -> Result<()> {
    use agent_core::{NativeResume, Output};
    let (owner, _, _) = common::setup();
    let peer = Owner {
        turn: "other".into(),
        ..owner.clone()
    };
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let path = root.join("native.jsonl");
    let reference = NativeResume::Provider {
        id: "p".into(),
        path: Some(path.clone()),
    };
    let ok = Output::Exit(Some(0));
    let mut db = Store::memory()?;
    db.set_limits(ONE)?;
    let permit = reserve(&mut db, &owner, "first")?;
    let ticket = permit.ticket();
    db.admit_session(&owner, permit)?;
    db.observe_session(&owner, ticket, PauseRequested)?;
    assert!(matches!(
        db.confirm_pi_pause(&peer, ticket, &ok, &reference, &root),
        Err(Error::NotFound)
    ));
    assert!(
        db.confirm_pi_pause(&owner, ticket, &ok, &reference, &root)
            .is_err()
    );
    std::fs::write(
        &path,
        concat!(
            "{\"type\":\"session\",\"id\":\"p\"}\n",
            "{\"type\":\"message\",\"id\":\"a\",\"message\":{\"role\":\"assistant\"}}\n"
        ),
    )?;
    for code in [None, Some(1)] {
        assert!(matches!(
            db.confirm_pi_pause(&owner, ticket, &Output::Exit(code), &reference, &root),
            Err(Error::State)
        ));
    }
    assert_eq!(db.available()?.total, 0);
    db.confirm_pi_pause(&owner, ticket, &ok, &reference, &root)?;
    assert_eq!(db.available()?, ONE);
    assert!(matches!(
        db.resume_pi_session(&peer, ticket, &reference, &root),
        Err(Error::NotFound)
    ));
    let resumed = db.resume_pi_session(&owner, ticket, &reference, &root)?;
    let new_ticket = resumed.ticket();
    db.admit_session(&owner, resumed)?;
    assert!(matches!(
        db.resume_pi_session(&owner, ticket, &reference, &root),
        Err(Error::Stale)
    ));
    assert!(db.session_leases(&owner)?[0].pi_checkpoint.is_none());
    db.observe_session(&owner, new_ticket, PauseRequested)?;
    db.confirm_pi_pause(&owner, new_ticket, &ok, &reference, &root)?;
    db.revoke_turn(&owner, 100)?;
    std::fs::remove_file(path)?;
    assert!(matches!(
        db.resume_pi_session(&owner, new_ticket, &reference, &root),
        Err(Error::Unauthorized)
    ));
    assert_eq!(db.available()?, ONE);
    Ok(())
}
