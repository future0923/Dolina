//! No external provider. The refusal case drives a real, disposable local
//! process and uses a second SQLite connection to stop a two-member group.
mod common;

use agent_orchestration::{StopObservation::*, *};
use std::{sync::Barrier, thread};

#[test]
fn group_stop_holds_unsent_and_bound_tickets_until_separate_proofs() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let peer = Owner {
        turn: "unrelated".into(),
        ..owner.clone()
    };
    let mut db = Store::memory()?;
    let id = db.start(&owner, "group", &plan, &ctx, 1)?;
    let jobs = db.claim(&owner, id, &ctx, 2)?;
    let (bound, unsent) = (jobs[0].ticket, jobs[1].ticket);
    let key = "private-connection";
    db.admit(&owner, &jobs[0], &ctx, key, 3)?;
    assert!(db.group_stop_status(&owner, id)?.is_none());
    assert!(matches!(
        db.observe_group_stop(&owner, bound, key, ExitConfirmed, 4),
        Err(Error::State)
    ));
    assert!(matches!(
        db.stop_group(&owner, id, StopReason::Timeout, 4),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        db.stop_group(&peer, id, StopReason::User, 4),
        Err(Error::NotFound)
    ));
    assert!(matches!(
        db.group_stop_status(&peer, id),
        Err(Error::NotFound)
    ));

    let stop = db.stop_group(&owner, id, StopReason::User, 5)?;
    assert_eq!(stop.pending.len(), 2);
    assert_eq!(
        stop.pending[0],
        StopTarget {
            task: "check-req".into(),
            engine: Engine::Pi,
            ticket: bound,
            state: State::Stopping,
            bound: true
        }
    );
    assert_eq!(stop.pending[1].ticket, unsent);
    assert!(!stop.pending[1].bound);
    assert!(!format!("{stop:?}").contains(key));
    assert_eq!(db.stop_group(&owner, id, StopReason::User, 6)?, stop);
    assert!(matches!(
        db.observe_group_stop(&peer, bound, key, ExitConfirmed, 7),
        Err(Error::NotFound)
    ));
    assert!(matches!(
        db.observe_group_stop(&owner, bound, "wrong", ExitConfirmed, 7),
        Err(Error::Unauthorized)
    ));
    assert!(matches!(
        db.observe_group_stop(&owner, unsent, key, ExitConfirmed, 7),
        Err(Error::Unauthorized)
    ));
    assert!(db.discard_unsent(&owner, bound, 8).is_err());
    assert!(db.admit(&owner, &jobs[1], &ctx, "late", 9).is_err());
    assert_eq!(db.available()?.total, 0);
    db.discard_unsent(&owner, unsent, 10)?;
    assert_eq!(db.available()?.total, 1);
    let waiting = db.observe_group_stop(&owner, bound, key, Unconfirmed, 11)?;
    assert_eq!(waiting.pending.len(), 1);
    assert_eq!(waiting.pending[0].state, State::Uncertain);
    assert!(!waiting.is_drained());
    db.tick(&owner, id, 700_000)?;
    assert_eq!(db.group_stop_status(&owner, id)?, Some(waiting));
    assert_eq!(db.snapshot(&owner, id)?.outcome, None);
    assert!(
        db.observe_group_stop(&owner, bound, key, ExitConfirmed, 700_001)?
            .is_drained()
    );
    assert_eq!(db.available()?, Limits::default());
    assert_eq!(db.snapshot(&owner, id)?.outcome, Some(Outcome::Cancelled));
    assert!(db.inbox(&owner, id, 0)?.is_empty());
    assert!(matches!(
        db.retry(&owner, bound, &ctx, 700_002),
        Err(Error::State)
    ));
    Ok(())
}

