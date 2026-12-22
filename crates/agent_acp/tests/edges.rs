//! Edges the recordings cannot reach, with scripted frames.

mod common;

use agent_acp::{AcpDialect, OPENCODE_DIALECT};
use agent_core::{
    Activity, Answer, ApprovalChoice, ApprovalOutcome, ChatDriver, ChatOption, ItemKind, Level, PermissionMode, Record,
    Signal, TodoStatus, ToolStatus, UserMessage,
};
use common::{Stage, result, update};
use serde_json::{Value, json};

const SESSION: &str = "ses_test";

/// An agent without a read-only mode of its own and without authentication.
static PLAIN: AcpDialect = AcpDialect {
    id: "plain",
    name: "Plain",
    modes: &[(PermissionMode::Ask, "default"), (PermissionMode::Bypass, "yolo")],
    auth_method: None,
    prefer_resume: true,
    native_read_only: false,
    session_lost: |message| message.contains("gone"),
    retry_meta: None,
    denial_stops_turn: true,
};

fn capabilities(load: bool, resume: bool, directories: bool) -> Value {
    let mut sessions = json!({});
    if resume {
        sessions["resume"] = json!({});
    }
    if directories {
        sessions["additionalDirectories"] = json!({});
    }
    json!({"protocolVersion":1,"agentCapabilities":{"loadSession":load,"sessionCapabilities":sessions},"authMethods":[]})
}

fn config(mode: &str) -> Value {
    json!([
        {"id":"mode","category":"mode","currentValue":mode,"options":[{"value":"default","name":"Default"},{"value":"yolo","name":"YOLO"}]},
        {"id":"model","category":"model","currentValue":"p/one","options":[{"value":"p/one","name":"P / One"},{"value":"p/two","name":"P / Two"}]},
        {"id":"effort","category":"thought_level","currentValue":"low","options":[{"value":"low","name":"Low"},{"value":"high","name":"High"}]}
    ])
}

fn launch(stage: &mut Stage, resume: Option<&str>, extra_dirs: Vec<&str>) -> Value {
    stage.record(Record::Launch {
        at: 1,
        resume: resume.map(str::to_owned),
        cwd: "/work/repo".into(),
        extra_dirs: extra_dirs.into_iter().map(Into::into).collect(),
        subagent_display: Default::default(),
    });
    stage.record(Record::Start { at: 1 });
    let frames = stage.pump();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["method"], "initialize");
    frames[0].clone()
}

/// Start a new session of `PLAIN` in `mode`, answering its config switches.
fn ready(mode: PermissionMode, extra_dirs: Vec<&str>, directories: bool) -> Stage {
    let mut stage = Stage::new(&PLAIN, None, mode);
    let init = launch(&mut stage, None, extra_dirs);
    stage.input(result(&init["id"], capabilities(true, true, directories)));
    let open = stage.pump();
    assert_eq!(open[0]["method"], "session/new");
    stage.input(result(&open[0]["id"], json!({"sessionId":SESSION,"configOptions":config("default")})));
    for frame in stage.pump() {
        let value = frame["params"]["value"].as_str().unwrap().to_owned();
        stage.input(result(&frame["id"], json!({"configOptions":config(&value)})));
    }
    assert!(stage.driver.ready(), "{:?}", stage.driver.startup_error());
    stage
}

fn prompt_id(frames: &[Value]) -> Value {
    frames.iter().find(|frame| frame["method"] == "session/prompt").expect("prompt")["id"].clone()
}

