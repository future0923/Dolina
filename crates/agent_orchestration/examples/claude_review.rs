//! Real Claude Code, Codex and Pi CLIs. All endpoints are local scripted services.
//! Interrupt Claude after a text delta, then retry only that task after reopen.
#[path = "managed/adapter.rs"]
mod adapter;

use adapter::Bridge;
use agent_orchestration::*;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
    time::{SystemTime, UNIX_EPOCH},
};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn worker(engine: Engine, interrupt: bool) -> Result<Bridge> {
    match engine {
        Engine::Claude => Ok(Bridge::claude_fixture(interrupt)),
        Engine::Codex | Engine::Pi => Ok(Bridge::new(engine, false, || Ok(false))),
    }
}

// Hold the first HTTP request at each local relay until all three native
// CLIs have reached Forward. Polling remains bounded and cancellable. No
// transaction, permission to send or provider call is held at this barrier.
struct Concurrent<'a> {
    inner: Bridge,
    arrived: &'a AtomicUsize,
    released: &'a AtomicUsize,
    waiting: Option<Instant>,
}

impl ManagedWorker for Concurrent<'_> {
    fn capabilities(&self) -> Result<Capabilities> {
        self.inner.capabilities()
    }
    fn preflight(&self, r: &Request) -> Result<()> {
        self.inner.preflight(r)
    }
    fn enforce_cost_ceiling(&mut self, limit: u64) -> Result<()> {
        self.inner.enforce_cost_ceiling(limit)
    }
    fn start(&mut self, key: &str, r: &Request) -> Result<()> {
        self.inner.start(key, r)
    }
    fn permit(&mut self) -> Result<()> {
        self.inner.permit()?;
        self.released.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
    fn interrupt(&mut self) -> Result<()> {
        self.inner.interrupt()
    }
    fn poll(&mut self, wait: Duration) -> Result<WorkerEvent> {
        if let Some(since) = self.waiting {
            if since.elapsed() > Duration::from_secs(4) {
                return Err(Error::State);
            }
            if self.arrived.load(Ordering::Acquire) == 3 {
                self.waiting = None;
                return Ok(WorkerEvent::Forward);
            }
            thread::sleep(wait.min(Duration::from_millis(10)));
            return Ok(WorkerEvent::Idle);
        }
        match self.inner.poll(wait)? {
            WorkerEvent::Forward => {
                self.arrived.fetch_add(1, Ordering::AcqRel);
                self.waiting = Some(Instant::now());
                Ok(WorkerEvent::Idle)
            }
            event => Ok(event),
        }
    }
}

