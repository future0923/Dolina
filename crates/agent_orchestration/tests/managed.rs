//! Bounded, scripted protocol events. No subprocesses, wall-clock sleeps or network calls.
mod common;
use std::{time::Duration, vec::IntoIter};

use agent_orchestration::{WorkerEvent::*, *};
use serde_json::json;

#[derive(Default)]
struct Trace {
    calls: Vec<&'static str>,
    held_until_exit: bool,
}

struct Script<'a> {
    caps: Capabilities,
    events: IntoIter<WorkerEvent>,
    trace: &'a mut Trace,
    stop: Option<(&'a mut Store, &'a Owner, Ticket)>,
    refuse: bool,
}

impl<'a> Script<'a> {
    fn new(ctx: &Context, job: &Dispatch, trace: &'a mut Trace, events: Vec<WorkerEvent>) -> Self {
        Self {
            caps: ctx.routes[&job.request.agent].1.clone(),
            events: events.into_iter(),
            trace,
            stop: None,
            refuse: false,
        }
    }
}

impl ManagedWorker for Script<'_> {
    fn capabilities(&self) -> Result<Capabilities> {
        Ok(self.caps.clone())
    }

    fn start(&mut self, key: &str, request: &Request) -> Result<()> {
        self.trace.calls.push("start");
        assert!(!key.is_empty());
        assert_eq!(request.model, self.caps.model);
        Ok(())
    }

    fn poll(&mut self, _: Duration) -> Result<WorkerEvent> {
        let event = self.events.next().ok_or(Error::State)?;
        if let Some((other, owner, ticket)) = &mut self.stop {
            match event {
                // Simulate another window pressing Stop while the worker is quiet.
                Idle => other.stop(owner, ticket.run(), None, StopReason::User, 5)?,
                Exited => {
                    self.trace.held_until_exit = other.available()?.total == 1
                        && other.snapshot(owner, ticket.run())?.tasks[0].state == State::Stopping;
                }
                _ => {}
            }
        }
        if matches!(event, Exited) {
            self.trace.calls.push("exit");
        }
        Ok(event)
    }

    fn permit(&mut self) -> Result<()> {
        self.trace.calls.push("permit");
        if self.refuse {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }

    fn interrupt(&mut self) -> Result<()> {
        self.trace.calls.push("interrupt");
        Ok(())
    }
}

fn reserve(db: &mut Store) -> Result<(Owner, Context, Dispatch)> {
    let (owner, mut plan, ctx) = common::setup();
    plan.workflow.tasks.truncate(1);
    plan.workflow.finish.after = vec!["check-req".into()];
    let run = db.start(&owner, "managed", &plan, &ctx, 1)?;
    let job = db.claim(&owner, run, &ctx, 2)?.pop().unwrap();
    Ok((owner, ctx, job))
}

fn pi() -> WorkerEvent {
    Pi {
        prompt: "go".into(),
    }
}
fn started() -> WorkerEvent {
    Frame(
        json!({"type":"response","id":"go","command":"prompt","success":true,"data":{"disposition":"started"}}),
    )
}
fn end(model: &str, reason: &str) -> WorkerEvent {
    Frame(
        json!({"type":"agent_end","messages":[{"role":"assistant","model":model,"stopReason":reason,
        "content":[{"type":"text","text":"review"}]}]}),
    )
}
fn settled(aborted: bool) -> WorkerEvent {
    Frame(json!({"type":"agent_settled","aborted":aborted}))
}
fn ack() -> WorkerEvent {
    Frame(json!({"type":"response","id":"stop","command":"abort","success":true}))
}

#[test]
fn both_protocols_deliver_only_their_own_complete_answers() -> Result<()> {
    let mut db = Store::memory()?;
    let (owner, plan, ctx) = common::setup();
    let id = db.start(&owner, "parallel", &plan, &ctx, 1)?;
    let jobs = db.claim(&owner, id, &ctx, 2)?;
    assert_eq!(jobs.len(), 2);
    for job in jobs.into_iter().rev() {
        let events = match job.request.engine {
            Engine::Claude => unreachable!("two-engine fixture"),
            Engine::Pi => vec![
                pi(),
                Forward,
                started(),
                end("loopback", "stop"),
                settled(false),
                Exited,
            ],
            Engine::Codex => vec![
                Codex {
                    thread: "thread".into(),
                    turn: "turn".into(),
                },
                Forward,
                Frame(
                    json!({"method":"item/completed","params":{"threadId":"thread","turnId":"turn",
                    "item":{"id":"msg","type":"agentMessage","text":"tests"}}}),
                ),
                Frame(
                    json!({"method":"turn/completed","params":{"threadId":"thread","turn":{"id":"turn","status":"completed"}}}),
                ),
                Exited,
            ],
        };
        let mut trace = Trace::default();
        let worker = Script::new(&ctx, &job, &mut trace, events);
        db.supervise(&owner, job, &ctx, worker, || 3)?;
        assert_eq!(trace.calls, ["start", "permit", "exit"]);
    }
    let inbox = db.inbox(&owner, id, 0)?;
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].outcome, Outcome::Succeeded);
    assert_eq!(inbox[0].entries[0].output.as_deref(), Some("review"));
    assert_eq!(inbox[0].entries[1].output.as_deref(), Some("tests"));
    assert_eq!(db.available()?, Limits::default());
    Ok(())
}

