//! End-to-end, synthetic input only. Real model traffic requires --live.
//! Pi and Codex use the same configured model via a text-only relay.
#[path = "managed/adapter.rs"]
mod adapter;

use adapter::Bridge;
use agent_orchestration::*;
use serde_json::{Value, json};
use std::{
    path::Path,
    thread,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const FIRST: &str =
    "本轮只出初稿，保留重试测试待补，done 必须为 false，feedback 写明应补充的断言。";
const SECOND: &str = "按 feedback 补齐测试断言，定稿，done 必须为 true。";

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn setup(patch: &str, tests: &str) -> Result<Context> {
    let mut ctx = Context {
        inputs: Inputs::from([
            (
                "requirements".into(),
                "超时最多重试两次，同一笔退款始终复用同一幂等键。".into(),
            ),
            (
                "patch".into(),
                format!("每次超时重试都生成新 UUID 作为幂等键。编号 {patch}"),
            ),
            ("tests".into(), format!("仅覆盖首次成功。编号 {tests}")),
        ]),
        ..Context::default()
    };
    for (id, engine, keys) in [
        (
            "req-reviewer",
            Engine::Pi,
            &["requirements", "patch", "issue", "gaps", "note", "feedback"][..],
        ),
        (
            "test-reviewer",
            Engine::Codex,
            &["requirements", "tests"][..],
        ),
    ] {
        let caps = Bridge::new(engine, false, || Ok(false)).capabilities()?;
        let grant = Grant {
            agent: id.into(),
            engine,
            model: caps.model.clone(),
            revision: 1,
            tools: Default::default(),
            access: Access::InputOnly,
            scope: None,
            inputs: keys.iter().copied().map(String::from).collect(),
        };
        ctx.routes.insert(id.into(), (grant, caps));
    }
    for (source, field, input) in [
        ("check-req", "finding", "issue"),
        ("check-tests", "coverage", "gaps"),
    ] {
        ctx.transfers.insert(Transfer {
            source: source.into(),
            field: field.into(),
            task: "fix-plan".into(),
            input: input.into(),
        });
    }
    Ok(ctx)
}

fn ask(
    store: &mut Store,
    owner: &Owner,
    id: Uuid,
    ctx: &mut Context,
    note: &str,
) -> Result<Dispatch> {
    let queue = store.attention(owner, now())?;
    let [
        Attention::Awaiting {
            run,
            task,
            question,
            ..
        },
    ] = queue.as_slice()
    else {
        return Err(Error::Invalid("expected one pending question"));
    };
    if *run != id || task != "fix-plan" {
        return Err(Error::State);
    }
    store.decide(owner, id, *question, Decision::Provide(note), now())?;
    ctx.answers.clear();
    ctx.answers.insert(*question, note.into());
    let mut batch = store.claim(owner, id, ctx, now())?;
    if batch.len() != 1 {
        return Err(Error::State);
    }
    batch.pop().ok_or(Error::State)
}

fn revoke(path: &Path, owner: Owner, flow: Flow, ctx: Context, live: bool) -> Result<Value> {
    let mut db = Store::open(path)?;
    let mut plan = flow.bundle;
    plan.workflow.id = "revocation-probe".into();
    plan.workflow.tasks.truncate(1);
    plan.workflow.finish.after = vec!["check-req".into()];
    let id = db.start(&owner, "revoke", &plan, &ctx, now())?;
    let job = db
        .claim(&owner, id, &ctx, now())?
        .pop()
        .ok_or(Error::State)?;
    let ticket = job.ticket;
    let mut control = Store::open(path)?;
    let parent = owner.clone();
    let bridge = Bridge::new(Engine::Pi, live, move || {
        if control.revoke_turn(&parent, now())? != [ticket] || control.available()?.total != 1 {
            return Err(Error::State);
        }
        Ok(false)
    });
    db.supervise(&owner, job, &ctx, bridge, now)?;
    drop(db);
    let db = Store::open(path)?;
    let snapshot = db.snapshot(&owner, id)?;
    let attempt = snapshot.tasks[0].current().ok_or(Error::State)?;
    if snapshot.outcome != Some(Outcome::Cancelled)
        || attempt.output.is_some()
        || attempt.stop != Some(StopReason::Revoked)
        || !db.attention(&owner, now())?.is_empty()
        || !db.inbox(&owner, id, 0)?.is_empty()
        || db.available()? != Limits::default()
    {
        return Err(Error::State);
    }
    Ok(
        json!({"scenario":"revoke","live":live,"requests":1,"trigger":"first_text","cancelled":true,"reports":0,"slots_released":true}),
    )
}

fn main() -> Result<()> {
    let (live, mode) = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => (false, "normal"),
        [arg] if arg == "--live" => (true, "normal"),
        [arg] if arg == "--interrupt" => (false, "interrupt"),
        [arg] if arg == "--revoke" => (false, "revoke"),
        [live, arg] if live == "--live" && arg == "--interrupt" => (true, "interrupt"),
        [live, arg] if live == "--live" && arg == "--revoke" => (true, "revoke"),
        _ => return Err(Error::Invalid("expected [--live] [--interrupt|--revoke]")),
    };
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("queue.sqlite");
    let owner = Owner {
        project: "synthetic".into(),
        session: "review".into(),
        stage: "acceptance".into(),
        turn: Uuid::new_v4().to_string(),
    };
    let flow = Flow::parse(include_str!("../../../docs/multi-agent/flow-review.json"))?;
    let tags = ["P", "T"].map(|k| format!("{k}-{}", &Uuid::new_v4().simple().to_string()[..8]));
    let mut ctx = setup(&tags[0], &tags[1])?;
    if mode == "revoke" {
        println!("{}", revoke(&path, owner, flow, ctx, live)?);
        return Ok(());
    }
    let mut db = Store::open(&path)?;
    db.publish_flow(&owner.project, &flow)?;
    let run = db.start_flow(&owner, "flow", &flow, &ctx, now())?;
    let jobs = db.claim(&owner, run, &ctx, now())?;
    assert_eq!(jobs.len(), 2);
    let begin = now();
    thread::scope(|scope| -> Result<()> {
        let mut handles = vec![];
        for job in jobs {
            let (owner, ctx, path) = (&owner, &ctx, &path);
            handles.push(scope.spawn(move || {
                let worker = Bridge::new(job.request.engine, live, || Ok(false));
                Store::open(path)?.supervise(owner, job, ctx, worker, now)
            }));
        }
        for handle in handles {
            handle.join().map_err(|_| Error::State)??;
        }
        Ok(())
    })?;
    let audit = db.snapshot(&owner, run)?;
    let mut windows = vec![];
    for (i, t) in audit.tasks[..2].iter().enumerate() {
        let a = t.current().ok_or(Error::State)?;
        let text = a
            .output
            .as_deref()
            .ok_or(Error::Invalid("missing review"))?;
        if !text.contains(&tags[i]) || text.contains(&tags[1 - i]) {
            return Err(Error::Invalid("review attribution"));
        }
        windows.push(a.finished_ms.ok_or(Error::State)?.saturating_sub(begin));
    }
    let mut questions = vec![];
    let interrupted = mode == "interrupt";
    let notes = if interrupted {
        vec![FIRST, FIRST, SECOND]
    } else {
        vec![FIRST, SECOND]
    };
    for (i, note) in notes.into_iter().enumerate() {
        let job = ask(&mut db, &owner, run, &mut ctx, note)?;
        let q = *ctx.answers.keys().next().ok_or(Error::State)?;
        if questions.contains(&q) {
            return Err(Error::Stale);
        }
        questions.push(q);
        let ticket = job.ticket;
        let cut = interrupted && i == 0;
        let resume = db.snapshot(&owner, run)?;
        if !db.inbox(&owner, run, 0)?.is_empty() || resume.tasks[2].attempts.len() != i + 1 {
            return Err(Error::State);
        }
        db.supervise(
            &owner,
            job,
            &ctx,
            Bridge::new(Engine::Pi, live, move || Ok(cut)),
            now,
        )?;
        drop(db);
        db = Store::open(&path)?;
        let snapshot = db.snapshot(&owner, run)?;
        let stage = &snapshot.tasks[2];
        if cut {
            if stage.state != State::Interrupted
                || stage.current().unwrap().output.is_some()
                || !db.claim(&owner, run, &ctx, now())?.is_empty()
            {
                return Err(Error::Invalid("interruption"));
            }
            db.retry(&owner, ticket, &ctx, now())?;
        } else if note == FIRST && stage.state != State::Awaiting {
            return Err(Error::Invalid("draft or feedback"));
        }
    }
    // Keep the authorized selection window open across explicit recovery.
    // Only close it once the host has decided no further review is needed.
    if !matches!(db.attention(&owner, now())?.as_slice(), [Attention::Seal{run: id,..}] if *id == run)
    {
        return Err(Error::Invalid("pending closure"));
    }
    db.seal(&owner, run, now())?;
    let reports = db.inbox(&owner, run, 0)?;
    let [report] = reports.as_slice() else {
        return Err(Error::Invalid("expected one report"));
    };
    if report.outcome != Outcome::Succeeded || report.entries[3].state != State::Omitted {
        return Err(Error::State);
    }
    let summary: Value =
        serde_json::from_str(report.entries[2].output.as_deref().ok_or(Error::State)?)?;
    let plan = summary["plan"].as_str().ok_or(Error::State)?;
    if summary["done"] != true || !tags.iter().all(|k| plan.contains(k)) || !plan.contains("幂等")
    {
        return Err(Error::Invalid("final evidence"));
    }
    if db.attention(&owner, now())? != [Attention::Delivery { run, version: 1 }]
        || !db.acknowledge(&owner, run, 1)?
        || db.acknowledge(&owner, run, 1)?
        || !Store::open(&path)?.attention(&owner, now())?.is_empty()
        || db.available()? != Limits::default()
    {
        return Err(Error::State);
    }
    println!(
        "{}",
        json!({"scenario":mode,"live":live,"engines":["pi","codex"],"model":"workbuddy/deepseek-v4.1-flash",
       "requests":2+questions.len(),"review_completion_ms":windows,"scripted_answers":questions.len(),
       "interrupted_then_retried":interrupted, "review_tags":tags,"tags_in_final_plan":true,"reports":1,"acknowledged_once":true})
    );
    Ok(())
}