fn main() -> Result<()> {
    let stop = match std::env::args_os().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [opt] if opt == "--stop-group" => true,
        _ => return Err(Error::Invalid("unsupported local scenario")),
    };
    if !cfg!(target_os = "macos") {
        return Err(Error::Invalid("macOS local fixture only"));
    }
    let root = tempfile::tempdir()?;
    let path = root.path().join("queue.sqlite");
    let owner = Owner {
        project: "synthetic".into(),
        session: "claude-review".into(),
        stage: "acceptance".into(),
        turn: "review".into(),
    };
    let plan = Bundle::parse(include_str!(
        "../../../docs/multi-agent/three-engine-review.json"
    ))?;
    let mut ctx = Context {
        inputs: [
            (
                "requirements".into(),
                "超时最多重试两次，同一笔退款始终复用同一幂等键。".into(),
            ),
            ("history".into(), "Retry with a new key R73".into()),
            (
                "patch".into(),
                "每次超时重试都生成新 UUID 作为幂等键。编号 P-c8d41a03".into(),
            ),
            ("tests".into(), "仅覆盖首次成功。编号 T-7392deaf".into()),
            ("other".into(), "not granted".into()),
        ]
        .into(),
        ..Context::default()
    };
    for (agent, engine, key) in [
        ("key-reviewer", Engine::Claude, "history"),
        ("req-reviewer", Engine::Pi, "patch"),
        ("test-reviewer", Engine::Codex, "tests"),
    ] {
        let caps = worker(engine, false)?.capabilities()?;
        let grant = Grant {
            agent: agent.into(),
            revision: 1,
            engine,
            model: caps.model.clone(),
            access: Access::InputOnly,
            tools: Default::default(),
            scope: None,
            inputs: ["requirements".into(), key.into()].into(),
        };
        ctx.routes.insert(agent.into(), (grant, caps));
    }

    let mut db = Store::open(&path)?;
    let limits = Limits {
        total: 3,
        pi: 1,
        claude: 1,
        codex: 1,
    };
    db.set_limits(limits)?;
    // Synthetic amounts in micro-USD. The three holds exhaust the turn.
    db.set_execution_budget(&owner, 300, 100)?;
    let run = db.start(&owner, "review", &plan, &ctx, now())?;
    let jobs = db.claim_queued(&owner, run, &ctx, now())?;
    assert_eq!(jobs.len(), 3);
    assert!(
        jobs.iter()
            .all(|job| job.cost_ceiling_microusd() == Some(100))
    );
    assert_eq!(db.execution_budget(&owner)?.unwrap().held_microusd, 300);
    assert_eq!(db.available()?.total, 0);
    let arrived = AtomicUsize::new(0);
    let released = AtomicUsize::new(0);
    let first_text = Arc::new(AtomicBool::new(false));
    thread::scope(|scope| -> Result<()> {
        let mut handles = vec![];
        for job in jobs {
            let (path, owner, ctx) = (&path, &owner, &ctx);
            let (arrived, released, seen) = (&arrived, &released, first_text.clone());
            handles.push(scope.spawn(move || {
                let engine = job.request.engine;
                let inner = if stop {
                    Bridge::waiting_fixture(engine, move || {
                        if engine == Engine::Claude {
                            seen.store(true, Ordering::Release);
                        }
                        Ok(false)
                    })
                } else {
                    worker(engine, true)?
                };
                let bridge = Concurrent {
                    inner,
                    arrived,
                    released,
                    waiting: None,
                };
                Store::open(path)?.supervise(owner, job, ctx, bridge, now)
            }));
        }
        if stop {
            let start = Instant::now();
            while !first_text.load(Ordering::Acquire) || released.load(Ordering::Acquire) != 3 {
                if start.elapsed() > Duration::from_secs(10) {
                    return Err(Error::State);
                }
                thread::sleep(Duration::from_millis(5));
            }
            let pending = db.stop_group(&owner, run, StopReason::User, now())?;
            assert_eq!(pending.pending.len(), 3);
            assert!(
                pending
                    .pending
                    .iter()
                    .all(|t| t.bound && t.state == State::Stopping)
            );
        }
        for handle in handles {
            handle.join().map_err(|_| Error::State)??;
        }
        Ok(())
    })?;
    assert_eq!(arrived.load(Ordering::Acquire), 3);
    drop(db);

    let mut db = Store::open(&path)?;
    let partial = db.snapshot(&owner, run)?;
    if stop {
        let status = db.group_stop_status(&owner, run)?.ok_or(Error::State)?;
        assert!(status.is_drained());
        assert_eq!(partial.outcome, Some(Outcome::Cancelled));
        assert!(partial.tasks.iter().all(|t| {
            t.state == State::Cancelled
                && t.current()
                    .is_some_and(|a| a.binding.is_some() && a.output.is_none())
        }));
        assert!(db.inbox(&owner, run, 0)?.is_empty());
        assert!(db.claim_queued(&owner, run, &ctx, now())?.is_empty());
        assert_eq!(db.available()?, limits);
        assert_eq!(db.execution_budget(&owner)?.unwrap().held_microusd, 300);
        for t in &partial.tasks {
            let ticket = t.current().unwrap().ticket;
            assert!(db.retry(&owner, ticket, &ctx, now()).is_err());
            db.settle_charge(&owner, ticket, uuid::Uuid::new_v4(), 0)?;
        }
        assert_eq!(db.execution_budget(&owner)?.unwrap().held_microusd, 0);
        println!(
            "{}",
            json!({"scenario":"three-engine-stop","live":false,"provider_requests":0,
            "local_requests":released.load(Ordering::Acquire),"trigger":"claude_first_text",
            "engines":["pi","codex","claude"],"stopping":3,"cancelled":3,"drained":true,"reopened":true,
            "reports":0,"late_retry_denied":true,"held_before_receipts_microusd":300,
            "final_held_microusd":0})
        );
        return Ok(());
    }
    assert_eq!(partial.outcome, Some(Outcome::Partial));
    let aborted = partial.tasks[0].current().ok_or(Error::State)?;
    assert_eq!(aborted.state, State::Interrupted);
    assert!(aborted.output.is_none());
    assert!(matches!(aborted.binding, Some(NativeTurn::Claude { .. })));
    let peer = partial.tasks[1].current().ok_or(Error::State)?;
    assert!(matches!(peer.binding, Some(NativeTurn::Codex { .. })));
    assert!(
        peer.output
            .as_ref()
            .is_some_and(|t| t.contains("T-7392deaf") && !t.contains("R73"))
    );
    assert_eq!(db.available()?, limits);
    let pi = partial.tasks[2].current().ok_or(Error::State)?;
    assert!(matches!(pi.binding, Some(NativeTurn::Pi { .. })));
    assert!(pi.output.as_ref().is_some_and(|s| s.contains("P-c8d41a03")
        && !s.contains("T-7392deaf")
        && !s.contains("R73")));
    assert!(db.claim(&owner, run, &ctx, now())?.is_empty());
    let first = db.inbox(&owner, run, 0)?;
    assert_eq!(first.len(), 1);
    assert!(first[0].entries[0].output.is_none());

    db.retry(&owner, aborted.ticket, &ctx, now())?;
    assert!(db.claim_queued(&owner, run, &ctx, now())?.is_empty());
    assert_eq!(
        db.queue_status(&owner, run, now())?["check-key"].state,
        QueueState::Budget
    );
    // A local fixture has no upstream charge. Confirm the interrupted
    // attempt only. Both completed peers still await their own receipts.
    assert!(db.settle_charge(&owner, aborted.ticket, uuid::Uuid::new_v4(), 0)?);
    let [job] = db
        .claim_queued(&owner, run, &ctx, now())?
        .try_into()
        .map_err(|_| Error::State)?;
    assert_eq!(job.request.engine, Engine::Claude);
    db.supervise(&owner, job, &ctx, Bridge::claude_fixture(false), now)?;
    drop(db);

    let mut db = Store::open(&path)?;
    let finished = db.snapshot(&owner, run)?;
    assert_eq!(finished.outcome, Some(Outcome::Succeeded));
    let done = finished.tasks[0].current().ok_or(Error::State)?;
    assert_eq!(finished.tasks[0].attempts.len(), 2);
    assert!(
        matches!(done.binding, Some(NativeTurn::Claude { .. })) && done.binding != aborted.binding
    );
    assert!(done.ticket != aborted.ticket && done.native != aborted.native);
    assert!(finished.tasks[1..] == partial.tasks[1..]);
    let reports = db.inbox(&owner, run, first[0].version)?;
    assert_eq!(reports.len(), 1);
    let answer: Value = serde_json::from_str(
        reports[0].entries[0]
            .output
            .as_deref()
            .ok_or(Error::State)?,
    )?;
    assert_eq!(
        answer,
        json!({"needs-fix":true,"finding":"R73 key changed"})
    );
    assert_eq!(reports[0].entries[0].attempt, Some(done.ticket.attempt()));
    assert_eq!(reports[0].entries[1].attempt, Some(peer.ticket.attempt()));
    assert_eq!(db.available()?, limits);
    assert_eq!(db.execution_budget(&owner)?.unwrap().held_microusd, 300);
    assert_eq!(reports[0].entries[2].attempt, Some(pi.ticket.attempt()));
    for ticket in [peer.ticket, pi.ticket, done.ticket] {
        assert!(db.settle_charge(&owner, ticket, uuid::Uuid::new_v4(), 0)?);
    }
    let account = db.execution_budget(&owner)?.unwrap();
    assert_eq!(account.available_microusd, 300);
    assert_eq!(db.attempt_charges(&owner, run)?.len(), 4);
    println!(
        "{}",
        json!({
            "scenario":"claude-review", "live":false, "provider_requests":0,
            "engines":["claude","codex","pi"], "local_requests":{"claude":2,"codex":1,"pi":1}, "simultaneous_local_requests":arrived.load(Ordering::Acquire),
            "interrupt_after_text":true, "partial_discarded":true, "reopened":true,
            "retry_new_session":true, "peer_reused":true, "reports":["partial","succeeded"],
            "slots_released":true,"budget_fixture":{"held_at_start_microusd":300,
              "retry_blocked_until_receipt":true,"receipts":4,"billed_microusd":account.billed_microusd,
              "final_held_microusd":account.held_microusd}
        })
    );
    Ok(())
}