#[test]
fn revoked_turn_or_capability_drift_never_starts_the_worker() -> Result<()> {
    for revoke in [true, false] {
        let mut db = Store::memory()?;
        let (owner, ctx, job) = reserve(&mut db)?;
        let id = job.ticket.run();
        let mut trace = Trace::default();
        let mut worker = Script::new(&ctx, &job, &mut trace, vec![]);
        if revoke {
            db.revoke_turn(&owner, 3)?;
        } else {
            worker.caps.model = "different".into();
        }
        assert!(matches!(
            db.supervise(&owner, job, &ctx, worker, || 4),
            Err(Error::Unauthorized)
        ));
        assert!(trace.calls.is_empty());
        let snapshot = db.snapshot(&owner, id)?;
        assert!(snapshot.tasks[0].current().unwrap().native.is_none());
        assert_eq!(
            snapshot.tasks[0].state,
            if revoke {
                State::Cancelled
            } else {
                State::Failed
            }
        );
        assert_eq!(db.available()?, Limits::default());
    }
    Ok(())
}

#[test]
fn cross_window_stop_requires_interrupt_registration_ack_terminal_and_exit() -> Result<()> {
    for case in ["ack-first", "ack-last", "no-ack", "no-registration"] {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("jobs.sqlite");
        let mut db = Store::open(&path)?;
        let mut other = Store::open(&path)?;
        let (owner, ctx, job) = reserve(&mut db)?;
        let id = job.ticket.run();
        let mut events = vec![pi(), Forward, started(), Idle];
        if case != "no-registration" {
            events.push(Interrupt(json!("stop")));
        }
        if case == "ack-first" {
            events.push(ack());
        }
        events.extend([end("loopback", "aborted"), settled(true)]);
        if case == "ack-last" {
            events.push(ack());
        }
        events.push(Exited);
        let mut trace = Trace::default();
        let mut worker = Script::new(&ctx, &job, &mut trace, events);
        worker.stop = Some((&mut other, &owner, job.ticket));
        let result = db.supervise(&owner, job, &ctx, worker, || 4);
        let snapshot = other.snapshot(&owner, id)?;
        assert_eq!(&trace.calls[..3], ["start", "permit", "interrupt"]);
        assert!(other.inbox(&owner, id, 0)?.is_empty());
        assert!(snapshot.tasks[0].current().unwrap().output.is_none());
        if case == "no-registration" {
            assert!(matches!(result, Err(Error::State)));
        } else {
            result?;
            assert!(trace.held_until_exit);
        }
        if case.starts_with("ack") {
            assert_eq!(snapshot.tasks[0].state, State::Cancelled);
            assert_eq!(other.available()?, Limits::default());
        } else {
            assert_eq!(snapshot.tasks[0].state, State::Uncertain);
            assert_eq!(other.available()?.total, 1);
        }
    }
    Ok(())
}

#[test]
fn bad_protocol_or_lost_worker_never_publishes_a_result() -> Result<()> {
    for (case, events) in [
        ("repeat", vec![pi(), Forward, Forward]),
        (
            "wrong-model",
            vec![pi(), Forward, started(), end("other", "stop")],
        ),
        ("denied", vec![pi(), Forward]),
        (
            "partial",
            vec![pi(), Forward, started(), end("loopback", "stop"), Exited],
        ),
        (
            "no-forward",
            vec![pi(), started(), end("loopback", "stop"), settled(false)],
        ),
        (
            "no-exit",
            vec![
                pi(),
                Forward,
                started(),
                end("loopback", "stop"),
                settled(false),
            ],
        ),
    ] {
        let mut db = Store::memory()?;
        let (owner, ctx, job) = reserve(&mut db)?;
        let id = job.ticket.run();
        let mut trace = Trace::default();
        let mut worker = Script::new(&ctx, &job, &mut trace, events);
        worker.refuse = case == "denied";
        let result = db.supervise(&owner, job, &ctx, worker, || 3);
        if case == "partial" {
            result?;
        } else {
            assert!(result.is_err(), "{case}");
        }
        assert_eq!(
            trace.calls.iter().filter(|c| **c == "permit").count(),
            usize::from(case != "no-forward")
        );
        assert_eq!(
            db.snapshot(&owner, id)?.tasks[0].state,
            State::Uncertain,
            "{case}"
        );
        assert_eq!(db.available()?.total, 1);
        assert!(db.inbox(&owner, id, 0)?.is_empty());
    }
    Ok(())
}

#[test]
fn correlation_survives_restart_but_does_not_authorize_replay() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("binding.sqlite");
    let mut db = Store::open(&path)?;
    let (owner, ctx, job) = reserve(&mut db)?;
    let ticket = job.ticket;
    let mut trace = Trace::default();
    let worker = Script::new(
        &ctx,
        &job,
        &mut trace,
        vec![pi(), Forward, started(), Exited],
    );
    db.supervise(&owner, job, &ctx, worker, || 3)?;
    drop(db);
    let mut db = Store::open(&path)?;
    let status = db.snapshot(&owner, ticket.run())?;
    let a = status.tasks[0].current().unwrap();
    assert!(a.native.is_some());
    assert!(matches!(&a.binding, Some(NativeTurn::Pi{prompt}) if prompt=="go"));
    assert_eq!(a.state, State::Uncertain);
    assert!(db.claim(&owner, ticket.run(), &ctx, 4)?.is_empty());
    assert!(db.retry(&owner, ticket, &ctx, 4).is_err());
    Ok(())
}
