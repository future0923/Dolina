mod common;

use agent_orchestration::*;
use std::{sync::Barrier, thread};
use uuid::Uuid;

fn contest() -> (Owner, Bundle, Context) {
    let (owner, mut plan, mut ctx) = common::setup();
    plan.workflow.inputs = vec!["requirements".into(), "baseline".into()];
    ctx.inputs.insert("baseline".into(), "snapshot-1".into());
    for task in &mut plan.workflow.tasks {
        task.instructions = "Propose a refund retry policy for this baseline.".into();
        task.input = plan.workflow.inputs.clone();
        ctx.routes
            .get_mut(&task.agent)
            .unwrap()
            .0
            .inputs
            .insert("baseline".into());
    }
    (owner, plan, ctx)
}

fn answers(db: &mut Store, owner: &Owner, plan: &Bundle, ctx: &Context) -> Result<Uuid> {
    let id = db.start(owner, "contest", plan, ctx, 1)?;
    let jobs = db.claim(owner, id, ctx, 2)?;
    assert_eq!(jobs.len(), 2);
    for job in jobs.into_iter().rev() {
        db.complete(owner, job.ticket, Completion::Success(job.request.agent), 3)?;
    }
    Ok(id)
}

#[test]
fn definition_order_and_one_explicit_decision_survive_reopen() -> Result<()> {
    let (owner, plan, ctx) = contest();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("review.sqlite");
    let mut db = Store::open(&path)?;
    let id = answers(&mut db, &owner, &plan, &ctx)?;
    let view = db.compare(&owner, id, &ctx)?;
    assert_eq!(view.version, 1);
    assert_eq!(view.chosen, None);
    assert_eq!(view.candidates[0].output, "req-reviewer");
    assert_eq!(view.candidates[1].engine, Engine::Codex);
    let winner = view.candidates[0].ticket;
    assert!(db.choose(&owner, &view, winner, &ctx)?);
    drop(db);

    let mut db = Store::open(path)?;
    assert_eq!(db.compare(&owner, id, &ctx)?.chosen, Some(winner));
    assert!(!db.choose(&owner, &view, winner, &ctx)?);
    assert!(matches!(
        db.choose(&owner, &view, view.candidates[1].ticket, &ctx),
        Err(Error::Conflict)
    ));
    assert_eq!(db.inbox(&owner, id, 0)?.len(), 1);
    Ok(())
}

#[test]
fn concurrent_windows_cannot_choose_two_winners() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("review.sqlite");
    let (owner, plan, ctx) = contest();
    let mut a = Store::open(&path)?;
    let mut b = Store::open(&path)?;
    let id = answers(&mut a, &owner, &plan, &ctx)?;
    let view = a.compare(&owner, id, &ctx)?;
    let start = Barrier::new(2);
    let choose = |db: &mut Store, ticket| {
        start.wait();
        db.choose(&owner, &view, ticket, &ctx)
    };
    let (left, right) = thread::scope(|s| {
        let left = s.spawn(|| choose(&mut a, view.candidates[0].ticket));
        let right = choose(&mut b, view.candidates[1].ticket);
        (left.join().unwrap(), right)
    });
    assert!(matches!(
        (left, right),
        (Ok(true), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(true))
    ));
    assert_eq!(
        a.compare(&owner, id, &ctx)?.chosen,
        b.compare(&owner, id, &ctx)?.chosen
    );
    Ok(())
}

#[test]
fn compare_and_choose_recheck_owner_baseline_input_and_grants() -> Result<()> {
    let (owner, plan, ctx) = contest();
    let mut db = Store::memory()?;
    let id = answers(&mut db, &owner, &plan, &ctx)?;
    let view = db.compare(&owner, id, &ctx)?;
    let ticket = view.candidates[0].ticket;
    let mut deny = |who: &Owner, material: &Context| {
        assert!(db.compare(who, id, material).is_err());
        assert!(db.choose(who, &view, ticket, material).is_err());
    };
    deny(
        &Owner {
            turn: "other".into(),
            ..owner.clone()
        },
        &ctx,
    );
    for key in ["baseline", "requirements"] {
        let (_, _, mut changed) = contest();
        changed.inputs.insert(key.into(), "different".into());
        deny(&owner, &changed);
    }
    let (_, _, mut missing) = contest();
    missing.routes.remove("test-reviewer");
    deny(&owner, &missing);
    let other = db.start(&owner, "other", &plan, &ctx, 4)?;
    let foreign = db.claim(&owner, other, &ctx, 5)?[0].ticket;
    assert!(db.choose(&owner, &view, foreign, &ctx).is_err());
    let mut tampered = view.clone();
    tampered.candidates[1].output.clear();
    assert!(db.choose(&owner, &tampered, ticket, &ctx).is_err());
    assert!(db.compare(&owner, id, &ctx)?.chosen.is_none());
    Ok(())
}

