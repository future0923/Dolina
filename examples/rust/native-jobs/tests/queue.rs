use native_jobs::{Queue, registration};
use peregrine_plugin_sdk::commands::*;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command as Process, Stdio},
    sync::atomic::Ordering,
    thread,
    time::{Duration, Instant},
};

fn context(root: &Path) -> Context {
    Context {
        origin: Origin::Plan { id: 7, title: None },
        request_id: "p7-slot".into(),
        project: Some(Project {
            root: root.into(),
            dirs: vec![root.into()],
            name: "example".into(),
        }),
        storage: root.join("native"),
        deadline: Instant::now() + Duration::from_secs(20),
        conversation: None,
        cancelled: Default::default(),
        environment_digest: None,
    }
}

#[test]
fn manifest_and_handlers_agree() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cx = context(tmp.path());
    cx.origin = Origin::Agent;
    let doc: Value = serde_json::from_str(include_str!("../plugin/peregrine-plugin.json")).unwrap();
    let reg = registration(&[]);
    let jobs = doc["contributes"]["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(doc["id"], reg.plugin);
    assert_eq!(jobs[0]["provider"]["server"], reg.server);
    for command in reg.commands {
        assert_eq!(
            doc["contributes"]["tools"][reg.server][command.name]["category"],
            command.category.as_str()
        );
        match command.handler {
            Handler::Call(handler) => {
                assert_eq!(handler(&cx, json!({})).unwrap()["pending"], 3);
                assert!(handler(&cx, json!({"other":1})).is_err());
                assert!(!cx.storage.exists());
            }
            Handler::Job(job) => {
                assert_eq!(jobs[0]["provider"]["execute"], command.name);
                assert_eq!(
                    jobs[0]["input"],
                    serde_json::from_str::<Value>(command.input).unwrap()
                );
                for bad in [json!({}), json!({"limit":3}), json!({"limit":2,"plan":7})] {
                    assert!(
                        job.start(
                            &cx,
                            Start {
                                input: bad,
                                scope: None
                            }
                        )
                        .is_err()
                    );
                }
                assert_eq!(
                    job.start(
                        &cx,
                        Start {
                            input: json!({"limit":2}),
                            scope: None
                        }
                    )
                    .unwrap()
                    .state,
                    State::Failed
                );
            }
        }
    }
}

#[test]
fn one_terminal_receipt_survives_racing_starts_and_late_cancel() {
    let tmp = tempfile::tempdir().unwrap();
    let cx = context(tmp.path());
    let request = Start {
        scope: Some(Queue.describe(&cx).unwrap().scope),
        input: json!({"limit":5}),
    };
    assert_eq!(
        Queue.lookup(&cx, Cursor::default()).unwrap(),
        Receipt::missing()
    );
    assert!(!cx.storage.exists());
    let results = thread::scope(|s| {
        let tasks: Vec<_> = (0..8)
            .map(|_| s.spawn(|| Queue.start(&cx, request.clone()).unwrap()))
            .collect();
        tasks
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect::<Vec<_>>()
    });
    let first = &results[0];
    assert!(results.iter().all(|r| r == first));
    assert_eq!(first.state, State::Passed);
    assert_eq!(fs::read_dir(&cx.storage).unwrap().count(), 1);
    let cursor = Cursor {
        handle: first.handle.clone(),
        cursor: 1,
    };
    assert_eq!(Queue.lookup(&cx, Cursor::default()).unwrap(), *first);
    assert_eq!(Queue.cancel(&cx, cursor.clone()).unwrap(), *first);
    assert_eq!(Queue.result(&cx, cursor.clone()).unwrap(), *first);
    assert!(
        Queue
            .status(
                &cx,
                Cursor {
                    cursor: 2,
                    ..cursor.clone()
                }
            )
            .is_err()
    );
    assert!(
        Queue
            .result(
                &cx,
                Cursor {
                    handle: Some("other".into()),
                    cursor: 0
                }
            )
            .is_err()
    );
    assert!(
        Queue
            .start(
                &cx,
                Start {
                    scope: request.scope.clone(),
                    input: json!({"limit":2})
                }
            )
            .is_err()
    );
    let mut other = cx.clone();
    other.origin = Origin::Plan { id: 8, title: None };
    assert!(Queue.lookup(&other, Cursor::default()).is_err());
    other
        .project
        .as_mut()
        .unwrap()
        .dirs
        .push(tmp.path().join("more"));
    assert!(Queue.start(&other, request.clone()).is_err());
    let file = fs::read_dir(&cx.storage)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(&file, "partial").unwrap();
    assert!(Queue.lookup(&cx, Cursor::default()).is_err());
    assert!(Queue.start(&cx, request.clone()).is_err());
    assert_eq!(fs::read_to_string(file).unwrap(), "partial");
    cx.cancelled.store(true, Ordering::Release);
    assert!(Queue.start(&cx, request).is_err());
}

// A fresh process for each request tests recovery without in-memory state.
fn rpc(home: &Path, method: &str, params: Value) -> Value {
    let mut child = Process::new(env!("CARGO_BIN_EXE_queue-check"))
        .env_clear()
        .env("HOME", home)
        .current_dir(home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for frame in [
        json!({"id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
        json!({"id":2,"method":method,"params":params}),
    ] {
        writeln!(stdin, "{frame}").unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let data = String::from_utf8(output.stdout).unwrap();
    assert_eq!(data.lines().count(), 2);
    serde_json::from_str(data.lines().last().unwrap()).unwrap()
}

#[test]
fn stdio_and_linked_results_agree_across_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let cx = context(home);
    let project = json!({"root":home,"dirs":[home],"name":"example"});
    let tools = rpc(home, "tools/list", json!({}));
    assert_eq!(
        tools["result"]["tools"][0]["annotations"]["readOnlyHint"],
        true
    );
    let mut params = json!({"job":"check","project":project});
    let offer = Queue.describe(&cx).unwrap();
    assert_eq!(
        rpc(home, "jobs.describe", params.clone())["result"],
        offer.clone().into_value()
    );
    let mut tool =
        json!({"name":"queue_info","arguments":{},"_meta":{"peregrine/project":project}});
    assert_eq!(
        rpc(home, "tools/call", tool.clone())["result"]["structuredContent"]["pending"],
        3
    );
    params["plan"] = json!(7);
    params["requestId"] = json!(cx.request_id);
    assert_eq!(
        rpc(home, "jobs.lookup", params.clone())["result"]["state"],
        "missing"
    );
    assert!(!home.join(".peregrine-native-jobs").exists());
    params["scope"] = json!(offer.scope);
    params["input"] = json!({"limit":5});
    let native = Queue
        .start(
            &cx,
            Start {
                input: params["input"].clone(),
                scope: Some(offer.scope),
            },
        )
        .unwrap()
        .into_value();
    for method in ["jobs.start", "jobs.start", "jobs.lookup"] {
        assert_eq!(rpc(home, method, params.clone())["result"], native);
    }
    params["input"] = json!({"limit":2});
    assert!(rpc(home, "jobs.start", params.clone())["error"].is_object());
    params["handle"] = native["handle"].clone();
    for method in ["jobs.status", "jobs.cancel", "jobs.result"] {
        assert_eq!(rpc(home, method, params.clone())["result"], native);
    }
    tool["name"] = json!("queue_check");
    tool["arguments"] = json!({"limit":2});
    assert_eq!(
        rpc(home, "tools/call", tool)["result"]["structuredContent"]["state"],
        "failed"
    );
}
