//! A plugin-declared ACP agent, driven end to end against the mock agent in
//! `fixtures/mock_acp.py`: no model is called.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use agent_acp::{GenericAdapter, GenericSpec};
use agent_core::{
    Activity, AgentAdapter as _, DriverOptions, ExtensionSet, ItemKind, Launch, McpLaunch, NativeResume,
    Output, PermissionMode, StageRunner, UserMessage,
};
use serde_json::Value;

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mock_acp.py")
}

fn adapter() -> &'static GenericAdapter {
    GenericAdapter::leak(&GenericSpec {
        id: "plugin:example.extra-agents/mock".into(),
        name: "Mock ACP".into(),
        command: "python3".into(),
        args: vec![script().display().to_string()],
        bin_env: "PEREGRINE_AGENT_MOCK_TEST_BIN".into(),
        modes: vec![(PermissionMode::Bypass, "yolo".into()), (PermissionMode::Ask, "default".into())],
    })
}

fn run_turn(runner: &mut StageRunner, output: &async_channel::Receiver<Output>, text: &str) {
    run_turn_within(runner, output, text, Duration::from_secs(20));
}

fn run_turn_within(runner: &mut StageRunner, output: &async_channel::Receiver<Output>, text: &str, limit: Duration) {
    let until = Instant::now() + limit;
    while !runner.driver().ready() && Instant::now() < until {
        let Ok(next) = output.recv_blocking() else { break };
        runner.receive(next);
    }
    assert!(runner.driver().ready(), "{:?}", runner.driver().startup_error());
    runner.send(&UserMessage { text: text.into(), follow_up: false, references: vec![], images: vec![] }).expect("send");
    let until = Instant::now() + limit;
    while Instant::now() < until {
        let Ok(next) = output.recv_blocking() else { break };
        let exited = matches!(next, Output::Exit(_));
        runner.receive(next);
        let driver = runner.driver();
        if exited || (driver.activity() == Activity::Idle && driver.state().last_turn.is_some()) {
            return;
        }
    }
    panic!("the agent did not finish its turn: {:?} {:?} {:?} {:#?}", runner.driver().startup_error(), runner.driver().activity(), runner.driver().state().model, runner.driver().items());
}

fn replies(runner: &StageRunner) -> Vec<String> {
    runner.driver().items().iter().filter_map(|item| match &item.kind {
        ItemKind::Assistant { text, .. } => Some(text.clone()),
        _ => None,
    }).collect()
}

fn requests(log: &Path) -> Vec<Value> {
    std::fs::read_to_string(log).unwrap_or_default().lines().map(|line| serde_json::from_str(line).unwrap()).collect()
}

#[test]
fn declared_modes_and_identity_come_from_the_spec() {
    let adapter = adapter();
    let descriptor = adapter.descriptor();
    assert_eq!((descriptor.id, descriptor.label, descriptor.cli), ("plugin:example.extra-agents/mock", "Mock ACP", "python3"));
    assert_eq!(descriptor.modes.iter().map(|entry| entry.mode).collect::<Vec<_>>(), [PermissionMode::Ask, PermissionMode::Bypass]);
    assert_eq!(adapter.dialect.mode_value(PermissionMode::Ask), Some("default"));
    assert_eq!(adapter.dialect.mode_value(PermissionMode::ReadOnly), Some("default"), "read-only holds the asking mode");
    assert_eq!(adapter.dialect.mode_value(PermissionMode::AcceptEdits), None);
    assert!(adapter.resume_argument(&NativeResume::Provider { id: "mock-1".into(), path: None }).is_ok());
    assert!(adapter.resume_argument(&NativeResume::Provider { id: " ".into(), path: None }).is_err());
}

#[test]
fn bin_override_must_be_executable() {
    let adapter = GenericAdapter::leak(&GenericSpec {
        id: "plugin:t/missing".into(), name: "Missing".into(), command: "peregrine-no-such-agent".into(), args: vec![],
        bin_env: "PEREGRINE_AGENT_MISSING_TEST_BIN".into(), modes: vec![],
    });
    assert_eq!(adapter.locate(), None);
    assert_eq!(adapter.descriptor().modes.len(), 1, "an agent without declared modes only asks");
}

