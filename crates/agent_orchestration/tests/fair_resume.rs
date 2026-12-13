//! Offline. Session state changes are host attestations on a logical clock.
mod common;
use agent_orchestration::{SessionEvent::*, *};

const ONE: Limits = Limits {
    total: 1,
    pi: 1,
    claude: 0,
    codex: 1,
};

fn peer(owner: &Owner) -> Owner {
    Owner {
        session: "peer".into(),
        ..owner.clone()
    }
}

fn pause(db: &mut Store, owner: &Owner) -> Result<SessionTicket> {
    let permit = db
        .reserve_session_at(owner, "parent", Engine::Pi, 0)?
        .unwrap();
    let t = permit.ticket();
    db.admit_session(owner, permit)?;
    db.observe_session(owner, t, PauseRequested)?;
    db.observe_session(owner, t, PauseConfirmed)?;
    Ok(t)
}

#[test]
fn parent_gets_the_next_turn_even_when_the_child_host_polls_first_after_restart() -> Result<()> {
    let (a, plan, ctx) = common::setup();
    let b = peer(&a);
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("resume.sqlite");
    let mut parent = Store::open(&path)?;
    let mut child = Store::open(&path)?;
    parent.set_limits(ONE)?;
    let t = pause(&mut parent, &a)?;
    let id = child.start(&b, "review", &plan, &ctx, 1)?;
    child.enqueue(&b, id, &ctx, 2)?;
    parent.enqueue_resume(&a, t, 3)?;
    // A cannot jump B even though the physical slot is still free.
    assert_eq!(parent.available()?, ONE);
    assert!(matches!(
        parent.resume_session_at(&a, t, 4),
        Err(Error::Capacity)
    ));
    let first = child.claim(&b, id, &ctx, 5)?;
    assert_eq!(first.len(), 1);
    assert!(matches!(
        parent.resume_session_at(&a, t, 6),
        Err(Error::Capacity)
    ));
    let lease = &parent.session_leases(&a)?[0];
    assert_eq!(lease.ticket, t);
    assert_eq!(lease.state, SessionState::Paused);
    child.complete(&b, first[0].ticket, Completion::Success("ok".into()), 7)?;
    assert!(child.claim(&b, id, &ctx, 8)?.is_empty());
    drop(parent);
    drop(child);

    let mut child = Store::open(&path)?;
    assert!(child.claim_queued(&b, id, &ctx, 9)?.is_empty());
    let mut parent = Store::open(&path)?;
    let permit = parent.resume_session_at(&a, t, 10)?;
    let next = permit.ticket();
    assert_eq!(next.id, t.id);
    assert_eq!(next.generation, t.generation + 1);
    assert!(matches!(
        parent.enqueue_resume(&a, t, 11),
        Err(Error::Stale)
    ));
    assert!(matches!(
        parent.resume_session_at(&a, t, 12),
        Err(Error::Stale)
    ));
    assert!(matches!(
        parent.observe_session(&a, t, Exited),
        Err(Error::Stale)
    ));
    parent.admit_session(&a, permit)?;
    assert!(child.claim(&b, id, &ctx, 13)?.is_empty());
    parent.observe_session(&a, next, Exited)?;
    let second = child.claim(&b, id, &ctx, 14)?;
    assert_eq!(second.len(), 1);
    assert_ne!(first[0].request.task, second[0].request.task);
    Ok(())
}

#[test]
fn only_the_paused_generation_and_its_owner_can_manage_the_wait() -> Result<()> {
    let (a, plan, ctx) = common::setup();
    let b = peer(&a);
    let mut db = Store::memory()?;
    db.set_limits(ONE)?;
    let permit = db.reserve_session_at(&a, "parent", Engine::Pi, 0)?.unwrap();
    let t = permit.ticket();
    assert!(matches!(db.enqueue_resume(&a, t, 1), Err(Error::State)));
    db.admit_session(&a, permit)?;
    assert!(matches!(db.enqueue_resume(&a, t, 2), Err(Error::State)));
    db.observe_session(&a, t, PauseRequested)?;
    assert!(matches!(db.enqueue_resume(&a, t, 3), Err(Error::State)));
    db.observe_session(&a, t, PauseConfirmed)?;
    assert!(matches!(db.enqueue_resume(&b, t, 4), Err(Error::NotFound)));
    db.enqueue_resume(&a, t, 5)?;
    assert!(matches!(db.withdraw_resume(&b, t), Err(Error::NotFound)));
    let id = db.start(&b, "review", &plan, &ctx, 6)?;
    assert!(db.claim(&b, id, &ctx, 7)?.is_empty());
    db.withdraw_resume(&a, t)?;
    assert_eq!(db.session_leases(&a)?[0].state, SessionState::Paused);
    assert_eq!(db.claim(&b, id, &ctx, 8)?.len(), 1);
    Ok(())
}

#[test]
fn exit_or_revocation_clears_priority_immediately() -> Result<()> {
    let (a, plan, ctx) = common::setup();
    let b = peer(&a);
    for revoke in [false, true] {
        let mut db = Store::memory()?;
        db.set_limits(ONE)?;
        let t = pause(&mut db, &a)?;
        db.enqueue_resume(&a, t, 1)?;
        let id = db.start(&b, "review", &plan, &ctx, 2)?;
        assert!(db.claim(&b, id, &ctx, 3)?.is_empty());
        if revoke {
            db.revoke_turn(&a, 4)?;
        } else {
            db.observe_session(&a, t, Exited)?;
        }
        assert_eq!(db.claim(&b, id, &ctx, 5)?.len(), 1);
        assert!(db.enqueue_resume(&a, t, 6).is_err());
    }
    Ok(())
}

#[test]
fn expired_resume_wait_yields_without_a_parent_poll_or_generation_change() -> Result<()> {
    let (a, plan, ctx) = common::setup();
    let b = peer(&a);
    let mut db = Store::memory()?;
    db.set_limits(ONE)?;
    let t = pause(&mut db, &a)?;
    db.enqueue_resume(&a, t, 1)?;
    let id = db.start(&b, "review", &plan, &ctx, 2)?;
    db.enqueue_resume(&a, t, 10)?;
    let expiry = 10 + QUEUE_LEASE_MS;
    assert!(db.claim(&b, id, &ctx, expiry - 1)?.is_empty());
    assert_eq!(db.claim(&b, id, &ctx, expiry)?.len(), 1);
    let lease = &db.session_leases(&a)?[0];
    assert_eq!(lease.state, SessionState::Paused);
    assert_eq!(lease.ticket, t);
    Ok(())
}
