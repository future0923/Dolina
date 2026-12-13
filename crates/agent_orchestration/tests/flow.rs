//! Full 0.2 example with deterministic worker responses and a host-only decision.
mod common;
use agent_orchestration::*;
use uuid::Uuid;

const NEEDS: &str = r#"{"needs-fix":true,"finding":"reuse key","private":"no forwarding"}"#;
const COVERAGE: &str = r#"{"coverage":"retry exhaustion","private":"private evidence"}"#;
const CONTINUE: &str = r#"{"done":false,"feedback":"add limit test","plan":"draft"}"#;
const FINAL: &str = r#"{"done":true,"plan":"ready"}"#;

#[path = "common/flow.rs"]
mod flow_fixture;
use flow_fixture::setup;

fn done(s: &str) -> Completion {
    Completion::Success(s.to_owned())
}

fn review(db: &mut Store, owner: &Owner, flow: &Flow, ctx: &Context, req: &str) -> Result<Uuid> {
    let id = db.start_flow(owner, "review", flow, ctx, 0)?;
    let jobs = db.claim(owner, id, ctx, 1)?;
    assert_eq!(jobs.len(), 2);
    db.complete(owner, jobs[1].ticket, done(COVERAGE), 2)?;
    assert!(db.claim(owner, id, ctx, 3)?.is_empty());
    db.complete(owner, jobs[0].ticket, done(req), 4)?;
    Ok(id)
}
fn question(db: &Store, owner: &Owner, id: Uuid) -> Result<Uuid> {
    let s = db.snapshot(owner, id)?;
    assert_eq!(s.tasks[2].state, State::Awaiting);
    assert_eq!(s.tasks[3].state, State::Omitted);
    Ok(s.tasks[2].question.as_ref().unwrap().id)
}

#[test]
fn persisted_review_appends_a_worker_and_reauthorizes_each_pass() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("flows.sqlite");
    let (owner, flow, mut ctx) = setup();
    let mut db = Store::open(&path)?;
    db.publish_flow(&owner.project, &flow)?;
    let flow = db.flow(&owner.project, "refund-review-flow", 1)?;
    let id = review(&mut db, &owner, &flow, &ctx, NEEDS)?;
    let first = question(&db, &owner, id)?;
    assert_eq!(db.available()?, Limits::default());
    assert!(db.claim(&owner, id, &ctx, 6)?.is_empty());
    assert!(db.append(&owner, id, "extra", &["follow-up"], &ctx, 7)?);
    assert!(!db.append(&owner, id, "extra", &["follow-up"], &ctx, 8)?);
    assert_eq!(db.start_flow(&owner, "review", &flow, &ctx, 9)?, id);
    let extra = db.claim(&owner, id, &ctx, 10)?;
    assert_eq!(extra.len(), 1);
    assert_eq!(extra[0].request.task, "follow-up");
    assert_eq!(extra[0].request.inputs.len(), 1);
    db.complete(&owner, extra[0].ticket, done("independent"), 11)?;
    assert!(matches!(
        db.decide(&owner, id, first, Decision::Approve, 12),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        db.decide(&owner, id, first, Decision::Provide("  "), 12),
        Err(Error::Invalid(_))
    ));
    db.decide(&owner, id, first, Decision::Provide("private note 169"), 13)?;
    drop(db);
    let mut db = Store::open(&path)?;
    assert!(!db.snapshot(&owner, id)?.accepting);
    assert!(matches!(
        db.claim(&owner, id, &ctx, 14),
        Err(Error::Unauthorized)
    ));
    ctx.answers.insert(first, "substitution".into());
    assert!(matches!(
        db.claim(&owner, id, &ctx, 15),
        Err(Error::Unauthorized)
    ));
    ctx.answers.insert(first, "private note 169".into());
    // Ambient values and unrelated fields must never replace mapped fields.
    ctx.inputs.insert("issue".into(), "spoof".into());
    let fix = db.claim(&owner, id, &ctx, 16)?;
    assert_eq!(fix.len(), 1);
    assert_eq!(
        fix[0].request.inputs,
        Inputs::from([
            ("requirements".into(), "COMMON_32".into()),
            ("issue".into(), "reuse key".into()),
            ("gaps".into(), "retry exhaustion".into()),
            ("note".into(), "private note 169".into())
        ])
    );
    db.complete(&owner, fix[0].ticket, done(CONTINUE), 17)?;
    let next = question(&db, &owner, id)?;
    assert_ne!(first, next);
    assert!(db.inbox(&owner, id, 0)?.is_empty());
    assert!(matches!(
        db.decide(&owner, id, first, Decision::Provide("private note 169"), 18),
        Err(Error::Stale)
    ));
    assert!(db.claim(&owner, id, &ctx, 19)?.is_empty());
    db.decide(&owner, id, next, Decision::Provide("retry limit"), 20)?;
    ctx.answers.clear();
    ctx.answers.insert(next, "retry limit".into());
    let second = db.claim(&owner, id, &ctx, 21)?;
    assert_eq!(second.len(), 1);
    assert_ne!(second[0].ticket, fix[0].ticket);
    assert_eq!(second[0].request.inputs["feedback"], "add limit test");
    assert_eq!(second[0].request.inputs["note"], "retry limit");
    assert!(matches!(
        db.complete(&owner, fix[0].ticket, done(FINAL), 22),
        Err(Error::Stale)
    ));
    db.complete(&owner, second[0].ticket, done(FINAL), 23)?;
    let history = db.snapshot(&owner, id)?;
    assert_eq!(history.tasks[2].attempts[0].authorization, Some(first));
    assert_eq!(history.tasks[2].attempts[1].authorization, Some(next));
    let reports = db.inbox(&owner, id, 0)?;
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].outcome, Outcome::Succeeded);
    assert_eq!(reports[0].entries.len(), 5);
    assert_eq!(reports[0].entries[2].output.as_deref(), Some(FINAL));
    assert_eq!(reports[0].entries[3].state, State::Omitted);
    assert_eq!(reports[0].entries[4].task, "follow-up");
    assert!(!String::from_utf8_lossy(&std::fs::read(&path)?).contains("private note 169"));
    Ok(())
}