#[test]
fn revocation_withdraws_comparison_even_after_a_choice() -> Result<()> {
    let (owner, plan, ctx) = contest();
    for whole_turn in [false, true] {
        let mut db = Store::memory()?;
        let id = answers(&mut db, &owner, &plan, &ctx)?;
        let view = db.compare(&owner, id, &ctx)?;
        let ticket = view.candidates[0].ticket;
        db.choose(&owner, &view, ticket, &ctx)?;
        if whole_turn {
            db.revoke_turn(&owner, 4)?;
        } else {
            db.stop(&owner, id, Some("check-tests"), StopReason::Revoked, 4)?;
        }
        assert!(matches!(
            db.compare(&owner, id, &ctx),
            Err(Error::Unauthorized)
        ));
        assert!(matches!(
            db.choose(&owner, &view, ticket, &ctx),
            Err(Error::Unauthorized)
        ));
    }
    Ok(())
}

#[test]
fn retry_invalidates_old_report_immediately_and_never_migrates_a_decision() -> Result<()> {
    let (owner, mut plan, ctx) = contest();
    let mut third = plan.workflow.tasks[0].clone();
    third.id = "third".into();
    plan.team.max_tasks = 3;
    plan.workflow.finish.after.push(third.id.clone());
    plan.workflow.tasks.push(third);
    for already_chosen in [false, true] {
        let mut db = Store::memory()?;
        let id = answers(&mut db, &owner, &plan, &ctx)?;
        assert!(db.compare(&owner, id, &ctx).is_err());
        let failed = db.claim(&owner, id, &ctx, 4)?[0].ticket;
        db.complete(&owner, failed, Completion::Interrupted, 5)?;
        let old = db.compare(&owner, id, &ctx)?;
        assert_eq!(old.candidates.len(), 2);
        assert!(db.choose(&owner, &old, failed, &ctx).is_err());
        let first = old.candidates[0].ticket;
        if already_chosen {
            db.choose(&owner, &old, first, &ctx)?;
        }
        db.retry(&owner, failed, &ctx, 6)?;
        assert!(db.choose(&owner, &old, first, &ctx).is_err());
        let replacement = db.claim(&owner, id, &ctx, 7)?[0].ticket;
        db.complete(
            &owner,
            replacement,
            Completion::Success("recovered".into()),
            8,
        )?;
        assert!(matches!(
            db.choose(&owner, &old, first, &ctx),
            Err(Error::Stale)
        ));
        if already_chosen {
            assert!(matches!(db.compare(&owner, id, &ctx), Err(Error::Stale)));
        } else {
            let fresh = db.compare(&owner, id, &ctx)?;
            assert_eq!(fresh.version, 2);
            assert_eq!(fresh.candidates[2].ticket, replacement);
            assert!(db.choose(&owner, &fresh, failed, &ctx).is_err());
            assert!(db.choose(&owner, &fresh, replacement, &ctx)?);
        }
    }
    Ok(())
}

#[test]
fn unrelated_tasks_or_a_single_success_are_ineligible() -> Result<()> {
    let (owner, plan, ctx) = contest();
    let mut mixed_questions = plan.clone();
    mixed_questions.workflow.tasks[1]
        .instructions
        .push_str(" Different question.");
    let mut mixed_inputs = plan.clone();
    mixed_inputs.workflow.tasks[1].input.remove(0);
    let mut no_baseline = plan.clone();
    for task in &mut no_baseline.workflow.tasks {
        task.input.retain(|key| key != "baseline");
    }
    for other in [mixed_questions, mixed_inputs, no_baseline] {
        let mut db = Store::memory()?;
        let id = answers(&mut db, &owner, &other, &ctx)?;
        assert!(matches!(
            db.compare(&owner, id, &ctx),
            Err(Error::Invalid(_))
        ));
    }
    let mut db = Store::memory()?;
    let id = db.start(&owner, "insufficient", &plan, &ctx, 1)?;
    let jobs = db.claim(&owner, id, &ctx, 2)?;
    db.complete(
        &owner,
        jobs[0].ticket,
        Completion::Success("only".into()),
        3,
    )?;
    db.complete(&owner, jobs[1].ticket, Completion::Interrupted, 3)?;
    assert!(matches!(db.compare(&owner, id, &ctx), Err(Error::State)));
    Ok(())
}

