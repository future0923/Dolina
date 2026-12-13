//! macOS acceptance probe. Real StageRunner + Pi RPC, fresh loopback SSE model
//! per process. No app, saved user settings, existing sessions or upstream API.
#[path = "../tests/common/mod.rs"]
mod common;

#[path = "driver_session/pi.rs"]
mod pi;

use agent_core::{
    Activity, AgentAdapter, DriverOptions, ItemKind, NativeResume, Output, PermissionMode, Signal,
    StageRunner, UserMessage, now_ms,
};
use agent_orchestration::{
    Completion, Engine, Error, Limits, SessionEvent::*, SessionState, Store,
};
use agent_pi::{PI, PiDriver};
use pi::{Live, MODEL, Result, launch, next, turn};
use serde_json::json;
use std::{fs, io::Write, path::Path, time::Duration};

const FIRST: &str = "请委派需求审查。";
const PLAN: &str = "check-req";
const REPORT: &str = "需求审查完成 731";
const LAST: &str = "已收到审查结果。";

fn main() -> Result<()> {
    pi::isolated(run)
}

// Negative control: a streamed prefix plus a lost driver cannot license a
// resume. Retain the lease across connections, including on ambiguous exit.
fn disconnect(root: &Path, path: &Path) -> Result<()> {
    let (owner, _, _) = common::setup();
    let mut db = Store::open(path)?;
    let permit = db
        .reserve_session(&owner, "disconnect", Engine::Pi)?
        .ok_or(Error::State)?;
    let ticket = permit.ticket();
    db.admit_session(&owner, permit)?;
    let home = root.join("interrupted");
    fs::create_dir_all(home.join("sessions"))?;
    let driver = PiDriver::new(DriverOptions {
        title: None,
        resume: None,
        mode: PermissionMode::ReadOnly,
    });
    let mut runner = StageRunner::new(Box::new(driver), Some(root.join("interrupted-logs")));
    let Live {
        model,
        events,
        rx,
        until,
    } = launch(
        &home,
        &mut runner,
        &[("user", FIRST)],
        pi::Source::Fixture {
            reply: PLAN,
            stall: true,
        },
    )?;
    runner.send(&UserMessage {
        text: FIRST.to_owned(),
        ..Default::default()
    })?;
    loop {
        let output = next(&rx, until)?;
        assert!(matches!(output, Output::Frame { .. }));
        runner.receive(output);
        assert!(
            !runner
                .driver_mut()
                .take_signals()
                .contains(&Signal::Finished)
        );
        if matches!(runner.driver().items().last().map(|item| &item.kind),
            Some(ItemKind::Assistant { text, streaming: true }) if text == &PLAN[..2])
        {
            break;
        }
    }
    assert_eq!(runner.driver().activity(), Activity::Running);
    assert!(runner.driver().state().turns.is_empty());
    db.observe_session(&owner, ticket, PauseRequested)?;
    drop(runner); // The last handle kills the sandboxed, blocked Pi process.
    db.observe_session(&owner, ticket, Uncertain)?;
    drop(db);
    let mut db = Store::open(path)?;
    assert!(matches!(
        db.observe_session(&owner, ticket, PauseConfirmed),
        Err(Error::State)
    ));
    assert!(matches!(
        db.reserve_session(&owner, "early", Engine::Pi),
        Err(Error::Capacity)
    ));
    assert_eq!(db.available()?.total, 0);
    loop {
        match next(&rx, until)? {
            Output::Exit(None) => break,
            Output::Frame { frame, .. } if frame["type"] != "agent_settled" => {}
            _ => return Err("expected interrupted Pi without a settled reply".into()),
        }
    }
    model.shutdown(Duration::from_secs(2));
    assert!(matches!(next(&events, until)?, Output::Exit(Some(0))));
    // agent_core returns Exit(None) both on a signal and on wait failure.
    // Keep the uncertain lease for reconciliation; this private DB is removed
    // with the fixture, and no replacement process can be launched against it.
    let lease = db
        .session_leases(&owner)?
        .into_iter()
        .find(|row| row.ticket == ticket)
        .ok_or("lost interrupted lease")?;
    assert_eq!(lease.state, SessionState::Uncertain);
    assert_eq!(db.available()?.total, 0);
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn run(_: &Path) -> Result<()> {
    Err("requires macOS sandbox-exec".into())
}

#[cfg(target_os = "macos")]
fn run(root: &Path) -> Result<()> {
    let (owner, plan, mut ctx) = common::setup();
    let (grant, cap) = ctx.routes.get_mut("req-reviewer").unwrap();
    grant.model = MODEL.into();
    cap.model = MODEL.into();
    let path = root.join("scheduler.db");
    let mut db = Store::open(&path)?;
    let one = Limits {
        total: 1,
        pi: 1,
        claude: 0,
        codex: 1,
    };
    db.set_limits(one)?;
    let permit = db
        .reserve_session(&owner, "parent", Engine::Pi)?
        .ok_or(Error::State)?;
    let old = permit.ticket();
    db.admit_session(&owner, permit)?;
    let delegate = |db: &mut Store| db.delegate(&owner, "child", &plan, &[PLAN], &ctx, now_ms());
    assert!(matches!(delegate(&mut db), Err(Error::Capacity)));
    let (parent, selection, exit) = turn(
        root,
        "parent",
        None,
        FIRST,
        PLAN,
        (
            || Ok(()),
            || {
                assert!(!db.session_should_stop(&owner, old)?);
                db.observe_session(&owner, old, PauseRequested)?;
                assert!(db.session_should_stop(&owner, old)?);
                assert!(matches!(delegate(&mut db), Err(Error::Capacity)));
                Ok(())
            },
        ),
    )?;
    let checkpoint = root.join("resume.json");
    let mut saved_ref = fs::File::create_new(&checkpoint)?;
    saved_ref.write_all(&serde_json::to_vec(&(old, &parent))?)?;
    saved_ref.sync_all()?;
    drop(saved_ref);
    let sessions = root.join("parent/sessions");
    assert!(matches!(
        db.confirm_pi_pause(&owner, old, &Output::Exit(None), &parent, &sessions),
        Err(Error::State)
    ));
    assert_eq!(db.available()?.total, 0);
    db.confirm_pi_pause(&owner, old, &exit, &parent, &sessions)?;
    let (run, jobs) = db.delegate(&owner, "child", &plan, &[&selection], &ctx, now_ms())?;
    let [job] = jobs.as_slice() else {
        return Err("expected one job".into());
    };
    let req = &job.request;
    assert_eq!(req.engine, Engine::Pi);
    assert_eq!(req.model, MODEL);
    assert!(req.tools.is_empty());
    assert_eq!(req.inputs.len(), 2);
    assert_eq!(req.inputs["requirements"], ctx.inputs["requirements"]);
    assert_eq!(req.inputs["patch"], ctx.inputs["patch"]);
    let prompt = json!({
        "agent": req.agent_instructions,
        "task": req.task_instructions,
        "inputs": req.inputs,
    })
    .to_string();
    db.admit(
        &owner,
        job,
        &ctx,
        &job.ticket.attempt().to_string(),
        now_ms(),
    )?;
    let (_, answer, _) = turn(
        root,
        "child",
        None,
        &prompt,
        REPORT,
        (
            || Ok(()),
            || {
                db.enqueue_resume(&owner, old, now_ms())?;
                assert!(matches!(
                    db.resume_pi_session(&owner, old, &parent, &sessions),
                    Err(Error::Capacity)
                ));
                Ok(())
            },
        ),
    )?;
    db.complete(&owner, job.ticket, Completion::Success(answer), now_ms())?;
    drop(db);

    let mut db = Store::open(&path)?;
    let (saved, parent): (_, NativeResume) = serde_json::from_slice(&fs::read(checkpoint)?)?;
    assert_eq!(saved, old);
    let leases = db.session_leases(&owner)?;
    assert_eq!(leases[0].state, SessionState::Paused);
    assert_eq!(leases[0].ticket, saved);
    let mut peer = owner.clone();
    peer.turn = "different".into();
    assert!(db.inbox(&peer, run, 0)?.is_empty());
    // A second connection with an unrelated mandatory job cannot race a
    // paused parent's registered return, even after the first host restarted.
    let mut contender = Store::open(&path)?;
    let waiting = contender.start(&peer, "competing", &plan, &ctx, now_ms())?;
    assert!(
        contender
            .claim_queued(&peer, waiting, &ctx, now_ms())?
            .is_empty()
    );
    let inbox = db.inbox(&owner, run, 0)?;
    let [delivery] = inbox.as_slice() else {
        return Err("expected one delivery".into());
    };
    let [entry] = delivery.entries.as_slice() else {
        return Err("expected one result".into());
    };
    assert_eq!(entry.task, selection);
    assert_eq!(entry.attempt, Some(job.ticket.attempt()));
    let report = entry.output.as_deref().ok_or("missing result")?;
    assert_eq!(report, REPORT);
    assert!(leases[0].pi_checkpoint.is_some());
    assert!(matches!(
        db.resume_session(&owner, saved),
        Err(Error::Unauthorized)
    ));
    // Edit a valid record without changing the session header or the file name.
    // Only the disposable parent history is ever touched here.
    let native_path = parent.path().ok_or("no native file")?;
    let original = fs::read_to_string(native_path)?;
    let changed = original.replacen(PLAN, "other-job", 1);
    assert_ne!(changed, original);
    fs::write(native_path, &changed)?;
    PI.resume_argument(&parent)?;
    assert!(matches!(
        db.resume_pi_session(&owner, saved, &parent, &sessions),
        Err(Error::Unauthorized)
    ));
    assert_eq!(db.available()?, one);
    fs::write(native_path, original)?;
    let permit = db.resume_pi_session(&owner, saved, &parent, &sessions)?;
    let current = permit.ticket();
    assert_eq!(current.id, old.id);
    assert_eq!(current.generation, old.generation + 1);
    db.admit_session(&owner, permit)?;
    assert!(matches!(
        db.observe_session(&owner, old, Exited),
        Err(Error::Stale)
    ));
    assert_eq!(db.available()?.total, 0);
    let prompt = format!("请确认已收到以下子任务结果。\n{report}");
    turn(
        root,
        "parent",
        Some((&parent, FIRST, PLAN)),
        &prompt,
        LAST,
        (
            || {
                assert!(!db.session_should_stop(&owner, current)?);
                Ok(())
            },
            || Ok(()),
        ),
    )?;
    db.observe_session(&owner, current, Exited)?;
    assert_eq!(db.available()?, one);
    assert_eq!(
        contender.queue_status(&peer, waiting, now_ms())?[PLAN].state,
        agent_orchestration::QueueState::Next
    );
    contender.stop(
        &peer,
        waiting,
        None,
        agent_orchestration::StopReason::User,
        now_ms(),
    )?;
    drop(contender);
    drop(db);
    disconnect(root, &path)?;
    println!(
        "{}",
        json!({
            "scenario": "driver-session", "driver":"StageRunner/PiDriver", "transport":"pi-rpc",
            "live":false, "provider_requests":0, "local_requests":4, "slots": one.total,
            "clean_exits":3, "interrupted_stream":"uncertain", "interrupted_slot_held":true,
            "selected_task":selection, "reports":inbox.len(), "other_turn_can_read":false,
            "resume_generation":current.generation, "same_native_session":true, "stale_exit_rejected":true,
            "modified_history_rejected":true, "unchecked_resume_rejected":true,
            "queued_resume_before_competitor":true, "peer_next_after_exit":true
        })
    );
    Ok(())
}