#[test]
fn negative_branch_no_gate_and_a_late_selection_window() -> Result<()> {
    let (owner, flow, ctx) = setup();
    let mut db = Store::memory()?;
    let id = review(&mut db, &owner, &flow, &ctx, r#"{"needs-fix":false}"#)?;
    let work = db.claim(&owner, id, &ctx, 6)?;
    assert_eq!(work.len(), 1);
    assert_eq!(work[0].request.task, "summary");
    assert_eq!(work[0].request.inputs.len(), 1);
    db.complete(&owner, work[0].ticket, done("no changes"), 7)?;
    assert!(db.inbox(&owner, id, 0)?.is_empty());
    db.seal(&owner, id, 8)?;
    db.seal(&owner, id, 9)?;
    let inbox = db.inbox(&owner, id, 0)?;
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].entries[2].state, State::Omitted);
    assert_eq!(inbox[0].outcome, Outcome::Succeeded);
    assert!(matches!(
        db.append(&owner, id, "late", &["follow-up"], &ctx, 10),
        Err(Error::State)
    ));
    Ok(())
}

#[test]
fn malformed_conditions_are_never_false_and_never_launch_a_worker() -> Result<()> {
    let (owner, mut flow, ctx) = setup();
    flow.optional.clear();
    for reply in [
        "false",
        "{}",
        r#"{"needs-fix":null}"#,
        r#"{"needs-fix":"false"}"#,
        r#"{"needs-fix":false,"needs-fix":true}"#,
    ] {
        let mut db = Store::memory()?;
        let id = review(&mut db, &owner, &flow, &ctx, reply)?;
        assert!(db.claim(&owner, id, &ctx, 5)?.is_empty());
        let status = db.snapshot(&owner, id)?;
        assert_eq!(status.tasks[2].state, State::InvalidData);
        assert_eq!(status.tasks[3].state, State::InvalidData);
        assert_eq!(status.outcome, Some(Outcome::Partial));
    }
    Ok(())
}

#[test]
fn neither_a_mapping_nor_a_grant_alone_permits_forwarding() -> Result<()> {
    let (owner, flow, mut ctx) = setup();
    let mut db = Store::memory()?;
    let allowed = std::mem::take(&mut ctx.transfers);
    assert!(matches!(
        db.start_flow(&owner, "no-route", &flow, &ctx, 0),
        Err(Error::Unauthorized)
    ));
    ctx.transfers = allowed;
    ctx.routes
        .get_mut("req-reviewer")
        .unwrap()
        .0
        .inputs
        .remove("gaps");
    assert!(matches!(
        db.start_flow(&owner, "no-grant", &flow, &ctx, 0),
        Err(Error::Unauthorized)
    ));
    assert!(db.runs(&owner)?.is_empty());
    ctx.routes
        .get_mut("req-reviewer")
        .unwrap()
        .0
        .inputs
        .insert("gaps".into());
    let id = review(&mut db, &owner, &flow, &ctx, NEEDS)?;
    let q = question(&db, &owner, id)?;
    db.decide(&owner, id, q, Decision::Provide("ok"), 5)?;
    ctx.answers.insert(q, "ok".into());
    ctx.transfers.clear();
    assert!(matches!(
        db.claim(&owner, id, &ctx, 6),
        Err(Error::Unauthorized)
    ));
    assert_eq!(db.available()?, Limits::default());
    Ok(())
}

