//! Exercise the real approval gate and stdio bridge with a scripted caller.
//! Only the fixtures understand the candidates. The host forwards opaque data.
use super::{Broker, Library};
use crate::extensions::{approval::Gate, catalog};
use serde_json::{Value, json};
use std::{
    fs, thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

fn wait_until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(6);
    while !ready() {
        assert!(Instant::now() < deadline, "bridge did not yield");
        thread::sleep(Duration::from_millis(5));
    }
}

fn install(
    root: &std::path::Path,
    trace: &std::path::Path,
    source: Uuid,
    domain: &str,
    action: &str,
) {
    let package = tempfile::tempdir().unwrap();
    let node = crate::plugins::worker::node().unwrap();
    let manifest = json!({
        "manifestVersion":1,"id":format!("qa.{domain}"),"name":domain,"version":"1.0.0",
        "execution":"declarative","api":"^1.6","files":["provider.mjs"],
        "contributes":{
            "context":["conversation"],
            "mcpServers":{(domain):{"command":node,"args":["${PLUGIN_ROOT}/provider.mjs",domain,trace,source]}},
            "tools":{(domain):{"inspect":{"category":"read"},(action):{"category":"execute"}}}
        }
    });
    fs::write(
        package.path().join(crate::plugins::manifest::FILE),
        manifest.to_string(),
    )
    .unwrap();
    fs::write(
        package.path().join("provider.mjs"),
        include_str!("assistance.mjs"),
    )
    .unwrap();
    catalog::install_plugin(root, catalog::read_plugin(package.path()).unwrap()).unwrap();
}