#[test]
fn stop_cancels_approval_and_queued_work_without_touching_another_group() -> Result<()> {
    let (owner, plan, mut ctx) = common::setup();
    let mut db = Store::memory()?;
    db.set_pool_limit("device", 1)?;
    ctx.pools
        .insert("check-tests".into(), ["device".into()].into());
    let flow = Flow {
        bundle: plan.clone(),
        rules: [(
            "check-req".into(),
            Rule {
                gate: Some(Gate {
                    prompt: "continue?".into(),
                    input: None,
                    timeout_seconds: 60,
                }),
                ..Rule::default()
            },
        )]
        .into(),
        optional: vec![],
    };
    let a = db.start_flow(&owner, "a", &flow, &ctx, 1)?;
    let b = db.start(&owner, "b", &plan, &ctx, 2)?;
    let question = db.snapshot(&owner, a)?.tasks[0]
        .question
        .as_ref()
        .unwrap()
        .id;
    db.enqueue(&owner, a, &ctx, 3)?;
    assert_eq!(db.queue_status(&owner, a, 4)?.len(), 1);
    assert_eq!(db.waiting_resources(&owner, b, 4)?, ctx.pools);
    let stop = db.stop_group(&owner, a, StopReason::User, 5)?;
    assert!(stop.is_drained());
    assert!(db.queue_status(&owner, a, 6)?.is_empty());
    assert!(db.waiting_resources(&owner, b, 6)?.is_empty());
    assert!(
        db.decide(&owner, a, question, Decision::Approve, 7)
            .is_err()
    );
    assert!(db.claim_queued(&owner, a, &ctx, 8)?.is_empty());
    assert!(
        db.snapshot(&owner, a)?
            .tasks
            .iter()
            .all(|t| t.state == State::Cancelled && t.question.is_none() && t.attempts.is_empty())
    );
    assert_eq!(db.claim(&owner, b, &ctx, 9)?.len(), 2);
    Ok(())
}

#[test]
fn revoked_group_stays_revoked_and_late_success_is_never_published() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let mut db = Store::memory()?;
    let id = db.start(&owner, "review", &plan, &ctx, 1)?;
    let jobs = db.claim(&owner, id, &ctx, 2)?;
    db.admit(&owner, &jobs[0], &ctx, "first", 3)?;
    db.admit(&owner, &jobs[1], &ctx, "second", 3)?;
    db.stop_group(&owner, id, StopReason::User, 4)?;
    let tickets = db.revoke_turn(&owner, 5)?;
    assert_eq!(tickets, vec![jobs[0].ticket, jobs[1].ticket]);
    let stop = db.stop_group(&owner, id, StopReason::User, 6)?;
    assert_eq!(stop.reason, StopReason::Revoked);
    db.complete(
        &owner,
        tickets[0],
        Completion::Success("too late".into()),
        7,
    )?;
    let stop = db.group_stop_status(&owner, id)?.unwrap();
    assert_eq!(stop.pending.len(), 1);
    assert_eq!(stop.pending[0].ticket, tickets[1]);
    assert!(
        db.observe_group_stop(&owner, tickets[1], "second", ExitConfirmed, 8)?
            .is_drained()
    );
    assert!(db.inbox(&owner, id, 0)?.is_empty());
    assert!(
        db.snapshot(&owner, id)?
            .tasks
            .iter()
            .all(|t| t.state == State::Cancelled && t.current().unwrap().output.is_none())
    );
    Ok(())
}

