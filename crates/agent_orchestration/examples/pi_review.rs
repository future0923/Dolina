//! Single-task acceptance example. Only --live permits a gateway request.
//! The Python transport is the isolated research harness, not an app driver.
use agent_orchestration::*;
use serde_json::{Value, json};
use std::process::{Command, Stdio};
use uuid::Uuid;

const MODEL: &str = "workbuddy/deepseek-v4.1-flash";
const FIXTURE: &str = include_str!("../../../docs/multi-agent/generated-review.json");

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let live = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [flag] if flag == "--live" => true,
        _ => return Err("expected no arguments or --live".into()),
    };
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("review.sqlite");
    let mut store = Store::open(&db_path)?;
    let owner = Owner {
        project: "synthetic".into(),
        session: "example".into(),
        stage: "pi".into(),
        turn: "review".into(),
    };
    store.publish(&owner.project, &Bundle::parse(FIXTURE)?)?;
    let menu = store.bundle(&owner.project, "refund-retry", 1)?;
    let role = store.agent(&owner.project, "req-reviewer", 1)?;
    let marker = format!("R-{}", &Uuid::new_v4().simple().to_string()[..12]);
    let inputs = Inputs::from([
        (
            "requirements".into(),
            "退款超时最多重试两次，同一笔退款每次尝试必须复用同一幂等键。".into(),
        ),
        (
            "patch".into(),
            format!(
                "只有超时才重试，最多重试两次，每次重试都生成新 UUID 作为幂等键。证据编号 {marker}"
            ),
        ),
        ("tests".into(), "SIBLING_ONLY".into()),
    ]);
    let grant = Grant {
        agent: role.id.clone(),
        revision: 1,
        engine: Engine::Pi,
        model: MODEL.into(),
        access: Access::InputOnly,
        tools: Default::default(),
        scope: None,
        inputs: ["requirements".into(), "patch".into()].into(),
    };
    let cap = Capabilities {
        engine: Engine::Pi,
        model: MODEL.into(),
        boundary: Boundary::InputOnly,
        tools: Default::default(),
        extra_tools: Default::default(),
    };
    let ctx = Context {
        inputs,
        routes: [(role.id, (grant, cap))].into(),
        ..Context::default()
    };
    let (id, mut jobs) =
        store.delegate(&owner, "single-review", &menu, &["check-req"], &ctx, now())?;
    assert_eq!(jobs.len(), 1);
    let job = jobs.pop().unwrap();
    let key = job.ticket.attempt().to_string();
    store.bind(&owner, job.ticket, &key, now())?;
    let mut stream = Stream::pi(&key, "request", MODEL)?;
    let req = job.request;
    let mut bridge = Command::new("python3");
    bridge
        .args([
            "-I",
            "-B",
            concat!(env!("CARGO_MANIFEST_DIR"), "/examples/isolated_pi.py"),
        ])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").ok_or("no PATH")?)
        .current_dir(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    if live {
        bridge
            .arg("--live")
            .env("HOME", std::env::var_os("HOME").ok_or("no HOME")?);
    }
    let mut child = bridge.spawn()?;
    serde_json::to_writer(
        child.stdin.take().unwrap(),
        &json!({
            "agent":req.agent_instructions,"task":req.task_instructions,"inputs":req.inputs,"model":req.model
        }),
    )?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err("isolated transport failed".into());
    }
    let trace: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(trace["requests"], 1);
    assert_eq!(trace["forwarded"], u8::from(live));
    let mut completion = None;
    for frame in trace["events"].as_array().ok_or("missing events")? {
        if let Some(value) = stream.accept(&key, frame)? {
            assert!(completion.replace(value).is_none());
        }
    }
    assert!(stream.exited(&key)?.is_none());
    store.complete(
        &owner,
        job.ticket,
        completion.ok_or("missing terminal")?,
        now(),
    )?;
    drop(store);
    let store = Store::open(&db_path)?;
    let messages = store.inbox(&owner, id, 0)?;
    assert_eq!(messages.len(), 1);
    let summary = &messages[0];
    assert_eq!(summary.outcome, Outcome::Succeeded);
    assert_eq!(summary.entries.len(), 1);
    let output = summary.entries[0].output.as_ref().ok_or("no result")?;
    assert!(output.contains(&marker) && output.contains("幂等") && output.contains("重试"));
    assert!(!output.contains("SIBLING_ONLY"));
    println!(
        "{} / {} / {} / {} / {}",
        if live { "live" } else { "loopback" },
        MODEL,
        summary.entries[0].task,
        marker,
        output.escape_debug()
    );
    Ok(())
}
