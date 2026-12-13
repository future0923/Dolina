//! Real protocol transports, synthetic loopback model replies, no credentials.
mod common;
mod support;
use agent_orchestration::*;

#[test]
#[ignore = "requires installed codex, pi and python3, no provider access"]
fn two_cli_workers_to_one_durable_inbox() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("jobs.sqlite");
    let (owner, plan, context) = common::setup();
    let mut db = Store::open(&path)?;
    db.publish(&owner.project, &plan)?;
    let saved = db.bundle(&owner.project, &plan.workflow.id, plan.workflow.revision)?;
    let run = db.start(&owner, "fixture", &saved, &context, 1)?;
    let count = db.run_batch(
        &owner,
        run,
        &context,
        || 2,
        |job| support::run_cli(job.request),
    )?;
    assert_eq!(count, 2);
    drop(db);
    let db = Store::open(&path)?;
    let messages = db.inbox(&owner, run, 0)?;
    assert_eq!(messages.len(), 1);
    let item = &messages[0];
    assert_eq!(item.outcome, Outcome::Succeeded);
    assert_eq!(item.entries[0].output.as_deref(), Some("ONLY_PATCH_37"));
    assert_eq!(item.entries[1].output.as_deref(), Some("ONLY_TESTS_82"));
    Ok(())
}

#[path = "common/flow.rs"]
mod flow_fixture;

#[test]
#[ignore = "requires installed codex, pi and python3, synthetic loopback models"]
fn two_cli_reviews_feed_only_authorized_fields_to_each_new_round() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("flow.sqlite");
    let (owner, flow, mut ctx) = flow_fixture::setup();
    let mut db = Store::open(&path)?;
    db.publish_flow(&owner.project, &flow)?;
    let saved = db.flow(&owner.project, "refund-review-flow", 1)?;
    let run = db.start_flow(&owner, "fixture", &saved, &ctx, 1)?;
    let execute = |job: Dispatch| support::run_cli(job.request);
    assert_eq!(db.run_batch(&owner, run, &ctx, || 2, execute)?, 2);
    db.append(&owner, run, "extra", &["follow-up"], &ctx, 3)?;
    for (now, answer, count) in [(4, "FIRST_54", 2), (6, "SECOND_48", 1)] {
        assert!(db.inbox(&owner, run, 0)?.is_empty());
        let status = db.snapshot(&owner, run)?;
        assert_eq!(status.tasks[2].state, State::Awaiting);
        let q = status.tasks[2].question.as_ref().unwrap().id;
        db.decide(&owner, run, q, Decision::Provide(answer), now)?;
        ctx.answers.clear();
        ctx.answers.insert(q, answer.into());
        drop(db);
        db = Store::open(&path)?;
        assert_eq!(db.run_batch(&owner, run, &ctx, || now + 1, execute)?, count);
    }
    drop(db);
    let messages = Store::open(&path)?.inbox(&owner, run, 0)?;
    assert_eq!(messages.len(), 1);
    let item = &messages[0];
    assert_eq!(item.outcome, Outcome::Succeeded);
    assert_eq!(item.entries.len(), 5);
    let final_plan: serde_json::Value =
        serde_json::from_str(item.entries[2].output.as_deref().unwrap())?;
    assert_eq!(
        final_plan,
        serde_json::json!({"done": true, "plan": "FINAL_39"})
    );
    assert_eq!(item.entries[3].state, State::Omitted);
    assert_eq!(item.entries[4].output.as_deref(), Some("FOLLOW_90"));
    Ok(())
}