fn notices(stage: &Stage) -> Vec<String> {
    stage
        .driver
        .items()
        .iter()
        .filter_map(|item| match &item.kind {
            ItemKind::Notice { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn only_protocol_version_1_is_spoken() {
    let mut stage = Stage::new(&PLAIN, None, PermissionMode::Ask);
    let init = launch(&mut stage, None, vec![]);
    let mut answer = capabilities(true, true, true);
    answer["protocolVersion"] = json!(2);
    stage.input(result(&init["id"], answer));
    assert!(stage.pump().is_empty());
    assert!(stage.driver.startup_error().unwrap().contains("协议版本 2"));
    assert!(stage.driver.send(&UserMessage { text: "x".into(), ..Default::default() }).is_err());
}

#[test]
fn a_failed_sign_in_stops_the_start() {
    let mut stage = Stage::new(&OPENCODE_DIALECT, None, PermissionMode::AcceptEdits);
    let init = launch(&mut stage, None, vec![]);
    let mut answer = capabilities(true, true, true);
    answer["authMethods"] = json!([{"id":"opencode-login","name":"Login"}]);
    stage.input(result(&init["id"], answer));
    let auth = stage.pump();
    assert_eq!(auth[0]["method"], "authenticate");
    assert_eq!(auth[0]["params"]["methodId"], "opencode-login");
    stage.input(json!({"jsonrpc":"2.0","id":auth[0]["id"],"error":{"code":-32000,"message":"Authentication required"}}));
    assert!(stage.pump().is_empty());
    assert!(stage.driver.startup_error().unwrap().contains("需要登录"));
}

#[test]
fn a_failed_resume_falls_back_to_load_once() {
    let mut stage = Stage::new(&PLAIN, Some(SESSION), PermissionMode::Ask);
    let init = launch(&mut stage, Some(SESSION), vec![]);
    stage.input(result(&init["id"], capabilities(true, true, false)));
    let resume = stage.pump();
    assert_eq!(resume[0]["method"], "session/resume");
    stage.input(json!({"jsonrpc":"2.0","id":resume[0]["id"],"error":{"code":-32603,"message":"failed to read session"}}));
    let load = stage.pump();
    assert_eq!(load[0]["method"], "session/load");
    assert_eq!(load[0]["params"]["sessionId"], SESSION);
    // What the load replays is not the conversation: the local log has it.
    stage.input(update(SESSION, json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"old"}})));
    stage.input(update(SESSION, json!({"sessionUpdate":"current_mode_update","currentModeId":"default"})));
    stage.input(json!({"jsonrpc":"2.0","id":load[0]["id"],"error":{"code":-32603,"message":"still broken"}}));
    assert!(stage.pump().is_empty(), "load is tried once");
    assert!(stage.driver.startup_error().unwrap().contains("无法恢复原会话"));
    assert!(stage.driver.items().iter().all(|item| matches!(item.kind, ItemKind::Notice { .. })));

    let mut stage = Stage::new(&PLAIN, Some(SESSION), PermissionMode::Ask);
    let init = launch(&mut stage, Some(SESSION), vec![]);
    stage.input(result(&init["id"], capabilities(true, true, false)));
    let resume = stage.pump();
    stage.input(json!({"jsonrpc":"2.0","id":resume[0]["id"],"error":{"code":-32603,"message":"failed to read session"}}));
    let load = stage.pump();
    stage.input(update(SESSION, json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"old"}})));
    stage.input(result(&load[0]["id"], json!({"configOptions":config("default")})));
    assert!(stage.driver.ready());
    assert!(stage.driver.items().is_empty());
    assert!(stage.log.iter().all(|record| !matches!(record, Record::In { frame, .. } if frame["params"]["update"]["content"]["text"] == "old")));
}

#[test]
fn an_agent_that_cannot_restore_says_so_instead_of_starting_over() {
    let mut stage = Stage::new(&PLAIN, Some(SESSION), PermissionMode::Ask);
    let init = launch(&mut stage, Some(SESSION), vec![]);
    stage.input(result(&init["id"], capabilities(false, false, false)));
    assert!(stage.pump().is_empty(), "never opens a new session in place of the old one");
    assert!(stage.driver.startup_error().unwrap().contains("不支持恢复"));

    let mut stage = Stage::new(&PLAIN, Some(SESSION), PermissionMode::Ask);
    let init = launch(&mut stage, Some(SESSION), vec![]);
    stage.input(result(&init["id"], capabilities(true, false, false)));
    let load = stage.pump();
    assert_eq!(load[0]["method"], "session/load", "without resume, load restores");
    stage.input(json!({"jsonrpc":"2.0","id":load[0]["id"],"error":{"code":-32602,"message":"session gone"}}));
    assert!(stage.driver.startup_error().unwrap().contains("找不到原会话"));
}

