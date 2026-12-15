mod common;

use agent_acp::GEMINI_DIALECT;
use agent_core::{Activity, Answer, ApprovalChoice, ChatDriver, ChatOption, ItemKind, PermissionMode, Record};
use common::{Stage, result, update};
use serde_json::{Value, json};

const SESSION: &str = "64b8321e-bdd1-4da3-b72e-121cc2d1cbcc";

fn open(stage: &mut Stage, resume: Option<&str>) -> Value {
    stage.record(Record::Launch {
        at: 1,
        resume: resume.map(str::to_owned),
        cwd: "/work/repo".into(),
        extra_dirs: vec![],
        subagent_display: Default::default(),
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
fn rejected_unified_model_cannot_fall_back_to_the_native_default() {
    let mut stage = Stage::new(&GEMINI_DIALECT, None, PermissionMode::Ask);
    let option = ChatOption::Model(agent_core::ModelInfo {
        provider: "dolina".into(), id: "test/first".into(), ..Default::default()
    });
    assert!(stage.driver.set_option(&option).unwrap().is_empty());
    stage.record(Record::Setting { at: 0, option });
    let call = open(&mut stage, None);
    let mut session = metadata();
    session["sessionId"] = json!(SESSION);
    stage.input(result(&call, session));
    let change = stage.pump().pop().unwrap();
    assert_eq!(change["params"]["modelId"], "test/first");
    stage.input(json!({"jsonrpc":"2.0","id":change["id"],"error":{"code":-32602,"message":"Unknown model"}}));
    assert!(stage.driver.startup_error().is_some());
    assert!(!stage.driver.ready());
    assert!(stage.pump().is_empty());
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

#[test]
fn a_refused_mode_reports_the_agents_reason() {
    let mut stage = Stage::new(&GEMINI_DIALECT, None, PermissionMode::Bypass);
    let call = open(&mut stage, None);
    let mut fresh = metadata();
    fresh["sessionId"] = json!(SESSION);
    stage.input(result(&call, fresh));
    let mode = stage.pump().pop().unwrap();
    assert_eq!(mode["params"]["modeId"], "yolo");
    stage.input(json!({"jsonrpc":"2.0","id":mode["id"],"error":{"code":-32603,"message":"Internal error",
        "data":{"details":"Cannot enable privileged approval modes in an untrusted folder."}}}));
    let error = stage.driver.startup_error().unwrap();
    assert!(error.contains("untrusted folder") && !error.contains("Internal error"), "{error}");
}

#[test]
fn a_refusal_goes_back_to_the_model_without_ending_the_turn() {
    let mut stage = Stage::new(&GEMINI_DIALECT, None, PermissionMode::Ask);
    let call = open(&mut stage, None);
    let mut fresh = metadata();
    fresh["sessionId"] = json!(SESSION);
    stage.input(result(&call, fresh));
    let prompt = stage.send("run it").pop().unwrap();
    stage.input(json!({"jsonrpc":"2.0","id":1,"method":"session/request_permission","params":{"sessionId":SESSION,
        "toolCall":{"toolCallId":"run_shell_command-1","kind":"execute","title":"echo denied > denied.txt","rawInput":{"command":"echo denied > denied.txt"}},
        "options":[{"optionId":"proceed_always","name":"Allow for this session","kind":"allow_always"},
            {"optionId":"proceed_once","name":"Allow","kind":"allow_once"},
            {"optionId":"cancel","name":"Reject","kind":"reject_once"}]}}));
    let approval = stage.driver.items().iter().find_map(|item| match &item.kind {
        ItemKind::Tool(tool) => tool.approval_prompt.clone(),
        _ => None,
    }).unwrap();
    assert!(!approval.denial_stops_turn);
    let frames = stage.answer("1", Answer::Approval { choice: ApprovalChoice::Deny, edited: None, reason: String::new() });
    assert_eq!(frames, [json!({"jsonrpc":"2.0","id":1,"result":{"outcome":{"outcome":"selected","optionId":"cancel"}}})]);
    assert_eq!(stage.driver.activity(), Activity::Running);
    stage.input(update(SESSION, json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"REJECTED"}})));
    stage.input(result(&prompt["id"], json!({"stopReason":"end_turn"})));
    let replay = stage.replay(&GEMINI_DIALECT, None, PermissionMode::Ask);
    assert_eq!(replay.items(), stage.driver.items());
}

#[test]
fn a_missing_native_session_is_reported_without_starting_a_new_one() {
    let mut stage = Stage::new(&GEMINI_DIALECT, Some(SESSION), PermissionMode::Ask);
    let call = open(&mut stage, Some(SESSION));
    stage.input(json!({"jsonrpc":"2.0","id":call,"error":{"code":-32603,"message":"Internal error","data":{
        "details":format!("Invalid session identifier \"{SESSION}\".\n  Searched for sessions in /tmp/chats.")
    }}}));
    assert!(stage.driver.startup_error().unwrap().contains("找不到原会话"));
    assert!(!stage.driver.startup_needs_login());
    assert!(!stage.driver.ready());
    assert!(stage.pump().is_empty());
}
