//! Offline. Host sessions and delegated members waiting in one rotation,
//! and the host inbox that carries a run's result to its conversation.
use agent_orchestration::{SessionEvent::*, *};

const ONE: Limits = Limits {
    total: 1,
    pi: 1,
    codex: 1,
    claude: 1,
};

fn owner(session: &str, stage: &str, turn: &str) -> Owner {
    Owner {
        project: "/work".into(),
        session: session.into(),
        stage: stage.into(),
        turn: turn.into(),
    }
}

fn run(owner: &Owner, over: bool) -> HostRun {
    HostRun {
        owner: owner.clone(),
        id: owner.turn.clone(),
        created: 1,
        over,
        body: "{}".into(),
    }
}

/// Take a slot for a waiting session and mark it running.
fn take(db: &mut Store, owner: &Owner, ticket: SessionTicket, now: u64) -> Result<SessionTicket> {
    let permit = db.resume_session_at(owner, ticket, now)?;
    let next = permit.ticket();
    db.admit_session(owner, permit)?;
    Ok(next)
}

#[test]
fn a_waiting_chat_gets_a_turn_between_members_of_a_delegation() -> Result<()> {
    let mut db = Store::memory()?;
    db.set_limits(ONE)?;
    let busy = owner("other", "chat", "chat");
    let permit = db
        .reserve_session_at(&busy, "turn-0", Engine::Pi, 0)?
        .unwrap();
    let held = permit.ticket();
    db.admit_session(&busy, permit)?;

    // The delegation queues both members first, then a chat queues one turn.
    let crew = owner("c1", "crew", "run-1");
    let chat = owner("c2", "chat", "chat");
    let m1 = db.prepare_session(&crew, "run-1/0/1", Engine::Pi)?;
    let m2 = db.prepare_session(&crew, "run-1/1/1", Engine::Codex)?;
    assert_eq!(
        db.prepare_session(&crew, "run-1/0/1", Engine::Pi)?,
        m1,
        "repeating returns the same wait"
    );
    let turn = db.prepare_session(&chat, "turn-1", Engine::Pi)?;
    for (who, ticket, now) in [(&crew, m1, 1), (&crew, m2, 2), (&chat, turn, 3)] {
        db.enqueue_resume(who, ticket, now)?;
    }
    assert!(
        !db.session_can_start_at(&crew, Some(m1), Engine::Pi, 4)?,
        "no slot yet"
    );
    assert!(!db.session_can_start_at(&busy, None, Engine::Pi, 4)?);

    db.observe_session(&busy, held, Exited)?;
    db.forget_session(&busy, held)?;
    assert!(db.session_can_start_at(&crew, Some(m1), Engine::Pi, 5)?);
    assert!(!db.session_can_start_at(&chat, Some(turn), Engine::Pi, 5)?);
    assert!(
        !db.session_can_start_at(&busy, None, Engine::Pi, 5)?,
        "unqueued work waits behind the queue"
    );
    let first = take(&mut db, &crew, m1, 5)?;
    assert_eq!(first.generation, 1);

    // The member finishes. The chat goes before the delegation's second member.
    db.observe_session(&crew, first, Exited)?;
    for (who, ticket, now) in [(&crew, m2, 6), (&chat, turn, 6)] {
        db.enqueue_resume(who, ticket, now)?;
    }
    assert!(db.session_can_start_at(&chat, Some(turn), Engine::Pi, 7)?);
    assert!(!db.session_can_start_at(&crew, Some(m2), Engine::Codex, 7)?);
    assert!(matches!(
        db.resume_session_at(&crew, m2, 7),
        Err(Error::Capacity)
    ));
    let chatting = take(&mut db, &chat, turn, 7)?;
    db.observe_session(&chat, chatting, Exited)?;
    db.forget_session(&chat, chatting)?;
    assert!(db.session_leases(&chat)?.is_empty());

    db.enqueue_resume(&crew, m2, 8)?;
    assert!(db.session_can_start_at(&crew, Some(m2), Engine::Codex, 9)?);
    take(&mut db, &crew, m2, 9)?;
    Ok(())
}

#[test]
fn an_expired_wait_loses_its_turn_and_only_idle_leases_can_be_forgotten() -> Result<()> {
    let mut db = Store::memory()?;
    db.set_limits(ONE)?;
    let a = owner("a", "chat", "chat");
    let b = owner("b", "chat", "chat");
    let wait = db.prepare_session(&a, "turn", Engine::Pi)?;
    db.enqueue_resume(&a, wait, 0)?;
    assert!(!db.session_can_start_at(&b, None, Engine::Pi, 1)?);
    assert!(
        db.session_can_start_at(&b, None, Engine::Pi, QUEUE_LEASE_MS + 1)?,
        "not renewed"
    );
    assert!(matches!(
        db.prepare_session(&a, "turn", Engine::Codex),
        Err(Error::Conflict)
    ));

    let running = take(&mut db, &a, wait, QUEUE_LEASE_MS + 2)?;
    assert!(
        matches!(db.forget_session(&a, running), Err(Error::State)),
        "still holding"
    );
    assert!(matches!(db.forget_session(&a, wait), Err(Error::Stale)));
    assert!(
        matches!(
            db.prepare_session(&a, "turn", Engine::Pi),
            Err(Error::State)
        ),
        "already ran"
    );
    db.observe_session(&a, running, StopRequested)?;
    assert!(matches!(db.forget_session(&a, running), Err(Error::State)));
    db.observe_session(&a, running, Exited)?;
    db.forget_session(&a, running)?;

    let waiting = db.prepare_session(&b, "turn", Engine::Pi)?;
    db.enqueue_resume(&b, waiting, QUEUE_LEASE_MS + 3)?;
    db.forget_session(&b, waiting)?;
    assert!(
        db.session_can_start_at(&a, None, Engine::Pi, QUEUE_LEASE_MS + 4)?,
        "the wait went with it"
    );
    Ok(())
}

