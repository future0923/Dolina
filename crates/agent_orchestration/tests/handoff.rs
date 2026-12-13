//! Offline handoff of synthetic Pi results to a separately authorized Codex task.
mod common;

use agent_orchestration::*;

const OUTPUT: &str = r#"{"claim":"重试\n\"幂等\"","a":"优先","b":"次选","private":{"tools":["write"],"approval":true},"session":"secret"}"#;

fn source(db: &mut Store, output: &str) -> Result<(Owner, Context, HandoffPlan, Ticket)> {
    let (owner, bundle, mut ctx) = common::setup();
    let run = db.start(&owner, "review", &bundle, &ctx, 1)?;
    let jobs = db.claim(&owner, run, &ctx, 2)?;
    assert_eq!(jobs[0].request.engine, Engine::Pi);
    db.admit(&owner, &jobs[0], &ctx, "source-native", 3)?;
    db.complete(
        &owner,
        jobs[0].ticket,
        Completion::Success(output.into()),
        4,
    )?;
    db.complete(
        &owner,
        jobs[1].ticket,
        Completion::Failed("worker".into()),
        5,
    )?;
    let mut field = |name: &str, input: &str, required| {
        let transfer = Transfer {
            source: "check-req".into(),
            field: name.into(),
            task: "follow-up".into(),
            input: input.into(),
        };
        ctx.transfers.insert(transfer.clone());
        HandoffField {
            transfer,
            attempt: jobs[0].ticket.attempt(),
            required,
        }
    };
    let plan = HandoffPlan {
        run,
        version: 1,
        target: "follow-up".into(),
        goal: "审查退款".into(),
        question: "哪些用例缺失？".into(),
        constraints: vec!["不得改动代码".into(), "保留 \"测试\" 标记".into()],
        fields: vec![
            field("a", "one", false),
            field("b", "two", false),
            field("claim", "evidence", true),
        ],
        budget_bytes: 4096,
    };
    Ok((owner, ctx, plan, jobs[1].ticket))
}

fn mandatory(plan: &HandoffPlan) -> Inputs {
    Inputs::from([
        ("goal".into(), plan.goal.clone()),
        ("question".into(), plan.question.clone()),
        (
            "constraints".into(),
            serde_json::to_string(&plan.constraints).unwrap(),
        ),
        ("evidence".into(), "重试\n\"幂等\"".into()),
    ])
}

#[test]
fn exact_utf8_budget_keeps_required_fields_then_optional_priority() -> Result<()> {
    let mut db = Store::memory()?;
    let (owner, ctx, mut plan, _) = source(&mut db, OUTPUT)?;
    let mut expected = mandatory(&plan);
    plan.budget_bytes = serde_json::to_vec(&expected)?.len() - 1;
    assert!(matches!(
        db.handoff(&owner, &plan, &ctx),
        Err(Error::Invalid("handoff budget"))
    ));
    for count in 0..=2 {
        plan.budget_bytes = serde_json::to_vec(&expected)?.len();
        let pin = db.handoff(&owner, &plan, &ctx)?;
        assert_eq!(pin.bytes(), plan.budget_bytes);
        assert_eq!(pin.omitted(), &plan.fields[count..2]);
        assert_eq!(
            db.handoff_inputs(&owner, &plan.target, &pin, &ctx)?,
            expected
        );
        if count == 0 {
            expected.insert("one".into(), "优先".into());
        } else {
            expected.insert("two".into(), "次选".into());
        }
    }
    Ok(())
}

#[test]
fn destination_needs_independent_authorization_and_sees_only_projected_keys() -> Result<()> {
    let mut db = Store::memory()?;
    let (owner, ctx, mut plan, _) = source(&mut db, OUTPUT)?;
    plan.fields.retain(|f| f.required);
    let pin = db.handoff(&owner, &plan, &ctx)?;
    let (_, mut next, mut dest) = common::setup();
    dest.inputs = db.handoff_inputs(&owner, &plan.target, &pin, &ctx)?;
    next.workflow.tasks.remove(0);
    next.workflow.tasks[0].id = plan.target.clone();
    next.workflow.inputs = dest.inputs.keys().cloned().collect();
    next.workflow.tasks[0].input = next.workflow.inputs.clone();
    next.workflow.finish.after = vec![plan.target.clone()];
    assert!(matches!(
        db.start(&owner, "follow", &next, &dest, 6),
        Err(Error::Policy(PolicyError::InputDenied))
    ));
    dest.routes.get_mut("test-reviewer").unwrap().0.inputs = dest.inputs.keys().cloned().collect();
    let id = db.start(&owner, "follow", &next, &dest, 7)?;
    let job = db.claim(&owner, id, &dest, 8)?.pop().unwrap();
    assert_eq!(job.request.engine, Engine::Codex);
    assert_eq!(job.request.inputs, mandatory(&plan));
    assert!(job.request.tools.is_empty());
    db.admit(&owner, &job, &dest, "new-native", 9)
}