#[test]
fn choice_precedes_ack_and_only_the_winner_can_cross_an_engine_boundary() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("contest.sqlite");
    let (owner, plan, mut ctx) = contest();
    let mut db = Store::open(&path)?;
    let run = db.start_comparison(&owner, "questions", &plan, &ctx, 1)?;
    assert!(matches!(
        db.start(&owner, "questions", &plan, &ctx, 1),
        Err(Error::Conflict)
    ));
    let jobs = db.claim(&owner, run, &ctx, 2)?;
    for job in jobs.iter().rev() {
        let output = serde_json::json!({"summary":job.request.agent,"memo":"not authorized"});
        db.complete(
            &owner,
            job.ticket,
            Completion::Success(output.to_string()),
            3,
        )?;
    }
    let mut db = Store::open(&path)?;
    assert_eq!(
        db.attention(&owner, 4)?,
        [Attention::Choose { run, version: 1 }]
    );
    assert!(db.inbox(&owner, run, 0)?.is_empty());
    assert!(db.acknowledge(&owner, run, 1).is_err());
    let options = db.compare(&owner, run, &ctx)?;
    let plans: Vec<_> = options
        .candidates
        .iter()
        .map(|c| {
            let transfer = Transfer {
                source: c.task.clone(),
                field: "summary".into(),
                task: "next".into(),
                input: "decision".into(),
            };
            ctx.transfers.insert(transfer.clone());
            HandoffPlan {
                run,
                version: 1,
                target: "next".into(),
                goal: "review".into(),
                question: "what changed?".into(),
                constraints: vec!["read only".into()],
                budget_bytes: 256,
                fields: vec![HandoffField {
                    transfer,
                    attempt: c.ticket.attempt(),
                    required: true,
                }],
            }
        })
        .collect();
    assert!(db.handoff(&owner, &plans[0], &ctx).is_err());
    let winner = options.candidates[0].ticket;
    db.choose(&owner, &options, winner, &ctx)?;
    drop(db);
    let mut db = Store::open(&path)?;
    assert_eq!(
        db.attention(&owner, 5)?,
        [Attention::Delivery { run, version: 1 }]
    );
    let report = &db.inbox(&owner, run, 0)?[0];
    assert!(report.entries[0].output.is_some());
    assert!(report.entries[1].output.is_none());
    assert!(db.handoff(&owner, &plans[1], &ctx).is_err());
    let approved = db.handoff(&owner, &plans[0], &ctx)?;
    let inputs = db.handoff_inputs(&owner, "next", &approved, &ctx)?;
    assert_eq!(inputs["decision"], "req-reviewer");
    assert!(!inputs.contains_key("memo"));
    db.stop(&owner, run, Some("check-req"), StopReason::Revoked, 6)?;
    assert!(db.handoff_inputs(&owner, "next", &approved, &ctx).is_err());
    assert!(
        db.inbox(&owner, run, 0)?[0]
            .entries
            .iter()
            .all(|t| t.output.is_none())
    );
    Ok(())
}

#[test]
fn stopping_before_the_choice_keeps_all_candidate_text_private() -> Result<()> {
    let (owner, plan, ctx) = contest();
    let mut db = Store::memory()?;
    let id = db.start_comparison(&owner, "compare", &plan, &ctx, 1)?;
    for job in db.claim(&owner, id, &ctx, 2)? {
        db.complete(&owner, job.ticket, Completion::Success("example".into()), 3)?;
    }
    let options = db.compare(&owner, id, &ctx)?;
    db.stop(&owner, id, None, StopReason::User, 4)?;
    assert!(
        db.choose(&owner, &options, options.candidates[0].ticket, &ctx)
            .is_err()
    );
    assert!(
        db.inbox(&owner, id, 0)?[0]
            .entries
            .iter()
            .all(|t| t.output.is_none())
    );
    Ok(())
}