#[test]
fn rejection_deadline_and_stale_decision_cannot_authorize() -> Result<()> {
    for scenario in ["reject", "approved_then_expired", "late", "revoked"] {
        let (owner, mut flow, ctx) = setup();
        flow.optional.clear();
        let mut db = Store::memory()?;
        let id = review(&mut db, &owner, &flow, &ctx, NEEDS)?;
        let q = question(&db, &owner, id)?;
        let state = match scenario {
            "reject" => {
                db.decide(&owner, id, q, Decision::Reject, 5)?;
                State::Declined
            }
            "approved_then_expired" => {
                db.decide(&owner, id, q, Decision::Provide("ok"), 5)?;
                db.tick(&owner, id, 120004)?;
                State::Expired
            }
            "late" => {
                assert!(matches!(
                    db.decide(&owner, id, q, Decision::Provide("ok"), 120004),
                    Err(Error::Stale)
                ));
                State::Expired
            }
            _ => {
                db.revoke_turn(&owner, 6)?;
                State::Cancelled
            }
        };
        assert!(matches!(
            db.decide(&owner, id, q, Decision::Provide("late"), 120005),
            Err(Error::Stale)
        ));
        assert!(db.claim(&owner, id, &ctx, 120006)?.is_empty());
        assert_eq!(db.snapshot(&owner, id)?.tasks[2].state, state);
        assert_eq!(db.available()?.total, 2);
    }
    Ok(())
}

#[test]
fn bounded_repetition_terminates_without_publishing_an_unfinished_draft() -> Result<()> {
    let (owner, mut flow, ctx) = setup();
    flow.optional.clear();
    flow.rules.get_mut("fix-plan").unwrap().gate = None;
    flow.bundle.workflow.finish.join = Join::AllSuccess;
    let mut db = Store::memory()?;
    let id = review(&mut db, &owner, &flow, &ctx, NEEDS)?;
    for i in 0..3 {
        let jobs = db.claim(&owner, id, &ctx, 10 + i * 2)?;
        assert_eq!(jobs.len(), 1);
        let attempt = jobs[0].ticket;
        db.complete(&owner, attempt, done(CONTINUE), 11 + i * 2)?;
        assert!(matches!(
            db.retry(&owner, attempt, &ctx, 11 + i * 2),
            Err(Error::State)
        ));
    }
    assert!(db.claim(&owner, id, &ctx, 20)?.is_empty());
    let report = db.inbox(&owner, id, 0)?;
    assert_eq!(report[0].outcome, Outcome::Failed);
    assert_eq!(report[0].entries[2].state, State::Exhausted);
    assert!(report[0].entries[2].output.is_none());
    assert_eq!(db.snapshot(&owner, id)?.tasks[2].attempts.len(), 3);
    Ok(())
}

#[test]
fn optional_tasks_cannot_mix_input_versions_or_change_resolved_providers() -> Result<()> {
    let (owner, flow, mut ctx) = setup();
    let mut db = Store::memory()?;
    let id = review(&mut db, &owner, &flow, &ctx, NEEDS)?;
    let original = ctx
        .inputs
        .insert("requirements".into(), "drift".into())
        .unwrap();
    assert!(matches!(
        db.append(&owner, id, "choose", &["follow-up"], &ctx, 6),
        Err(Error::Unauthorized)
    ));
    ctx.inputs.insert("requirements".into(), original);
    let (grant, cap) = ctx.routes.get_mut("test-reviewer").unwrap();
    grant.model = "different-model".into();
    cap.model = grant.model.clone();
    assert!(matches!(
        db.append(&owner, id, "choose", &["follow-up"], &ctx, 7),
        Err(Error::Unauthorized)
    ));
    let snapshot = db.snapshot(&owner, id)?;
    assert!(snapshot.accepting);
    assert_eq!(snapshot.tasks.len(), 4);
    Ok(())
}

