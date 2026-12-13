//! Opt-in transport check with synthetic data. Both CLI processes use fresh
//! homes and fixed loopback responders. This fixture is not a production
//! isolation adapter: in particular, Codex may still advertise built-in tools.

use std::process::{Command, Stdio};

use agent_orchestration::{Access, Completion, Engine, Request, Stream};
use serde_json::{Value, json};
use uuid::Uuid;

/// Run a single prepared request and reduce the CLI's own protocol events.
pub fn run_cli(request: Request) -> Completion {
    assert!(
        request.tools.is_empty() && request.access == Access::InputOnly && request.scope.is_none()
    );
    let mut fixture = Command::new("python3")
        .args([
            "-I",
            "-B",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/cli_fixture.py"),
        ])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("CLI search path"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start Python CLI fixture");
    let payload = json!({
        "task_id": request.task,
        "engine": request.engine,
        "model": request.model,
        "agent": request.agent_instructions,
        "task": request.task_instructions,
        "inputs": request.inputs,
    });
    serde_json::to_writer(fixture.stdin.take().unwrap(), &payload).expect("send synthetic request");
    let output = fixture.wait_with_output().expect("reap CLI fixture");
    assert!(
        output.status.success(),
        "CLI fixture failed for {:?}",
        request.engine
    );
    let trace: Value = serde_json::from_slice(&output.stdout).expect("parse native CLI trace");
    let connection = Uuid::new_v4().to_string();
    let mut stream = match request.engine {
        Engine::Claude => unreachable!("two-engine test fixture"),
        Engine::Codex => Stream::codex(
            &connection,
            trace["thread"].as_str().expect("native thread ID"),
            trace["turn"].as_str().expect("native turn ID"),
        ),
        Engine::Pi => Stream::pi(
            &connection,
            trace["prompt"].as_str().expect("RPC request ID"),
            &request.model,
        ),
    }
    .expect("bind native stream");
    let mut completion = None;
    for frame in trace["frames"].as_array().expect("raw events") {
        if let Some(result) = stream
            .accept(&connection, frame)
            .expect("accept native CLI event")
        {
            assert!(
                completion.replace(result).is_none(),
                "duplicate terminal result"
            );
        }
    }
    let result = completion.expect("missing terminal result");
    assert!(stream.exited(&connection).unwrap().is_none());
    result
}