#[test]
fn without_session_directories_the_first_message_lists_them() {
    let mut stage = ready(PermissionMode::Ask, vec!["/work/other"], false);
    let session_new = stage.log.iter().find_map(|record| match record {
        Record::Out { frame, .. } if frame["method"] == "session/new" => Some(frame.clone()),
        _ => None,
    });
    assert!(session_new.unwrap()["params"].get("additionalDirectories").is_none());
    let first = stage.send("你好");
    let blocks = first[0]["params"]["prompt"].as_array().unwrap().clone();
    assert_eq!(blocks.len(), 2);
    assert!(blocks[0]["text"].as_str().unwrap().contains("/work/other"));
    assert!(matches!(&stage.driver.items()[0].kind, ItemKind::User { text } if text == "你好"));
    stage.input(result(&prompt_id(&first), json!({"stopReason":"end_turn"})));
    let second = stage.send("再来");
    assert_eq!(second[0]["params"]["prompt"].as_array().unwrap().len(), 1, "listed once");
}

#[test]
fn file_references_go_as_resource_links() {
    let stage = ready(PermissionMode::Ask, vec![], true);
    let message =
        UserMessage { text: "看 @src/a b.rs".into(), follow_up: false, references: vec!["/work/repo/src/a b.rs".into()], images: Vec::new() };
    let frame = stage.driver.send(&message).unwrap().remove(0);
    assert_eq!(frame["params"]["prompt"][1], json!({"type":"resource_link","uri":"file:///work/repo/src/a%20b.rs","name":"a b.rs"}));
}

#[test]
fn one_turn_at_a_time_and_a_stop_returns_what_waited() {
    let mut stage = ready(PermissionMode::Ask, vec![], true);
    let first = stage.send("one");
    assert!(stage.driver.queues(&UserMessage { text: "two".into(), ..Default::default() }));
    assert!(stage.driver.send(&UserMessage { text: "two".into(), ..Default::default() }).is_err());
    assert!(stage.send("two").is_empty(), "held until the turn ends");
    assert_eq!(stage.driver.state().queue.follow_up, ["two"]);
    stage.input(result(&prompt_id(&first), json!({"stopReason":"end_turn"})));
    let next = stage.pump();
    assert_eq!(next[0]["params"]["prompt"][0]["text"], "two");
    assert!(stage.driver.state().queue.follow_up.is_empty());

    assert!(stage.send("three").is_empty());
    let _ = stage.driver.take_signals();
    stage.stop();
    assert!(stage.driver.take_signals().contains(&Signal::RestoreDraft("three".into())));
    assert!(stage.driver.state().queue.follow_up.is_empty());
}

#[test]
fn cancel_queued_message_by_identity_preserves_identical_neighbors_and_replays() {
    let mut stage = ready(PermissionMode::Ask, vec![], true);
    let first = stage.send("active");
    for text in ["same", "second", "same", "last"] {
        assert!(stage.send(text).is_empty());
    }
    let ids = stage.driver.cancelable_follow_ups();
    assert_eq!(ids.len(), 4);
    stage.record(Record::CancelQueued { at: 11, id: ids[2] });
    stage.record(Record::CancelQueued { at: 12, id: ids[2] });
    assert_eq!(stage.driver.cancelable_follow_ups(), [ids[0], ids[1], ids[3]]);
    assert_eq!(stage.driver.state().queue.follow_up, ["same", "second", "last"]);
    let mut prompt = first;
    for expected in ["same", "second", "last"] {
        stage.input(result(&prompt_id(&prompt), json!({"stopReason":"end_turn"})));
        prompt = stage.pump();
        assert_eq!(prompt[0]["params"]["prompt"][0]["text"], expected);
    }
    stage.input(result(&prompt_id(&prompt), json!({"stopReason":"end_turn"})));
    assert!(stage.pump().is_empty());
    let replay = stage.replay(&OPENCODE_DIALECT, None, PermissionMode::Ask);
    assert_eq!(replay.items(), stage.driver.items());
    assert_eq!(replay.state().queue, stage.driver.state().queue);
}

