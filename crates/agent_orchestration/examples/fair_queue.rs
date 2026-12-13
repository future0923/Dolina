//! Offline. Two hosts always poll in the same order, sharing one SQLite slot.
//! cargo run --offline --locked -p agent_orchestration --example fair_queue
use agent_orchestration::*;
use serde_json::json;

// Host-defined grants and synthetic capabilities for in-process workers only.
fn context() -> Context {
    let mut ctx = Context {
        inputs: Inputs::from([
            ("requirements".into(), "Reuse the refund key".into()),
            ("patch".into(), "Retry with the original key".into()),
            ("tests".into(), "Check the key on retry".into()),
        ]),
        ..Context::default()
    };
    for (agent, engine, input) in [
        ("req-reviewer", Engine::Pi, "patch"),
        ("test-reviewer", Engine::Codex, "tests"),
    ] {
        let grant = Grant {
            agent: agent.into(),
            revision: 1,
            engine,
            model: "offline".into(),
            access: Access::InputOnly,
            inputs: ["requirements".into(), input.into()].into(),
            scope: None,
            tools: Default::default(),
        };
        let caps = Capabilities {
            engine,
            model: grant.model.clone(),
            boundary: Boundary::InputOnly,
            tools: Default::default(),
            extra_tools: Default::default(),
        };
        ctx.routes.insert(agent.into(), (grant, caps));
    }
    ctx
}

fn main() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("queue.sqlite");
    let plan = Bundle::parse(include_str!(
        "../../../docs/multi-agent/generated-review.json"
    ))?;
    let ctx = context();
    let owners = ["A", "B"].map(|session| Owner {
        project: "demo".into(),
        session: session.into(),
        stage: "review".into(),
        turn: "first".into(),
    });
    let mut hosts = [Store::open(&path)?, Store::open(&path)?];
    hosts[0].set_limits(Limits {
        total: 1,
        pi: 1,
        claude: 0,
        codex: 1,
    })?;
    let mut runs = vec![];
    for (host, owner) in hosts.iter_mut().zip(&owners) {
        let id = host.start(owner, "review", &plan, &ctx, 1)?;
        host.enqueue(owner, id, &ctx, 2)?;
        runs.push(id);
    }

    let mut order = vec![];
    for round in 0..4 {
        if round == 1 {
            // Even after both hosts exit, the next slot belongs to B.
            drop(hosts);
            hosts = [Store::open(&path)?, Store::open(&path)?];
        }
        let now = 10 + round * 10;
        for (i, host) in hosts.iter_mut().enumerate() {
            let owner = &owners[i];
            let jobs = host.claim(owner, runs[i], &ctx, now)?;
            if jobs.is_empty() {
                continue;
            }
            assert_eq!(jobs.len(), 1);
            let job = &jobs[0];
            host.admit(owner, job, &ctx, &format!("mock-{round}"), now + 1)?;
            host.complete(owner, job.ticket, Completion::Success("ok".into()), now + 2)?;
            order.push(owner.session.as_str());
            break;
        }
    }
    assert_eq!(order, ["A", "B", "A", "B"]);
    for (i, host) in hosts.iter().enumerate() {
        let run = host.snapshot(&owners[i], runs[i])?;
        assert_eq!(run.outcome, Some(Outcome::Succeeded));
        assert!(run.tasks.iter().all(|task| task.attempts.len() == 1));
    }
    println!(
        "{}",
        json!({"mode":"offline","slots":1,"reopened_after":1,"order":order})
    );
    Ok(())
}