#[test]
fn mock_agent_lists_models_chats_injects_mcp_and_restores() {
    let adapter = adapter();
    let program = adapter.locate().expect("python3 on PATH");
    let catalog = adapter.catalog(&program).expect("catalog");
    assert_eq!(catalog.models.iter().map(|model| model.id.as_str()).collect::<Vec<_>>(), ["mock/echo"]);
    assert_eq!(catalog.models[0].provider, "plugin:example.extra-agents/mock");

    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("requests.jsonl");
    let store = temp.path().join("store.json");
    let cwd = temp.path().join("project");
    std::fs::create_dir(&cwd).unwrap();
    let extensions = ExtensionSet {
        mcp: vec![McpLaunch { name: "pg".into(), command: "/bin/echo".into(), args: vec!["--mcp-bridge".into()] }],
        ..Default::default()
    };
    let launch = |resume: Option<String>| Launch { cwd: cwd.clone(), resume, mode: PermissionMode::Ask, extra_dirs: vec![], extensions: extensions.clone() };
    let spawn = |launch: &Launch| {
        let mut spawn = adapter.command(&program, launch);
        spawn.env.push(("MOCK_ACP_LOG".into(), log.display().to_string()));
        spawn.env.push(("MOCK_ACP_STORE".into(), store.display().to_string()));
        spawn
    };

    let options = DriverOptions { title: None, resume: None, mode: PermissionMode::Ask };
    let mut runner = StageRunner::new(adapter.create_driver(options), None);
    let first = launch(None);
    let output = runner.start_with_launch(&spawn(&first), &first).expect("start");
    run_turn(&mut runner, &output, "hello plugin");
    assert!(replies(&runner).iter().any(|text| text.contains("echo: hello plugin")), "{:?}", runner.driver().items());
    let session = runner.driver().state().provider_session_id.clone().expect("session id");
    if let Some(process) = runner.release() { process.shutdown(Duration::from_secs(2)); }

    let sent = requests(&log);
    let open = sent.iter().find(|request| request["method"] == "session/new").expect("session/new");
    assert_eq!(open["params"]["mcpServers"][0]["name"], "pg");
    assert_eq!(open["params"]["mcpServers"][0]["args"][0], "--mcp-bridge");

    let options = DriverOptions { title: None, resume: Some(session.clone()), mode: PermissionMode::Ask };
    let mut reopened = StageRunner::new(adapter.create_driver(options), None);
    let again = launch(Some(session.clone()));
    let output = reopened.start_with_launch(&spawn(&again), &again).expect("restart");
    run_turn(&mut reopened, &output, "second");
    if let Some(process) = reopened.release() { process.shutdown(Duration::from_secs(2)); }
    let sent = requests(&log);
    let load = sent.iter().find(|request| request["method"] == "session/load").expect("session/load");
    assert_eq!(load["params"]["sessionId"], session.as_str());
    assert!(replies(&reopened).iter().any(|text| text.contains("echo: second")));
}

/// The same adapter, declared like `examples/plugins/extra-agents`, against
/// the real `opencode acp`: one short turn with OpenCode's free model (or
/// `PEREGRINE_OPENCODE_ACP_MODEL`), in a fresh temporary project and a new session.
#[test]
#[ignore = "requires OpenCode on PATH with a configured model; makes one real model call"]
fn real_opencode_acp_through_the_generic_adapter() {
    let adapter = GenericAdapter::leak(&GenericSpec {
        id: "plugin:example.extra-agents/opencode-acp".into(),
        name: "OpenCode（ACP）".into(),
        command: "opencode".into(),
        args: vec!["acp".into()],
        bin_env: "PEREGRINE_AGENT_OPENCODE_ACP_TEST_BIN".into(),
        modes: vec![],
    });
    let program = adapter.locate().expect("opencode on PATH");
    let catalog = adapter.catalog(&program).expect("catalog");
    assert!(!catalog.models.is_empty());
    let temp = tempfile::tempdir().unwrap();
    let launch = Launch { cwd: temp.path().into(), resume: None, mode: PermissionMode::Ask, extra_dirs: vec![], extensions: ExtensionSet::default() };
    let mut spawn = adapter.command(&program, &launch);
    spawn.env.push(("OPENCODE_DISABLE_AUTOUPDATE".into(), "1".into()));
    // Only this process: the user's own default may be rate limited or paid.
    let model = std::env::var("PEREGRINE_OPENCODE_ACP_MODEL").unwrap_or_else(|_| "opencode/big-pickle".into());
    spawn.env.push(("OPENCODE_CONFIG_CONTENT".into(), serde_json::json!({ "model": model }).to_string()));
    let options = DriverOptions { title: None, resume: None, mode: PermissionMode::Ask };
    let mut runner = StageRunner::new(adapter.create_driver(options), None);
    let output = runner.start_with_launch(&spawn, &launch).expect("start");
    run_turn_within(&mut runner, &output, "Reply with the single word: pong", Duration::from_secs(120));
    let model = runner.driver().state().model.clone();
    let text = replies(&runner).join("");
    if let Some(process) = runner.release() { process.shutdown(Duration::from_secs(2)); }
    eprintln!("model: {model:?}\nreply: {text}");
    assert!(text.to_lowercase().contains("pong"), "{text}");
}