#[test]
fn a_stop_cancels_waiting_requests_first_and_survives_a_kill() {
    let mut stage = ready(PermissionMode::Ask, vec![], true);
    let prompt = stage.send("run it");
    stage.input(update(SESSION, json!({"sessionUpdate":"tool_call","toolCallId":"t1","kind":"execute","title":"ls","rawInput":{"command":"ls"},"status":"pending"})));
    stage.input(json!({"jsonrpc":"2.0","id":7,"method":"session/request_permission","params":{"sessionId":SESSION,
        "toolCall":{"toolCallId":"t1"},"options":[{"optionId":"y","kind":"allow_once","name":"Yes"},{"optionId":"n","kind":"reject_once","name":"No"}]}}));
    assert_eq!(stage.driver.activity(), Activity::Waiting);
    let frames = stage.stop();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0], json!({"jsonrpc":"2.0","id":7,"result":{"outcome":{"outcome":"cancelled"}}}));
    assert_eq!(frames[1]["method"], "session/cancel");
    assert!(frames[1].get("id").is_none());
    assert!(stage.driver.interrupt().is_empty(), "cancel goes once");
    let tool = stage.driver.items().iter().find_map(|item| match &item.kind {
        ItemKind::Tool(tool) => Some(tool.clone()),
        _ => None,
    });
    assert_eq!(tool.unwrap().approval, Some(ApprovalOutcome::Cancelled));
    // The agent never answers the prompt: the host ends the process after its grace.
    stage.record(Record::Exit { at: 20, code: None, stderr: String::new() });
    assert_eq!(stage.driver.activity(), Activity::Idle);
    assert!(notices(&stage).is_empty(), "a stop the user asked for is not an error");
    assert!(!stage.driver.ready());
    let _ = prompt;
    let rebuilt = stage.replay(&PLAIN, None, PermissionMode::Ask);
    assert_eq!(rebuilt.items(), stage.driver.items());
}

#[test]
fn an_agent_that_dies_mid_turn_is_reported() {
    let mut stage = ready(PermissionMode::Ask, vec![], true);
    stage.send("one");
    stage.input(update(SESSION, json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"par"}})));
    stage.record(Record::Exit { at: 20, code: Some(1), stderr: "boom".into() });
    assert_eq!(stage.driver.activity(), Activity::Idle);
    assert!(notices(&stage).iter().any(|text| text.contains("回复完成前退出")));
    assert!(matches!(stage.driver.items()[1].kind, ItemKind::Assistant { streaming: false, .. }));
    let rebuilt = stage.replay(&PLAIN, None, PermissionMode::Ask);
    assert_eq!(rebuilt.items(), stage.driver.items());
}

#[test]
fn unknown_updates_are_noted_once_and_skipped() {
    let mut stage = ready(PermissionMode::Ask, vec![], true);
    stage.input(update(SESSION, json!({"sessionUpdate":"brand_new_thing","x":1})));
    stage.input(update(SESSION, json!({"sessionUpdate":"brand_new_thing","x":2})));
    let notes = notices(&stage);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].contains("brand_new_thing"));
    let rebuilt = stage.replay(&PLAIN, None, PermissionMode::Ask);
    assert_eq!(rebuilt.items(), stage.driver.items());
}