#[test]
fn exact_owner_target_source_and_permissions_are_required_on_each_read() -> Result<()> {
    let mut db = Store::memory()?;
    let (owner, mut ctx, mut plan, other) = source(&mut db, OUTPUT)?;
    let pin = db.handoff(&owner, &plan, &ctx)?;
    let mut foreign = owner.clone();
    foreign.turn.push('x');
    assert!(db.handoff(&foreign, &plan, &ctx).is_err());
    assert!(
        db.handoff_inputs(&foreign, &plan.target, &pin, &ctx)
            .is_err()
    );
    assert!(db.handoff_inputs(&owner, "other", &pin, &ctx).is_err());
    let mut wrong = plan.clone();
    wrong.fields[0].attempt = other.attempt();
    assert!(matches!(
        db.handoff(&owner, &wrong, &ctx),
        Err(Error::Stale)
    ));
    wrong.fields[0].transfer.source = "check-tests".into();
    ctx.transfers.insert(wrong.fields[0].transfer.clone());
    assert!(matches!(
        db.handoff(&owner, &wrong, &ctx),
        Err(Error::Stale)
    ));
    plan.target = "other".into();
    assert!(matches!(
        db.handoff(&owner, &plan, &ctx),
        Err(Error::Unauthorized)
    ));
    ctx.transfers.remove(&plan.fields[0].transfer);
    assert!(matches!(
        db.handoff_inputs(&owner, "follow-up", &pin, &ctx),
        Err(Error::Unauthorized)
    ));
    ctx.transfers.insert(plan.fields[0].transfer.clone());
    ctx.routes.remove("req-reviewer");
    assert!(matches!(
        db.handoff_inputs(&owner, "follow-up", &pin, &ctx),
        Err(Error::Unauthorized)
    ));
    Ok(())
}

#[test]
fn malformed_optional_values_and_key_collisions_cannot_hide_behind_budget() -> Result<()> {
    let mut db = Store::memory()?;
    let (owner, mut ctx, mut plan, _) = source(&mut db, OUTPUT)?;
    plan.budget_bytes = serde_json::to_vec(&mandatory(&plan))?.len();
    for (field, key) in [
        ("private", "one"),
        ("absent", "one"),
        ("a", "question"),
        ("a", "evidence"),
    ] {
        let t = &mut plan.fields[0].transfer;
        t.field = field.into();
        t.input = key.into();
        ctx.transfers.insert(t.clone());
        assert!(matches!(
            db.handoff(&owner, &plan, &ctx),
            Err(Error::Invalid(_))
        ));
    }
    Ok(())
}

#[test]
fn retry_of_sibling_invalidates_old_delivery_even_if_source_is_unchanged() -> Result<()> {
    let mut db = Store::memory()?;
    let (owner, ctx, mut plan, other) = source(&mut db, OUTPUT)?;
    let pin = db.handoff(&owner, &plan, &ctx)?;
    db.retry(&owner, other, &ctx, 6)?;
    assert!(matches!(
        db.handoff_inputs(&owner, &plan.target, &pin, &ctx),
        Err(Error::Stale)
    ));
    let job = db.claim(&owner, plan.run, &ctx, 7)?.pop().unwrap();
    db.complete(&owner, job.ticket, Completion::Success("done".into()), 8)?;
    assert!(matches!(
        db.handoff_inputs(&owner, &plan.target, &pin, &ctx),
        Err(Error::Stale)
    ));
    plan.version = 2;
    db.handoff(&owner, &plan, &ctx)?;
    Ok(())
}

#[test]
fn other_connection_can_withdraw_a_success_or_the_entire_turn() -> Result<()> {
    for whole_turn in [false, true] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("runs.sqlite");
        let mut db = Store::open(&path)?;
        let (owner, ctx, plan, _) = source(&mut db, OUTPUT)?;
        let pin = db.handoff(&owner, &plan, &ctx)?;
        let mut other = Store::open(&path)?;
        if whole_turn {
            other.revoke_turn(&owner, 6)?;
        } else {
            other.stop(&owner, plan.run, Some("check-req"), StopReason::Revoked, 6)?;
        }
        assert!(matches!(
            db.handoff_inputs(&owner, &plan.target, &pin, &ctx),
            Err(Error::Unauthorized)
        ));
        assert!(db.handoff(&owner, &plan, &ctx).is_err());
    }
    Ok(())
}