#[test]
fn competing_exit_notifications_release_exactly_one_slot_after_reopen() -> Result<()> {
    let (owner, plan, ctx) = common::setup();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("group.sqlite");
    let mut db = Store::open(&path)?;
    let id = db.start(&owner, "group", &plan, &ctx, 1)?;
    let jobs = db.claim(&owner, id, &ctx, 2)?;
    let (first, second) = (jobs[0].ticket, jobs[1].ticket);
    db.admit(&owner, &jobs[0], &ctx, "first", 3)?;
    db.admit(&owner, &jobs[1], &ctx, "second", 3)?;
    // Existing single-window API leaves the same durable recovery record.
    db.stop(&owner, id, None, StopReason::User, 4)?;
    drop(db);
    let mut a = Store::open(&path)?;
    let mut b = Store::open(&path)?;
    assert_eq!(a.group_stop_status(&owner, id)?.unwrap().pending.len(), 2);
    let barrier = Barrier::new(2);
    let observe = |db: &mut Store| {
        barrier.wait();
        db.observe_group_stop(&owner, first, "first", ExitConfirmed, 5)
    };
    let outcomes = thread::scope(|scope| {
        let worker = scope.spawn(|| observe(&mut a));
        let other = observe(&mut b);
        [worker.join().unwrap(), other]
    });
    assert_eq!(outcomes.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        outcomes
            .iter()
            .filter(|r| matches!(r, Err(Error::Stale)))
            .count(),
        1
    );
    assert_eq!(a.available()?.total, 1);
    assert_eq!(
        b.group_stop_status(&owner, id)?.unwrap().pending[0].ticket,
        second
    );
    assert!(a.claim(&owner, id, &ctx, 6)?.is_empty());
    assert!(
        b.observe_group_stop(&owner, second, "second", ExitConfirmed, 7)?
            .is_drained()
    );
    Ok(())
}