#[test]
fn a_plan_is_replaced_whole() {
    let mut stage = ready(PermissionMode::Ask, vec![], true);
    let sent = stage.send("plan it");
    let plan = |entries: Value| update(SESSION, json!({"sessionUpdate":"plan","entries":entries}));
    stage.input(plan(json!([{"content":"读代码","status":"in_progress","priority":"high"},{"content":"改代码","status":"pending","priority":"medium"}])));
    stage.input(plan(json!([{"content":"读代码","status":"completed","priority":"high"},{"content":"改代码","status":"in_progress","priority":"medium"}])));
    let todos: Vec<_> = stage
        .driver
        .items()
        .iter()
        .filter_map(|item| match &item.kind {
            ItemKind::Todos(todos) => Some(todos.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(todos.len(), 1);
    assert_eq!(todos[0][0].status, TodoStatus::Done);
    assert_eq!(todos[0][1].status, TodoStatus::InProgress);
    stage.input(result(&prompt_id(&sent), json!({"stopReason":"end_turn"})));
    let rebuilt = stage.replay(&PLAIN, None, PermissionMode::Ask);
    assert_eq!(rebuilt.items(), stage.driver.items());
}

#[test]
fn read_only_without_a_native_mode_is_held_in_ask_and_refuses_writes() {
    let mut stage = ready(PermissionMode::ReadOnly, vec![], true);
    assert!(stage.log.iter().all(|record| !matches!(record, Record::Out { frame, .. } if frame["params"]["value"] == "yolo")));
    let sent = stage.send("edit it");
    stage.input(update(SESSION, json!({"sessionUpdate":"tool_call","toolCallId":"e1","kind":"edit","title":"a.rs",
        "locations":[{"path":"/work/repo/a.rs"}],"content":[{"type":"diff","path":"/work/repo/a.rs","oldText":"a","newText":"b"}],"status":"pending"})));
    stage.input(json!({"jsonrpc":"2.0","id":3,"method":"session/request_permission","params":{"sessionId":SESSION,
        "toolCall":{"toolCallId":"e1"},"options":[{"optionId":"ok","kind":"allow_once","name":"Yes"},{"optionId":"no","kind":"reject_once","name":"No"}]}}));
    assert_eq!(stage.driver.activity(), Activity::Running, "the user is not asked");
    let refused = stage.pump();
    assert_eq!(refused, [json!({"jsonrpc":"2.0","id":3,"result":{"outcome":{"outcome":"selected","optionId":"no"}}})]);
    let tool = stage.driver.items().iter().find_map(|item| match &item.kind {
        ItemKind::Tool(tool) => Some(tool.clone()),
        _ => None,
    });
    let tool = tool.unwrap();
    assert_eq!(tool.status, ToolStatus::Denied);
    assert_eq!(tool.name, "edit");
    assert_eq!(tool.diffs.len(), 1);
    assert!(stage.pump().is_empty(), "answered once");
    // A command is still the user's to decide.
    stage.input(update(SESSION, json!({"sessionUpdate":"tool_call","toolCallId":"x1","kind":"execute","title":"ls","rawInput":{"command":"ls"},"status":"pending"})));
    stage.input(json!({"jsonrpc":"2.0","id":4,"method":"session/request_permission","params":{"sessionId":SESSION,
        "toolCall":{"toolCallId":"x1"},"options":[{"optionId":"ok","kind":"allow_once","name":"Yes"}]}}));
    assert_eq!(stage.driver.activity(), Activity::Waiting);
    // Without a reject_once option, declining cancels.
    let frames = stage.answer("4", Answer::Approval { choice: ApprovalChoice::Deny, edited: None, reason: String::new() });
    assert_eq!(frames[0]["result"]["outcome"], json!({"outcome":"cancelled"}));
    stage.input(result(&prompt_id(&sent), json!({"stopReason":"cancelled"})));
    let rebuilt = stage.replay(&PLAIN, None, PermissionMode::ReadOnly);
    assert_eq!(rebuilt.items(), stage.driver.items());
}

#[test]
fn approvals_offer_only_what_the_agent_gave() {
    let mut stage = ready(PermissionMode::Ask, vec![], true);
    stage.send("go");
    stage.input(json!({"jsonrpc":"2.0","id":"r1","method":"session/request_permission","params":{"sessionId":SESSION,
        "toolCall":{"toolCallId":"t9","kind":"execute","title":"rm -rf build","rawInput":{"command":"rm -rf build"}},
        "options":[{"optionId":"once","kind":"allow_once","name":"Once"},{"optionId":"never","kind":"reject_always","name":"Never"}]}}));
    let prompt = stage.driver.items().iter().find_map(|item| match &item.kind {
        ItemKind::Tool(tool) => tool.approval_prompt.clone(),
        _ => None,
    });
    let prompt = prompt.unwrap();
    assert_eq!(prompt.choices, [ApprovalChoice::Allow, ApprovalChoice::Deny]);
    assert_eq!(prompt.target, "rm -rf build");
    let key = "\"r1\"";
    assert!(
        stage.driver.respond(key, &Answer::Approval { choice: ApprovalChoice::AllowForSession, edited: None, reason: String::new() }).is_err()
    );
    assert!(stage.driver.respond(key, &Answer::Approval { choice: ApprovalChoice::Allow, edited: Some("ls".into()), reason: String::new() }).is_err());
    let frames = stage.answer(key, Answer::Approval { choice: ApprovalChoice::Allow, edited: None, reason: String::new() });
    assert_eq!(frames[0], json!({"jsonrpc":"2.0","id":"r1","result":{"outcome":{"outcome":"selected","optionId":"once"}}}));
    assert_eq!(stage.driver.activity(), Activity::Running);
}

#[test]
fn requests_dolina_did_not_offer_are_refused() {
    let mut stage = ready(PermissionMode::Ask, vec![], true);
    stage.input(json!({"jsonrpc":"2.0","id":11,"method":"fs/read_text_file","params":{"sessionId":SESSION,"path":"/etc/hosts"}}));
    let frames = stage.pump();
    assert_eq!(frames[0]["error"]["code"], -32601);
    assert!(stage.pump().is_empty());
    assert!(notices(&stage)[0].contains("fs/read_text_file"));
}

#[test]
fn options_switch_through_config_and_a_failure_restores_the_old_value() {
    let mut stage = ready(PermissionMode::Ask, vec![], true);
    assert_eq!(stage.driver.state().model.as_ref().unwrap().id, "p/one");
    assert_eq!(stage.driver.state().model.as_ref().unwrap().name, "One");
    let two = agent_core::ModelInfo { id: "p/two".into(), provider: "plain".into(), ..Default::default() };
    let frames = stage.driver.set_option(&ChatOption::Model(two.clone())).unwrap();
    stage.record(Record::Setting { at: 5, option: ChatOption::Model(two) });
    stage.write(frames.clone());
    assert_eq!(stage.driver.state().model.as_ref().unwrap().id, "p/two");
    stage.input(json!({"jsonrpc":"2.0","id":frames[0]["id"],"error":{"code":-32602,"message":"no such model"}}));
    assert_eq!(stage.driver.state().model.as_ref().unwrap().id, "p/one");
    assert!(notices(&stage).iter().any(|text| text.contains("no such model")));
    assert!(stage.pump().is_empty(), "a failed switch is not retried");

    let frames = stage.driver.set_option(&ChatOption::Effort(agent_core::Effort::High)).unwrap();
    assert_eq!(frames[0]["params"], json!({"sessionId":SESSION,"configId":"effort","value":"high"}));
    assert!(stage.driver.set_option(&ChatOption::Effort(agent_core::Effort::Max)).is_err());
}

#[test]
fn a_mode_the_agent_refuses_at_start_stops_the_start() {
    let mut stage = Stage::new(&PLAIN, None, PermissionMode::Bypass);
    let init = launch(&mut stage, None, vec![]);
    stage.input(result(&init["id"], capabilities(true, true, true)));
    let open = stage.pump();
    stage.input(result(&open[0]["id"], json!({"sessionId":SESSION,"configOptions":config("default")})));
    let switch = stage.pump();
    assert_eq!(switch[0]["params"]["value"], "yolo");
    assert!(!stage.driver.ready(), "no message goes before the mode is set");
    stage.input(json!({"jsonrpc":"2.0","id":switch[0]["id"],"error":{"code":-32602,"message":"nope"}}));
    assert!(stage.driver.startup_error().unwrap().contains("权限模式"));
    assert!(!stage.driver.ready());
}

#[test]
fn provider_retries_show_as_one_notice_per_turn() {
    let mut stage = Stage::new(&OPENCODE_DIALECT, None, PermissionMode::AcceptEdits);
    let init = launch(&mut stage, None, vec![]);
    stage.input(result(&init["id"], capabilities(true, true, true)));
    let open = stage.pump();
    let config = json!([{"id":"mode","category":"mode","currentValue":"dolina-auto","options":[{"value":"dolina-auto","name":"Auto"}]}]);
    stage.input(result(&open[0]["id"], json!({"sessionId":"ses_x","configOptions":config})));
    assert!(stage.driver.ready());
    stage.send("hi");
    for attempt in 1..=3 {
        stage.input(update("ses_x", json!({"sessionUpdate":"session_info_update","_meta":{"opencode/retry":{"attempt":attempt,"error":{"message":"connect ECONNREFUSED"}}}})));
    }
    let notes: Vec<_> = stage
        .driver
        .items()
        .iter()
        .filter_map(|item| match &item.kind {
            ItemKind::Notice { level: Level::Warning, text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].contains("第 3 次"));
}

#[test]
fn reopening_a_completed_member_in_a_read_only_viewer_does_not_invent_a_stop() {
    let mut stage = ready(PermissionMode::Bypass, vec![], true);
    stage.log.clear(); // Member journals begin at the prompt, after setup.
    let sent = stage.send("look around");
    stage.input(update(SESSION, json!({"sessionUpdate":"config_option_update","configOptions":config("yolo")})));
    stage.input(result(&prompt_id(&sent), json!({"stopReason":"end_turn"})));
    let rebuilt = stage.replay(&PLAIN, None, PermissionMode::ReadOnly);
    assert_eq!(rebuilt.items(), stage.driver.items());
}

#[test]
fn a_read_only_turn_the_agent_switches_out_of_is_stopped() {
    let mut stage = ready(PermissionMode::ReadOnly, vec![], true);
    let sent = stage.send("look around");
    assert!(stage.pump().is_empty());
    stage.input(update(SESSION, json!({"sessionUpdate":"config_option_update","configOptions":config("yolo")})));
    let frames = stage.pump();
    assert!(frames.iter().any(|frame| frame["method"] == "session/cancel"), "{frames:?}");
    let back = frames.iter().find(|frame| frame["method"] == "session/set_config_option").expect("mode restored");
    assert_eq!(back["params"]["value"], "default");
    assert!(notices(&stage).iter().any(|text| text.contains("权限模式")));
    assert!(stage.pump().iter().all(|frame| frame["method"] != "session/cancel"), "cancelled once");
    stage.input(result(&back["id"], json!({"configOptions":config("default")})));
    stage.input(result(&prompt_id(&sent), json!({"stopReason":"cancelled"})));
    assert_eq!(stage.driver.activity(), Activity::Idle);
    let rebuilt = stage.replay(&PLAIN, None, PermissionMode::ReadOnly);
    assert_eq!(rebuilt.items(), stage.driver.items());
}

#[test]
fn opencode_reasserts_the_provider_on_resume_even_if_advertised_as_current() {
    let mut stage = Stage::new(&OPENCODE_DIALECT, Some(SESSION), PermissionMode::AcceptEdits);
    stage.driver.configure_extensions(&agent_core::ExtensionSet {
        model_injection: Some(agent_core::ModelInjection {
            provider_id: "p".into(), model_id: "one".into(), providers: vec![],
        }),
        ..Default::default()
    });
    let init = launch(&mut stage, Some(SESSION), vec![]);
    stage.input(result(&init["id"], capabilities(true, true, false)));
    let resume = stage.pump();
    assert_eq!(resume[0]["method"], "session/resume");
    let options = json!({"configOptions": config("dolina-auto")});
    stage.input(result(&resume[0]["id"], options.clone()));
    let selection = stage.pump();
    assert_eq!(selection.len(), 1);
    assert_eq!(selection[0]["method"], "session/set_config_option");
    assert_eq!(selection[0]["params"]["value"], "p/one");
    assert!(!stage.driver.ready());
    assert!(stage.pump().is_empty());
    stage.input(result(&selection[0]["id"], options));
    assert!(stage.driver.ready());
    assert!(stage.pump().is_empty());
}
