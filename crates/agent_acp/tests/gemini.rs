mod common;

use agent_acp::GEMINI_DIALECT;
use agent_core::{ChatDriver, ChatOption, ItemKind, PermissionMode, Record};
use common::{Stage, result, update};
use serde_json::{Value, json};

const SESSION: &str = "64b8321e-bdd1-4da3-b72e-121cc2d1cbcc";

fn open(stage: &mut Stage, resume: Option<&str>) -> Value {
    stage.record(Record::Launch {
        at: 1,
        resume: resume.map(str::to_owned),
        cwd: "/work/repo".into(),
        extra_dirs: vec![],
    });
    stage.record(Record::Start { at: 1 });
    let initialize = stage.pump().pop().unwrap();
    assert_eq!(initialize["method"], "initialize");
    stage.input(result(&initialize["id"], json!({
        "protocolVersion":1,
        "agentCapabilities":{"loadSession":true},
        "authMethods":[{"id":"oauth-personal"},{"id":"gemini-api-key"}]
    })));
    let frames = stage.pump();
    assert_eq!(frames.len(), 1);
    let frame = &frames[0];
    assert_eq!(frame["method"], if resume.is_some() { "session/load" } else { "session/new" });
    assert_eq!(frame["params"]["sessionId"].as_str(), resume);
    frame["id"].clone()
}

fn metadata() -> Value {
    json!({
        "modes":{"currentModeId":"default"},
        "models":{"currentModelId":"auto","availableModels":[
            {"modelId":"auto","name":"Auto"},
            {"modelId":"gemini-2.5-pro","name":"Gemini 2.5 Pro"}
        ]}
    })
}

#[test]
fn login_is_not_started_and_no_prompt_escapes_when_credentials_are_missing() {
    for resume in [None, Some(SESSION)] {
        let mut stage = Stage::new(&GEMINI_DIALECT, resume, PermissionMode::Ask);
        let call = open(&mut stage, resume);
        stage.input(json!({"jsonrpc":"2.0","id":call,"error":{"code":-32000,"message":"Gemini API key is missing"}}));
        assert!(stage.driver.startup_needs_login());
        assert!(!stage.driver.ready());
        assert!(stage.pump().is_empty());
    }
}

#[test]
fn legacy_model_switch_uses_the_advertised_id_and_commits_after_ack() {
    let mut stage = Stage::new(&GEMINI_DIALECT, Some(SESSION), PermissionMode::Ask);
    let call = open(&mut stage, Some(SESSION));
    stage.input(result(&call, metadata()));
    let model = stage.driver.state().model.clone().unwrap();
    assert_eq!((&*model.provider, &*model.id), ("gemini", "auto"));
    let option = ChatOption::Model(agent_core::ModelInfo {
        id: "gemini-2.5-pro".into(),
        name: "Gemini 2.5 Pro".into(),
        ..model
    });
    let frames = stage.driver.set_option(&option).unwrap();
    stage.record(Record::Setting { at: 10, option });
    let frame = stage.write(frames).pop().unwrap();
    assert_eq!(frame["method"], "session/set_model");
    assert_eq!(frame["params"]["modelId"], "gemini-2.5-pro");
    stage.input(result(&frame["id"], json!({})));
    assert_eq!(stage.driver.state().model.as_ref().unwrap().id, "gemini-2.5-pro");
    assert!(stage.pump().is_empty());
}

#[test]
fn native_history_uses_the_same_id_without_duplicating_saved_messages() {
    let mut stage = Stage::new(&GEMINI_DIALECT, None, PermissionMode::Ask);
    let call = open(&mut stage, None);
    let mut fresh = metadata();
    fresh["sessionId"] = json!(SESSION);
    stage.input(result(&call, fresh));
    let first = stage.send("first").pop().unwrap();
    stage.input(update(SESSION, json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"first reply"}})));
    stage.input(result(&first["id"], json!({"stopReason":"end_turn"})));
    stage.record(Record::Exit { at: 11, code: Some(0), stderr: String::new() });
    let load = open(&mut stage, Some(SESSION));
    stage.input(update(SESSION, json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"first reply"}})));
    stage.input(result(&load, metadata()));
    stage.input(update(SESSION, json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"[MODE_UPDATE] default"}})));
    let second = stage.send("continue").pop().unwrap();
    assert_eq!(second["params"]["sessionId"], SESSION);
    stage.input(update(SESSION, json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"second reply"}})));
    stage.input(result(&second["id"], json!({"stopReason":"end_turn"})));

    let replay = stage.replay(&GEMINI_DIALECT, Some(SESSION), PermissionMode::Ask);
    assert_eq!(replay.items(), stage.driver.items());
    let replies: Vec<_> = replay.items().iter().filter_map(|item| match &item.kind {
        ItemKind::Assistant { text, .. } => Some(text.as_str()),
        _ => None,
    }).collect();
    assert_eq!(replies, ["first reply", "second reply"]);
}

#[test]
fn startup_does_not_send_with_the_wrong_permission_mode() {
    let mut stage = Stage::new(&GEMINI_DIALECT, Some(SESSION), PermissionMode::Ask);
    let call = open(&mut stage, Some(SESSION));
    let mut unsafe_defaults = metadata();
    unsafe_defaults["modes"]["currentModeId"] = json!("yolo");
    stage.input(result(&call, unsafe_defaults));
    let mode = stage.pump().pop().unwrap();
    assert_eq!(mode["method"], "session/set_mode");
    assert_eq!(mode["params"]["modeId"], "default");
    assert!(!stage.driver.ready());
    stage.input(json!({"jsonrpc":"2.0","id":mode["id"],"error":{"code":-32602,"message":"Denied"}}));
    assert!(!stage.driver.ready());
    assert!(stage.pump().is_empty());
}