#[test]
fn leases_are_listed_by_stage_for_reconciling() -> Result<()> {
    let mut db = Store::memory()?;
    let chat = owner("a", "chat", "chat");
    let crew = owner("a", "crew", "run");
    db.prepare_session(&chat, "turn", Engine::Pi)?;
    db.prepare_session(&crew, "run/0/1", Engine::Codex)?;
    let chats = db.stage_leases("chat")?;
    assert_eq!(chats.len(), 1);
    assert_eq!(chats[0].0, chat);
    assert_eq!(chats[0].1.state, SessionState::Paused);
    assert_eq!(db.stage_leases("crew")?.len(), 1);
    Ok(())
}

#[test]
fn only_the_latest_result_goes_and_a_possible_send_is_never_reopened() -> Result<()> {
    let mut db = Store::memory()?;
    let a = owner("c1", "crew", "run-1");
    db.save_host_run(&run(&a, true), &[])?;
    let first = db.post_host_report(&a, "run-1", "部分结果")?;
    assert_eq!((first.version, first.state), (1, HostReportState::Ready));
    assert_eq!(
        db.post_host_report(&a, "run-1", "部分结果")?,
        first,
        "same text is a no-op"
    );
    assert!(first.matches("部分结果"));

    assert_eq!(
        db.move_host_report(&a, "run-1", 1, "部分结果", HostReportMove::Attach)?,
        HostReportState::Pending
    );
    assert!(matches!(
        db.move_host_report(&a, "run-1", 1, "部分结果", HostReportMove::Attach),
        Err(Error::State)
    ));
    assert!(matches!(
        db.move_host_report(&a, "run-1", 1, "别的", HostReportMove::Confirm),
        Err(Error::Conflict)
    ));

    // A retry finished while the first version was on its way.
    let second = db.post_host_report(&a, "run-1", "完整结果")?;
    assert_eq!((second.version, second.state), (2, HostReportState::Ready));
    assert_eq!(
        db.move_host_report(&a, "run-1", 1, "部分结果", HostReportMove::Return)?,
        HostReportState::Replaced
    );
    db.move_host_report(&a, "run-1", 2, "完整结果", HostReportMove::Attach)?;
    assert_eq!(
        db.move_host_report(&a, "run-1", 2, "完整结果", HostReportMove::Confirm)?,
        HostReportState::Received
    );
    assert!(matches!(
        db.move_host_report(&a, "run-1", 2, "完整结果", HostReportMove::Return),
        Err(Error::State)
    ));
    let states: Vec<_> = db
        .host_reports(&a)?
        .into_iter()
        .map(|r| (r.version, r.state))
        .collect();
    assert_eq!(
        states,
        [
            (1, HostReportState::Replaced),
            (2, HostReportState::Received)
        ]
    );

    // A newer result replaces an older one that never left.
    let third = db.post_host_report(&a, "run-1", "再次重试")?;
    db.post_host_report(&a, "run-1", "第四版")?;
    assert_eq!(
        db.host_reports(&a)?
            .iter()
            .find(|r| r.version == third.version)
            .unwrap()
            .state,
        HostReportState::Replaced
    );

    let stranger = owner("c2", "crew", "run-1");
    assert!(matches!(
        db.post_host_report(&stranger, "run-1", "x"),
        Err(Error::NotFound)
    ));
    assert!(db.host_reports(&stranger)?.is_empty());
    assert!(matches!(
        db.post_host_report(&a, "missing", "x"),
        Err(Error::NotFound)
    ));
    Ok(())
}

#[test]
fn pruning_keeps_runs_whose_result_has_not_arrived() -> Result<()> {
    let mut db = Store::memory()?;
    let waiting = owner("c1", "crew", "run-1");
    let sent = owner("c1", "crew", "run-2");
    let newest = owner("c1", "crew", "run-3");
    for o in [&waiting, &sent, &newest] {
        db.save_host_run(&run(o, true), &[])?;
    }
    db.post_host_report(&waiting, "run-1", "a")?;
    db.post_host_report(&sent, "run-2", "b")?;
    db.move_host_report(&sent, "run-2", 1, "b", HostReportMove::Attach)?;
    db.move_host_report(&sent, "run-2", 1, "b", HostReportMove::Confirm)?;
    assert_eq!(
        db.prune_host_runs(1)?,
        ["run-2", "run-3"],
        "the waiting run stays even though it is oldest"
    );
    assert!(
        db.host_reports(&sent)?.is_empty(),
        "its versions go with it"
    );
    assert_eq!(db.host_reports(&waiting)?.len(), 1);
    Ok(())
}