#[test]
fn assistance_round_trip_with_two_providers() {
    for (domain, action) in [("build", "select_compiler"), ("table", "map_column")] {
        let profile = tempfile::tempdir().unwrap();
        let root = profile.path().canonicalize().unwrap();
        let project = tempfile::tempdir().unwrap();
        let source = Uuid::new_v4();
        let trace = root.join("calls");
        install(&root, &trace, source, domain, action);
        let servers = Library::load(&root).unwrap().mcp;
        let broker = |id: &str| {
            Broker::new(
                &root,
                project.path(),
                &root.join(id),
                id,
                servers.clone(),
                false,
            )
        };
        let calls = || {
            fs::read_to_string(&trace)
                .unwrap_or_default()
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .collect::<Vec<_>>()
        };
        let gate = Gate::with_broker(Some(broker("agent"))).unwrap();
        gate.begin_turn(true, true, Some(source), true);
        let client = gate.client();
        let inspect = || client.call(domain, "inspect", &json!({})).unwrap();
        assert_eq!(
            client
                .call(domain, "inspect", &json!({"local":true}))
                .unwrap()["state"],
            "done"
        );
        let request = inspect();
        assert_eq!(request["state"], "needs_review");
        assert_eq!(request["action"], action);
        assert_eq!(calls().len(), 3);
        assert!(
            calls()
                .iter()
                .all(|c| c["source"] == source.to_string() && c["follow"] == true)
        );
        assert_eq!(inspect(), request);
        let reply = json!({"revision":request["revision"],"choice":request["choices"][1]});
        gate.begin_turn(true, true, Some(Uuid::new_v4()), true);
        assert_eq!(
            client.call(domain, action, &reply).unwrap()["state"],
            "unavailable"
        );
        gate.begin_turn(true, true, Some(source), false);
        let before = calls().len();
        let blocked = gate.client();
        let args = reply.clone();
        let worker = thread::spawn(move || blocked.call(domain, action, &args));
        wait_until(|| gate.pending().is_some());
        assert_eq!(inspect(), request);
        assert!(gate.decide(gate.pending().unwrap().id, false));
        assert!(worker.join().unwrap().is_err());
        assert_eq!(calls().len(), before + 1);
        // Revocation while a prompt is pending must also invalidate the old
        // epoch, even when the same conversation opens a fresh turn.
        let blocked = gate.client();
        let args = reply.clone();
        let worker = thread::spawn(move || blocked.call(domain, action, &args));
        wait_until(|| gate.pending().is_some());
        let obsolete = gate.pending().unwrap().id;
        gate.stop();
        gate.begin_turn(false, true, Some(source), false);
        assert!(!gate.decide(obsolete, true));
        assert!(worker.join().unwrap().is_err());
        assert!(client.call(domain, action, &reply).is_err());
        assert_eq!(calls().len(), before + 1);
        assert_eq!(inspect(), request);
        gate.begin_turn(true, true, Some(source), false);
        gate.set_full_access(true);
        let stale = json!({"revision":0,"choice":request["choices"][1]});
        assert_eq!(
            client.call(domain, action, &stale).unwrap()["state"],
            "rejected"
        );
        let wrong = json!({"revision":1,"choice":request["choices"][0]});
        assert_eq!(
            client.call(domain, action, &wrong).unwrap()["state"],
            "rejected"
        );
        assert_eq!(inspect()["writes"], 0);
        // Pausing the provider rejects delivery without dropping the task.
        let paused = trace.with_extension("paused");
        fs::write(&paused, "").unwrap();
        assert_eq!(
            client.call(domain, action, &reply).unwrap()["state"],
            "disabled"
        );
        assert_eq!(inspect(), request);
        gate.stop();
        assert!(client.call(domain, action, &reply).is_err());
        fs::remove_file(&paused).unwrap();
        gate.begin_turn(true, true, Some(source), true);
        assert_eq!(inspect(), request);
        let receipt = client.call(domain, action, &reply).unwrap();
        assert_eq!(receipt["state"], "done");
        assert_eq!(receipt["writes"], 1);
        assert_eq!(client.call(domain, action, &reply).unwrap(), receipt);
        assert_eq!(inspect(), receipt);
        assert!(gate.pending().is_none() && gate.dialog().is_none());

        fs::write(&paused, "").unwrap();
        assert_eq!(
            client.call(domain, action, &reply).unwrap()["state"],
            "disabled"
        );
        assert_eq!(inspect(), receipt);

        for b in [
            broker("view").host_read(),
            broker("button").user_gesture(),
            broker("job").host_job(),
        ] {
            let bg = Gate::with_broker(Some(b)).unwrap();
            bg.begin(false);
            let count = calls().len();
            let result = bg
                .client()
                .call(
                    domain,
                    "inspect",
                    &json!({"_meta":{"dolina/sourceConversation":source}}),
                )
                .unwrap();
            assert_eq!(result["reason"], "no-session");
            assert_eq!(calls().len(), count + 1);
            assert_eq!(calls().last().unwrap()["follow"], false);
        }
        let count = calls().len();
        let waiting = gate.client();
        let worker = thread::spawn(move || waiting.call(domain, "inspect", &json!({"hold":true})));
        wait_until(|| calls().len() > count);
        gate.stop();
        assert!(worker.join().unwrap().is_err());
        assert!(client.call(domain, action, &reply).is_err());
        assert!(calls()[count..].iter().all(|c| c["name"] == "inspect"));
    }
}

