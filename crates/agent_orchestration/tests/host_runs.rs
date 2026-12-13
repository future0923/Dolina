use agent_orchestration::*;

fn owner(project: &str, turn: &str) -> Owner {
    Owner {
        project: project.into(),
        session: "conversation-1".into(),
        stage: "crew".into(),
        turn: turn.into(),
    }
}

fn record(owner: &Owner, created: u64, over: bool, body: &str) -> HostRun {
    HostRun {
        owner: owner.clone(),
        id: owner.turn.clone(),
        created,
        over,
        body: body.into(),
    }
}

fn limits(n: usize) -> Limits {
    Limits {
        total: n,
        pi: n,
        codex: n,
        claude: n,
    }
}

#[test]
fn records_are_listed_by_project_and_stay_with_their_owner() -> Result<()> {
    let mut db = Store::memory()?;
    let a = owner("/work/a", "run-1");
    let b = owner("/work/b", "run-2");
    db.save_host_run(&record(&a, 2, false, "{\"step\":0}"), &[])?;
    db.save_host_run(&record(&b, 1, true, "{}"), &[])?;
    db.save_host_run(&record(&a, 2, true, "{\"step\":1}"), &[])?;
    let all = db.host_runs(None)?;
    assert_eq!(
        all.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["run-2", "run-1"]
    );
    let only_a = db.host_runs(Some("/work/a"))?;
    assert_eq!(only_a.len(), 1);
    assert_eq!(
        (only_a[0].over, only_a[0].body.as_str()),
        (true, "{\"step\":1}")
    );
    assert_eq!(only_a[0].owner, a);
    let thief = Owner {
        project: "/work/b".into(),
        ..a.clone()
    };
    assert!(matches!(
        db.save_host_run(&record(&thief, 3, false, "{}"), &[]),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        db.save_host_run(
            &HostRun {
                id: " ".into(),
                ..record(&a, 1, false, "{}")
            },
            &[]
        ),
        Err(Error::Invalid(_))
    ));
    Ok(())
}

#[test]
fn a_record_and_its_lease_change_commit_together() -> Result<()> {
    let mut db = Store::memory()?;
    db.set_limits(limits(1))?;
    let run = owner("/work/a", "run-1");
    let permit = db
        .reserve_session(&run, "run-1/0/1", Engine::Pi)?
        .expect("new attempt");
    let ticket = permit.ticket();
    db.save_host_run(&record(&run, 1, false, "{\"live\":true}"), &[])?;
    db.admit_session(&run, permit)?;
    assert_eq!(db.available()?.total, 0);
    assert!(matches!(
        db.reserve_session(&run, "run-1/1/1", Engine::Codex),
        Err(Error::Capacity)
    ));

    // A stale ticket rolls back the whole save, the body included.
    let stale = SessionTicket {
        generation: 9,
        ..ticket
    };
    assert!(
        db.save_host_run(
            &record(&run, 1, true, "{\"lost\":true}"),
            &[(stale, SessionEvent::Exited)]
        )
        .is_err()
    );
    assert_eq!(db.host_runs(None)?[0].body, "{\"live\":true}");
    assert_eq!(db.available()?.total, 0);

    // A stop request keeps the slot until the exit is confirmed.
    db.save_host_run(
        &record(&run, 1, false, "{\"stopping\":true}"),
        &[(ticket, SessionEvent::StopRequested)],
    )?;
    assert_eq!(db.available()?.total, 0);
    db.save_host_run(
        &record(&run, 1, true, "{\"done\":true}"),
        &[(ticket, SessionEvent::Exited)],
    )?;
    assert_eq!(db.available()?.total, 1);
    assert_eq!(db.session_leases(&run)?[0].state, SessionState::Exited);
    Ok(())
}

#[test]
fn pruning_drops_old_finished_records_but_keeps_held_ones() -> Result<()> {
    let mut db = Store::memory()?;
    let held = owner("/work/a", "held");
    let permit = db
        .reserve_session(&held, "held/0/1", Engine::Codex)?
        .unwrap();
    db.save_host_run(&record(&held, 1, true, "{}"), &[])?;
    db.admit_session(&held, permit)?;
    for (n, turn) in ["old", "middle", "new"].iter().enumerate() {
        let run = owner("/work/a", turn);
        let permit = db
            .reserve_session(&run, &format!("{turn}/0/1"), Engine::Pi)?
            .unwrap();
        let ticket = permit.ticket();
        db.admit_session(&run, permit)?;
        db.save_host_run(
            &record(&run, 2 + n as u64, true, "{}"),
            &[(ticket, SessionEvent::Exited)],
        )?;
    }
    db.save_host_run(&record(&owner("/work/a", "live"), 9, false, "{}"), &[])?;
    assert_eq!(db.prune_host_runs(3)?, ["old", "middle"]);
    let left: Vec<String> = db.host_runs(None)?.into_iter().map(|r| r.id).collect();
    assert_eq!(left, ["held", "new", "live"]);
    assert!(db.session_leases(&owner("/work/a", "old"))?.is_empty());
    assert_eq!(db.session_leases(&held)?.len(), 1);
    assert!(db.prune_host_runs(10)?.is_empty());
    Ok(())
}

#[test]
fn records_and_held_leases_survive_reopening() -> Result<()> {
    let dir = tempfile::tempdir().map_err(Error::Io)?;
    let path = dir.path().join("orchestration.db");
    let run = owner("/work/a", "run-1");
    let ticket = {
        let mut db = Store::open(&path)?;
        db.set_limits(limits(2))?;
        let permit = db
            .reserve_session(&run, "run-1/0/1", Engine::Claude)?
            .unwrap();
        let ticket = permit.ticket();
        db.save_host_run(&record(&run, 1, false, "{\"live\":true}"), &[])?;
        db.admit_session(&run, permit)?;
        ticket
    };
    let mut db = Store::open(&path)?;
    assert_eq!(db.host_runs(None)?[0].body, "{\"live\":true}");
    let leases = db.session_leases(&run)?;
    assert_eq!(
        (leases[0].ticket, leases[0].state),
        (ticket, SessionState::Running)
    );
    assert_eq!(db.available()?.claude, 1);
    db.save_host_run(
        &record(&run, 1, false, "{\"check\":true}"),
        &[(ticket, SessionEvent::Uncertain)],
    )?;
    assert_eq!(db.available()?.claude, 1);
    db.save_host_run(
        &record(&run, 1, true, "{}"),
        &[(ticket, SessionEvent::Exited)],
    )?;
    assert_eq!(db.available()?.claude, 2);
    Ok(())
}