#[cfg(unix)]
mod subprocess {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        path::Path,
        process::{Child, Command, Stdio},
        sync::mpsc::{self, RecvTimeoutError},
        time::Duration,
    };

    const WAIT: Duration = Duration::from_secs(3);
    const GRACE: Duration = Duration::from_millis(80);

    #[derive(Default)]
    struct Trace {
        key: String,
        refused: bool,
        ack_timed_out: bool,
        interrupts: usize,
        held_after_reap: bool,
        exit: Option<ReapedChild>,
    }

    // A disposable process using only shell built-ins. It deliberately stays
    // alive after a stop request. No user inputs, tools, network or descendants.
    struct LocalWorker<'a> {
        dir: &'a Path,
        silent: bool,
        trace: &'a mut Trace,
        control: &'a mut Store,
        owner: &'a Owner,
        ticket: Ticket,
        caps: Capabilities,
        child: Option<Child>,
        step: usize,
    }

    impl ManagedWorker for LocalWorker<'_> {
        fn capabilities(&self) -> Result<Capabilities> {
            Ok(self.caps.clone())
        }

        fn start(&mut self, key: &str, _: &Request) -> Result<()> {
            self.trace.key = key.to_owned();
            self.child = Some(
                Command::new("/bin/sh")
                    .env_clear()
                    .current_dir(self.dir)
                    .args([
                        "-c",
                        r#"
                    while IFS= read -r command; do
                        if [ "$command" = stop ] && [ "$1" = refuse ]; then
                            printf 'refused\n'
                        fi
                    done
                "#,
                        "fixture",
                        if self.silent { "silent" } else { "refuse" },
                    ])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()?,
            );
            Ok(())
        }

        fn poll(&mut self, _: Duration) -> Result<WorkerEvent> {
            self.step += 1;
            match self.step {
                1 => Ok(WorkerEvent::Pi {
                    prompt: "local".into(),
                }),
                2 => Ok(WorkerEvent::Forward),
                3 => {
                    let stop = self.control.stop_group(
                        self.owner,
                        self.ticket.run(),
                        StopReason::User,
                        5,
                    )?;
                    assert_eq!(stop.pending.len(), 2);
                    assert_eq!(stop.pending[0].ticket, self.ticket);
                    assert_eq!(self.control.available()?.total, 0);
                    Ok(WorkerEvent::Idle)
                }
                _ => Err(Error::State),
            }
        }

        fn permit(&mut self) -> Result<()> {
            Ok(())
        }

        fn interrupt(&mut self) -> Result<()> {
            self.trace.interrupts += 1;
            let child = self.child.as_mut().ok_or(Error::State)?;
            child
                .stdin
                .as_mut()
                .ok_or(Error::State)?
                .write_all(b"stop\n")?;
            let stdout = child.stdout.take().ok_or(Error::State)?;
            let (tx, rx) = mpsc::channel();
            let reader = thread::spawn(move || {
                let answer = BufReader::new(stdout).lines().next();
                let _ = tx.send(answer);
            });
            match rx.recv_timeout(if self.silent { GRACE } else { WAIT }) {
                Ok(Some(Ok(line))) if line == "refused" => self.trace.refused = true,
                Err(RecvTimeoutError::Timeout) => self.trace.ack_timed_out = true,
                _ => return Err(Error::State),
            }
            self.trace.exit = Some(reap_owned_child(child, GRACE, WAIT)?);
            reader.join().unwrap();
            self.trace.held_after_reap = self.control.available()?.total == 0;
            // The supervisor cannot infer remote completion from local exit.
            Err(Error::State)
        }
    }

    impl Drop for LocalWorker<'_> {
        fn drop(&mut self) {
            if let Some(child) = &mut self.child {
                // Never leave a fixture behind, even if a prior assertion fails.
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    #[test]
    fn refused_or_silent_interrupt_reaps_only_the_owned_child_and_preserves_the_hold() -> Result<()>
    {
        for silent in [false, true] {
            let root = tempfile::tempdir()?;
            let path = root.path().join("workers.sqlite");
            let (owner, plan, ctx) = common::setup();
            let mut db = Store::open(&path)?;
            let mut control = Store::open(&path)?;
            let id = db.start(&owner, "group", &plan, &ctx, 1)?;
            let mut jobs = db.claim(&owner, id, &ctx, 2)?;
            let first = jobs.remove(0);
            let ticket = first.ticket;
            let sibling = &jobs[0];
            db.admit(&owner, sibling, &ctx, "bound-sibling", 3)?;
            let mut trace = Trace::default();
            let worker = LocalWorker {
                dir: root.path(),
                silent,
                trace: &mut trace,
                control: &mut control,
                owner: &owner,
                ticket,
                caps: ctx.routes[&first.request.agent].1.clone(),
                child: None,
                step: 0,
            };
            assert!(matches!(
                db.supervise(&owner, first, &ctx, worker, || 4),
                Err(Error::State)
            ));
            assert_eq!(trace.interrupts, 1);
            assert_eq!(trace.refused, !silent);
            assert_eq!(trace.ack_timed_out, silent);
            let receipt = trace.exit.expect("the direct child was reaped");
            assert!(receipt.force_requested && !receipt.status.success());
            assert!(trace.held_after_reap);
            assert_eq!(db.available()?.total, 0);
            drop((control, db));

            let mut db = Store::open(&path)?;
            let stop = db.group_stop_status(&owner, id)?.unwrap();
            assert_eq!(stop.pending[0].state, State::Uncertain);
            assert_eq!(stop.pending[1].state, State::Stopping);
            assert!(db.claim(&owner, id, &ctx, 6)?.is_empty());
            // This fixture is local-only, without a remote turn or child tree.
            let remaining = db.observe_group_stop(&owner, ticket, &trace.key, ExitConfirmed, 7)?;
            assert_eq!(remaining.pending.len(), 1);
            assert_eq!(remaining.pending[0].ticket, sibling.ticket);
            assert_eq!(db.available()?.total, 1);
            db.complete(&owner, sibling.ticket, Completion::Interrupted, 8)?;
            assert!(db.group_stop_status(&owner, id)?.unwrap().is_drained());
            assert_eq!(db.available()?, Limits::default());
            assert!(db.inbox(&owner, id, 0)?.is_empty());
        }
        Ok(())
    }

    #[test]
    fn graceful_and_abnormal_local_exits_are_waited_without_escalation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for code in [0, 17] {
            let mut child = Command::new("/bin/sh")
                .env_clear()
                .current_dir(dir.path())
                .args(["-c", if code == 0 { "exit 0" } else { "exit 17" }])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            let receipt = reap_owned_child(&mut child, WAIT, WAIT)?;
            assert!(!receipt.force_requested);
            assert_eq!(receipt.status.code(), Some(code));
            assert_eq!(child.try_wait()?, Some(receipt.status));
        }
        Ok(())
    }
}