// The fixture is intentionally outside the two generic examples. Regression
// test the consumer against the actual host, without loading a desktop module.
#[test]
#[ignore = "requires a staged Test Lab service and offline Playwright modules"]
fn staged_prerequisite_returns_to_the_same_agent() {
    let package = std::path::PathBuf::from(std::env::var_os("TESTLAB_QA_PACKAGE").unwrap())
        .canonicalize()
        .unwrap();
    let modules = std::path::PathBuf::from(std::env::var_os("TESTLAB_QA_NODE_MODULES").unwrap())
        .canonicalize()
        .unwrap();
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path().canonicalize().unwrap();
    fs::write(root.join("isolated-test"), "").unwrap();
    let project = root.join("suite");
    fs::create_dir_all(project.join("kit")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(modules, project.join("node_modules")).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(modules, project.join("node_modules")).unwrap();
    for file in ["index.ts", "device.mjs", "package.json"] {
        fs::copy(
            package.join("templates/project/kit").join(file),
            project.join("kit").join(file),
        )
        .unwrap();
    }
    fs::write(
        project.join("playwright.config.ts"),
        "export default { projects: [{name:'api'}] }",
    )
    .unwrap();
    fs::write(project.join("lookup.spec.ts"),r#"
        import {test} from './kit/index';
        test('lookup',async({lab})=>{
            const records = {current:{id:73,total:7},archive:{id:21,total:1}};
            let row;
            await lab.ensure({label:'identify target',timeoutMs:15000,
                assist:{rule:'id must equal 73',observed:'two rows have the same title',options:['archive','current']},
                read:async(_,choice)=>{
                    row = records[choice];
                    return row?.id===73 ? 'ready':'unknown';
                }});
            await lab.check({label:'total',actual:row.total,expected:7});
        });
    "#).unwrap();
    catalog::install_plugin(&root, catalog::read_plugin(&package).unwrap()).unwrap();
    let servers = Library::load(&root).unwrap().mcp;
    let broker = Broker::new(
        &root,
        &project,
        &root.join("agent"),
        "agent",
        servers,
        false,
    );
    let gate = Gate::with_broker(Some(broker)).unwrap();
    gate.begin_turn(true, true, Some(Uuid::new_v4()), true);
    gate.enable_questions();
    let client = gate.client();
    let call = |name: &str, args: Value| -> Value {
        let result = client.call("testlab", name, &args).unwrap();
        assert_ne!(result["isError"], true, "{result}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let receipt = call(
        "run_start",
        json!({"requestId":"lookup","environment":"fixture","purpose":"debug","projects":["api"],"assistance":true}),
    );
    let wait = || call("run_status", receipt["nextForResult"]["arguments"].clone());
    let first = wait();
    let request = &first["assistance"];
    assert_eq!(request["options"], json!(["archive", "current"]), "{first}");
    assert!(gate.dialog().is_none());
    let query = json!({"runId":receipt["runId"],"assistanceRequest":request["request"]});
    assert_eq!(
        call("run_status", query.clone())["assistanceReceipt"]["state"],
        "pending"
    );
    gate.set_full_access(false);
    let blocked = gate.client();
    let args = json!({"runId":receipt["runId"],"request":request["request"],"option":0});
    let worker = thread::spawn(move || blocked.call("testlab", "run_assist", &args));
    wait_until(|| gate.pending().is_some());
    assert!(gate.decide(gate.pending().unwrap().id, false));
    assert!(worker.join().unwrap().is_err());
    assert_eq!(
        call("run_status", query.clone())["assistanceReceipt"]["state"],
        "pending"
    );
    gate.set_full_access(true);
    let reply = call(
        "run_assist",
        json!({"runId":receipt["runId"],"request":request["request"],"option":1}),
    );
    assert_eq!(reply["state"], "delivered");
    assert_eq!(wait()["state"], "passed");
    assert_eq!(
        call("run_status", query)["assistanceReceipt"]["state"],
        "verified"
    );
    let report = call("run_report", json!({"runId":receipt["runId"]}));
    assert_eq!(report["verification"][0]["checks"], 1);
    assert_eq!(report["cases"][0]["attempts"][0]["checks"][0]["actual"], 7);
    assert_eq!(report["acceptance"]["fullRegression"], false);
}

// Exercise the merged stdio entry point, not just two concurrent Gate clients.
// Only the host may decide to release it for a declared read subscription.
#[test]
fn slow_subscription_does_not_block_other_sources() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    const CONFIG: &str = "DOLINA_QA_MERGED_BRIDGE";
    if let Some(path) = std::env::var_os(CONFIG) {
        super::run_bridge(std::path::Path::new(&path)).unwrap();
        return;
    }
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path().canonicalize().unwrap();
    let project = tempfile::tempdir().unwrap();
    let source = Uuid::new_v4();
    let slow = root.join("build-log");
    let fast = root.join("table-log");
    install(&root, &slow, source, "build", "select_compiler");
    install(&root, &fast, source, "table", "map_column");
    let servers = Library::load(&root).unwrap().mcp;
    let broker = Broker::new(
        &root,
        project.path(),
        &root.join("agent"),
        "agent",
        servers.clone(),
        false,
    );
    let gate = Gate::with_broker(Some(broker)).unwrap();
    gate.begin_turn(true, true, Some(source), true);
    let config = root.join("merged.json");
    fs::write(
        &config,
        json!({
            "kind":"proxy","root":root,"project":project.path(),"merged":true,
            "servers":servers,"gate":gate.client()
        })
        .to_string(),
    )
    .unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .arg("--nocapture")
        .arg("::slow_subscription_does_not_block_other_sources")
        .env(CONFIG, &config)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut send = |id: u64, method: &str, params: Value| {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .unwrap();
    };
    let (sender, rx) = mpsc::channel();
    let output = child.stdout.take().unwrap();
    let reader = thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            if let Ok(frame) = serde_json::from_str::<Value>(&line.unwrap()) {
                sender.send(frame).unwrap();
            }
        }
    });
    let recv = || rx.recv_timeout(Duration::from_secs(6)).unwrap();
    let tool = |name: &str, args: Value| json!({"name":"tool_call","arguments":{"name":name,"arguments":args}});
    send(1, "tools/call", tool("build.inspect", json!({"hold":true})));
    wait_until(|| slow.exists());
    send(2, "tools/call", tool("table.inspect", json!({})));
    send(3, "ping", json!({}));
    send(
        4,
        "tools/call",
        tool("table.map_column", json!({"choice":"code","revision":0})),
    );
    let mut replies = [recv(), recv(), recv()];
    gate.stop();
    let last = recv();
    drop(input);
    assert!(child.wait().unwrap().success());
    reader.join().unwrap();
    replies.sort_by_key(|value| value["id"].as_u64().unwrap());
    assert_eq!(replies[0]["id"], 2, "{replies:?}");
    assert_eq!(replies[0]["result"]["action"], "map_column");
    assert_eq!(replies[1]["id"], 3);
    assert_eq!(replies[2]["id"], 4);
    assert_eq!(replies[2]["result"]["state"], "rejected");
    assert_eq!(last["id"], 1);
    assert_eq!(last["result"]["isError"], true);
    for path in [slow, fast] {
        let trace = fs::read_to_string(path).unwrap();
        assert!(trace.lines().all(|line| {
            let row: Value = serde_json::from_str(line).unwrap();
            row["source"] == source.to_string()
                && row["writes"] == 0
                && row["follow"] == (row["name"] == "inspect")
        }));
    }
}