#[test]
fn refused_append_still_closes_expired_run_across_clock_rollback() -> Result<()> {
    let (owner, flow, ctx) = setup();
    let mut db = Store::memory()?;
    let id = review(&mut db, &owner, &flow, &ctx, NEEDS)?;
    let q = question(&db, &owner, id)?;
    assert!(matches!(
        db.append(&owner, id, "extra", &["follow-up"], &ctx, 600000),
        Err(Error::State)
    ));
    assert!(matches!(
        db.decide(&owner, id, q, Decision::Provide("expired"), 7),
        Err(Error::Stale)
    ));
    let status = db.snapshot(&owner, id)?;
    assert!(!status.accepting);
    assert_eq!(status.tasks[2].state, State::TimedOut);
    assert_eq!(db.inbox(&owner, id, 0)?.len(), 1);
    Ok(())
}

#[test]
fn revoking_a_source_withdraws_questions_grants_and_future_transfers() -> Result<()> {
    for approved in [false, true] {
        let (owner, flow, mut ctx) = setup();
        let mut db = Store::memory()?;
        let id = review(&mut db, &owner, &flow, &ctx, NEEDS)?;
        let q = question(&db, &owner, id)?;
        if approved {
            db.decide(&owner, id, q, Decision::Provide("ok"), 5)?;
            ctx.answers.insert(q, "ok".into());
        }
        db.stop(&owner, id, Some("check-req"), StopReason::Revoked, 6)?;
        assert!(matches!(
            db.decide(&owner, id, q, Decision::Provide("ok"), 7),
            Err(Error::Stale)
        ));
        assert!(matches!(
            db.append(&owner, id, "late", &["follow-up"], &ctx, 8),
            Err(Error::Unauthorized)
        ));
        assert!(db.claim(&owner, id, &ctx, 9)?.is_empty());
        db.seal(&owner, id, 10)?;
        let history = db.snapshot(&owner, id)?;
        assert_eq!(history.tasks[0].current().unwrap().state, State::Succeeded);
        assert_eq!(history.tasks[2].state, State::Cancelled);
        assert!(history.tasks[2].question.is_none());
        let messages = db.inbox(&owner, id, 0)?;
        assert_eq!(messages[0].outcome, Outcome::Partial);
        assert!(messages[0].entries[0].output.is_none());
        assert_eq!(messages[0].entries[1].output.as_deref(), Some(COVERAGE));
    }
    Ok(())
}

#[test]
fn revocation_stops_active_descendants_and_redacts_old_deliveries() -> Result<()> {
    for delivered in [false, true] {
        let (owner, mut flow, ctx) = setup();
        flow.optional[0].after = vec!["summary".into()];
        let mut db = Store::memory()?;
        let id = review(&mut db, &owner, &flow, &ctx, r#"{"needs-fix":false}"#)?;
        db.append(&owner, id, "extend", &["follow-up"], &ctx, 5)?;
        let summary = db.claim(&owner, id, &ctx, 6)?[0].ticket;
        db.complete(&owner, summary, done("derived"), 7)?;
        let extra = db.claim(&owner, id, &ctx, 8)?[0].ticket;
        if delivered {
            db.complete(&owner, extra, done("more"), 9)?;
            assert!(db.inbox(&owner, id, 0)?[0].entries[4].output.is_some());
        }
        db.stop(&owner, id, Some("check-req"), StopReason::Revoked, 10)?;
        if !delivered {
            assert_eq!(db.available()?.total, 1);
            assert_eq!(db.snapshot(&owner, id)?.tasks[4].state, State::Stopping);
            db.complete(&owner, extra, done("late"), 11)?;
        }
        assert_eq!(db.available()?.total, 2);
        let messages = db.inbox(&owner, id, 0)?;
        assert_eq!(messages.len(), 1);
        let entries = &messages[0].entries;
        for n in [0, 3, 4] {
            assert!(entries[n].output.is_none());
        }
        assert_eq!(entries[1].output.as_deref(), Some(COVERAGE));
    }
    Ok(())
}

#[test]
fn declining_round_two_does_not_assign_the_decline_to_the_first_attempt() -> Result<()> {
    let (owner, mut flow, mut ctx) = setup();
    flow.optional.clear();
    let mut db = Store::memory()?;
    let id = review(&mut db, &owner, &flow, &ctx, NEEDS)?;
    let first = question(&db, &owner, id)?;
    db.decide(&owner, id, first, Decision::Provide("ok"), 5)?;
    ctx.answers.insert(first, "ok".into());
    let ticket = db.claim(&owner, id, &ctx, 6)?[0].ticket;
    db.complete(&owner, ticket, done(CONTINUE), 7)?;
    let next = question(&db, &owner, id)?;
    db.decide(&owner, id, next, Decision::Reject, 8)?;
    let entry = &db.inbox(&owner, id, 0)?[0].entries[2];
    assert_eq!(entry.state, State::Declined);
    assert!(entry.attempt.is_none());
    assert!(entry.output.is_none());
    Ok(())
}