#[test]
fn only_reviewed_read_subscriptions_can_use_a_wait_slot() {
    use super::{ToolCall, WaitMode};
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path().canonicalize().unwrap();
    let project = tempfile::tempdir().unwrap();
    let source = Uuid::new_v4();
    let trace = root.join("calls");
    install(&root, &trace, source, "build", "select_compiler");
    let broker = Broker::new(
        &root,
        project.path(),
        &root.join("agent"),
        "agent",
        Library::load(&root).unwrap().mcp,
        false,
    );
    let gate = Gate::with_broker(Some(broker)).unwrap();
    gate.begin_turn(true, true, Some(source), true);
    let client = gate.client();
    let full = client.start_call("build", "inspect", &json!({}), WaitMode::AtCapacity);
    assert!(matches!(full, Err(reason) if reason.contains("同时等待")));
    assert!(!trace.exists());
    // Even a pending marker on a tool claiming completionWait is insufficient.
    let action = client
        .start_call(
            "build",
            "select_compiler",
            &json!({"hold":true}),
            WaitMode::Defer,
        )
        .unwrap();
    assert!(matches!(action, ToolCall::Ready(_)));
    let read = client
        .start_call("build", "inspect", &json!({"local":true}), WaitMode::Defer)
        .unwrap();
    assert!(matches!(read, ToolCall::Waiting(_)));
    assert_eq!(read.finish().unwrap()["state"], "done");
    let log = fs::read_to_string(&trace).unwrap();
    let rows: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["follow"], false);
    assert_eq!(rows[1]["follow"], true);

    // Access changes while a final response is in flight. It must not escape
    // simply because the provider has no further pending frames.
    let delayed = client
        .start_call(
            "build",
            "inspect",
            &json!({"delayed":true}),
            WaitMode::Defer,
        )
        .unwrap();
    wait_until(|| trace.with_extension("entered").exists());
    Library::update(&root, |library| {
        let server = library.mcp.iter_mut().find(|s| s.name == "build").unwrap();
        server.blocked.insert("inspect".into());
        Ok(())
    })
    .unwrap();
    fs::write(trace.with_extension("release"), "").unwrap();
    assert!(delayed.finish().is_err());
}
