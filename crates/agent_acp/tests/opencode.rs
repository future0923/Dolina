//! Recorded OpenCode sessions, replayed frame by frame through the driver.

mod common;

use agent_acp::OPENCODE_DIALECT;
use agent_core::{
    Activity, Answer, ApprovalOutcome, ChatDriver, ChatOption, ItemKind, PermissionMode, Record, ToolKind, ToolStatus,
    UserMessage,
};
use common::{Stage, read_fixture};

/// Play a recording: every frame Dolina sent must be one the driver asks for at that point.
fn play(name: &str, resume: Option<&str>, mode: PermissionMode) -> (Stage, Vec<Record>) {
    let records = read_fixture(name);
    let mut stage = Stage::new(&OPENCODE_DIALECT, resume, mode);
    let mut answer: Option<(String, Answer)> = None;
    for record in records.iter().cloned() {
        if let Record::Out { frame, .. } = &record {
            let driver = &stage.driver;
            let mut expected = driver.due();
            expected.extend(driver.interrupt());
            if let Some((request, answer)) = &answer {
                expected.extend(driver.respond(request, answer).unwrap_or_default());
            }
            if frame["method"] == "session/prompt" {
                let text = frame["params"]["prompt"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|block| block["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                expected.extend(driver.send(&UserMessage { text, follow_up: false, references: vec![], images: Vec::new() }).unwrap_or_default());
            }
            let mut comparable = frame.clone();
            // These recordings predate the client's additive compaction capability.
            // Compare the current handshake plus that one documented addition,
            // without changing old inbound events or skipping RPC assertions.
            if comparable["method"] == "initialize"
                && comparable.pointer("/params/clientCapabilities/session").is_none()
            {
                comparable["params"]["clientCapabilities"]["session"] = serde_json::json!({"compaction": {}});
            }
            assert!(expected.contains(&comparable), "{name}: the driver did not ask for {comparable}\nit asked for {expected:#?}");
        }
        if let Record::Answer { request_id, answer: given, .. } = &record {
            answer = Some((request_id.clone(), given.clone()));
        }
        if let Record::Setting { option, .. } = &record {
            assert!(stage.driver.set_option(option).is_ok(), "{name}: {option:?}");
        }
        stage.record(record);
    }
    (stage, records)
}

fn assert_replays(name: &str, stage: &Stage, resume: Option<&str>, mode: PermissionMode) {
    let rebuilt = stage.replay(&OPENCODE_DIALECT, resume, mode);
    assert_eq!(rebuilt.items(), stage.driver.items(), "{name}: replay differs from the live stage");
    let (live, again) = (stage.driver.state(), rebuilt.state());
    assert_eq!(again.title, live.title);
    assert_eq!(again.last_turn, live.last_turn);
    assert_eq!(again.stats, live.stats);
    assert_eq!(again.model, live.model);
    assert_eq!(again.mode, live.mode);
    assert!(!rebuilt.ready());
}

fn kinds(stage: &Stage) -> Vec<&'static str> {
    stage
        .driver
        .items()
        .iter()
        .map(|item| match &item.kind {
            ItemKind::User { .. } => "user",
            ItemKind::Assistant { .. } => "assistant",
            ItemKind::Reasoning { .. } => "reasoning",
            ItemKind::Tool(_) => "tool",
            ItemKind::Question(_) => "question",
            ItemKind::Todos(_) => "todos",
            ItemKind::Notice { .. } => "notice",
        })
        .collect()
}

fn tools(stage: &Stage) -> Vec<&agent_core::Tool> {
    stage
        .driver
        .items()
        .iter()
        .filter_map(|item| match &item.kind {
            ItemKind::Tool(tool) => Some(tool),
            _ => None,
        })
        .collect()
}

const SESSION: &str = "ses_0001";

#[test]
fn a_new_session_streams_thinks_asks_and_queues_the_next_message() {
    let (stage, records) = play("opencode-session.jsonl", None, PermissionMode::AcceptEdits);
    let out = |method: &str| {
        records.iter().filter(|record| matches!(record, Record::Out { frame, .. } if frame["method"] == method)).count()
    };
    assert_eq!(out("initialize"), 1);
    assert_eq!(out("authenticate"), 1);
    assert_eq!(out("session/new"), 1);
    let initialize = records.iter().find_map(|record| match record {
        Record::Out { frame, .. } if frame["method"] == "initialize" => Some(frame.clone()),
        _ => None,
    });
    let capabilities = &initialize.unwrap()["params"]["clientCapabilities"];
    assert_eq!(capabilities["fs"]["readTextFile"], false);
    assert_eq!(capabilities["fs"]["writeTextFile"], false);
    assert_eq!(capabilities["terminal"], false);
    assert_eq!(
        kinds(&stage),
        ["user", "reasoning", "assistant", "tool", "assistant", "user", "assistant", "user", "assistant", "tool", "assistant"]
    );
    let tools = tools(&stage);
    assert_eq!(tools[0].name, "bash");
    assert_eq!(tools[0].kind, Some(ToolKind::Execute));
    assert_eq!(tools[0].input["command"], "echo hello from pi && pwd");
    assert_eq!(tools[0].status, ToolStatus::Done);
    assert_eq!(tools[0].approval, Some(ApprovalOutcome::Allowed { always: false, edited: None }));
    assert!(tools[0].output.contains("hello from pi"));
    assert_eq!(tools[1].name, "write");
    assert_eq!(tools[1].input["path"], "/work/repo/notes.md");
    assert_eq!(stage.driver.state().provider_session_id.as_deref(), Some(SESSION));
    assert_eq!(stage.driver.state().mode, PermissionMode::AcceptEdits);
    assert_eq!(stage.driver.state().model.as_ref().unwrap().id, "mock/mock");
    assert!(stage.driver.state().queue.follow_up.is_empty());
    assert!(stage.driver.state().commands.iter().any(|command| command.name == "init"));
    assert!(stage.driver.state().stats.as_ref().unwrap().context_usage.as_ref().unwrap().context_window > 0);
    assert_eq!(stage.driver.activity(), Activity::Idle);
    assert_replays("opencode-session.jsonl", &stage, None, PermissionMode::AcceptEdits);
}

#[test]
fn a_refusal_ends_the_turn_and_its_reason_follows_as_the_next_message() {
    let (stage, records) = play("opencode-deny.jsonl", None, PermissionMode::AcceptEdits);
    let rejected = records.iter().any(|record| {
        matches!(record, Record::Out { frame, .. } if frame["result"]["outcome"]["optionId"] == "reject")
    });
    assert!(rejected, "the refusal answers with the agent's reject_once option");
    let tool = tools(&stage)[0].clone();
    assert_eq!(tool.status, ToolStatus::Denied);
    assert!(matches!(&tool.approval, Some(ApprovalOutcome::Denied { reason }) if reason.contains("不要运行命令")));
    let users: Vec<_> = stage
        .driver
        .items()
        .iter()
        .filter_map(|item| match &item.kind {
            ItemKind::User { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(users.len(), 2);
    assert!(users[1].contains("不要运行命令"));
    assert_replays("opencode-deny.jsonl", &stage, None, PermissionMode::AcceptEdits);
}

#[test]
fn a_stop_cancels_and_the_turn_ends_as_stopped() {
    let (stage, records) = play("opencode-cancel.jsonl", None, PermissionMode::AcceptEdits);
    assert!(records.iter().any(|record| matches!(record, Record::Out { frame, .. } if frame["method"] == "session/cancel")));
    assert!(matches!(stage.driver.items().last().unwrap().kind, ItemKind::Assistant { streaming: false, .. }));
    assert_eq!(stage.driver.activity(), Activity::Idle);
    assert!(!stage.driver.items().iter().any(|item| matches!(item.kind, ItemKind::Notice { .. })));
    assert_replays("opencode-cancel.jsonl", &stage, None, PermissionMode::AcceptEdits);
}

#[test]
fn resume_continues_without_replaying_history() {
    let (stage, records) = play("opencode-resume.jsonl", Some(SESSION), PermissionMode::AcceptEdits);
    assert!(records.iter().any(|record| matches!(record, Record::Out { frame, .. } if frame["method"] == "session/resume")));
    assert_eq!(kinds(&stage), ["user", "assistant"]);
    assert_eq!(stage.driver.state().provider_session_id.as_deref(), Some(SESSION));
    assert!(stage.driver.state().native_confirmed || !stage.driver.ready());
    assert_replays("opencode-resume.jsonl", &stage, Some(SESSION), PermissionMode::AcceptEdits);
}

#[test]
fn history_a_load_replays_stays_out_of_the_log_and_the_chat() {
    use agent_acp::AcpDialect;
    static LOADING: AcpDialect = AcpDialect {
        id: "opencode",
        name: "OpenCode",
        modes: &[
            (PermissionMode::ReadOnly, "dolina-readonly"),
            (PermissionMode::AcceptEdits, "dolina-auto"),
            (PermissionMode::Bypass, "dolina-bypass"),
        ],
        auth_method: Some("opencode-login"),
        prefer_resume: false,
        native_read_only: true,
        session_lost: |message| message.contains("session not found"),
        retry_meta: Some("opencode/retry"),
        denial_stops_turn: true,
    };
    let records = read_fixture("opencode-load.jsonl");
    let replayed = records
        .iter()
        .filter(|record| matches!(record, Record::In { frame, .. } if frame["method"] == "session/update"))
        .count();
    let mut stage = Stage::new(&LOADING, Some(SESSION), PermissionMode::AcceptEdits);
    for record in records {
        stage.record(record);
    }
    let logged = stage
        .log
        .iter()
        .filter(|record| matches!(record, Record::In { frame, .. } if frame["method"] == "session/update"))
        .count();
    assert!(replayed >= logged + 10, "the replayed history ({replayed} updates) must not reach the log ({logged})");
    assert_eq!(kinds(&stage), ["user", "assistant"]);
    let rebuilt = stage.replay(&LOADING, Some(SESSION), PermissionMode::AcceptEdits);
    assert_eq!(rebuilt.items(), stage.driver.items());
}

#[test]
fn a_session_opencode_no_longer_has_is_reported_and_not_replaced() {
    let (stage, records) = play("opencode-lost.jsonl", Some("ses_0001"), PermissionMode::AcceptEdits);
    assert!(!records.iter().any(|record| matches!(record, Record::Out { frame, .. } if frame["method"] == "session/new")));
    assert!(!records.iter().any(|record| matches!(record, Record::Out { frame, .. } if frame["method"] == "session/load")));
    assert!(stage.driver.startup_error().unwrap().contains("找不到原会话"));
    assert!(!stage.driver.state().native_confirmed);
}

#[test]
fn read_only_and_bypass_switch_to_dolinas_own_agents() {
    let (stage, records) = play("opencode-readonly.jsonl", None, PermissionMode::ReadOnly);
    assert!(records.iter().any(|record| matches!(record, Record::Out { frame, .. }
        if frame["params"]["configId"] == "mode" && frame["params"]["value"] == "dolina-readonly")));
    let tool = tools(&stage)[0];
    assert_eq!(tool.status, ToolStatus::Failed);
    assert!(!std::path::Path::new("/work/repo/notes.md").exists());
    assert_replays("opencode-readonly.jsonl", &stage, None, PermissionMode::ReadOnly);

    let (stage, records) = play("opencode-bypass.jsonl", None, PermissionMode::Bypass);
    assert!(records.iter().any(|record| matches!(record, Record::Out { frame, .. }
        if frame["params"]["configId"] == "mode" && frame["params"]["value"] == "dolina-bypass")));
    assert!(!records.iter().any(|record| matches!(record, Record::In { frame, .. } if frame["method"] == "session/request_permission")));
    assert_eq!(tools(&stage)[0].status, ToolStatus::Done);
    assert_replays("opencode-bypass.jsonl", &stage, None, PermissionMode::Bypass);
}

#[test]
fn additional_directories_go_into_the_session() {
    let (stage, records) = play("opencode-dirs.jsonl", None, PermissionMode::AcceptEdits);
    let new = records
        .iter()
        .find_map(|record| match record {
            Record::Out { frame, .. } if frame["method"] == "session/new" => Some(frame.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(new["params"]["additionalDirectories"][0], "/work/extra1");
    let prompt = records
        .iter()
        .find_map(|record| match record {
            Record::Out { frame, .. } if frame["method"] == "session/prompt" => Some(frame.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(prompt["params"]["prompt"].as_array().unwrap().len(), 1, "no directory note when the session has them");
    assert_replays("opencode-dirs.jsonl", &stage, None, PermissionMode::AcceptEdits);
}

#[test]
fn real_free_model_recordings_replay_the_same() {
    let (stage, _) = play("opencode-free.jsonl", None, PermissionMode::AcceptEdits);
    let tool = tools(&stage)[0];
    assert_eq!(tool.input["command"], "echo DOLINA_OK");
    assert!(tool.output.contains("DOLINA_OK"));
    assert!(matches!(tool.approval, Some(ApprovalOutcome::Allowed { .. })));
    assert_replays("opencode-free.jsonl", &stage, None, PermissionMode::AcceptEdits);

    let (stage, _) = play("opencode-free-resume.jsonl", Some(SESSION), PermissionMode::AcceptEdits);
    assert!(stage.driver.items().iter().any(|item| matches!(&item.kind, ItemKind::Assistant { text, .. } if text.contains("FALCON_AMBER_42"))));
    assert_replays("opencode-free-resume.jsonl", &stage, Some(SESSION), PermissionMode::AcceptEdits);

    let (stage, records) = play("opencode-free-stop.jsonl", Some(SESSION), PermissionMode::AcceptEdits);
    assert!(records.iter().any(|record| matches!(record, Record::In { frame, .. } if frame["result"]["stopReason"] == "cancelled")));
    assert_eq!(stage.driver.activity(), Activity::Idle);
    assert_replays("opencode-free-stop.jsonl", &stage, Some(SESSION), PermissionMode::AcceptEdits);
}

#[test]
fn options_belong_to_opencode() {
    let mut stage = Stage::new(&OPENCODE_DIALECT, None, PermissionMode::AcceptEdits);
    for record in read_fixture("opencode-session.jsonl") {
        if !matches!(record, Record::Exit { .. }) {
            stage.record(record);
        }
    }
    assert!(stage.driver.ready());
    let pi_model = agent_core::ModelInfo { id: "claude".into(), provider: "anthropic".into(), ..Default::default() };
    assert!(stage.driver.set_option(&ChatOption::Model(pi_model)).is_err());
    let unknown = agent_core::ModelInfo { id: "nope/nope".into(), provider: "opencode".into(), ..Default::default() };
    assert!(stage.driver.set_option(&ChatOption::Model(unknown)).is_err());
    assert!(stage.driver.set_option(&ChatOption::Mode(PermissionMode::Auto)).is_err());
    let ask = stage.driver.set_option(&ChatOption::Mode(PermissionMode::Ask)).unwrap();
    assert_eq!(ask[0]["params"]["value"], "dolina-ask");
    let frames = stage.driver.set_option(&ChatOption::Mode(PermissionMode::ReadOnly)).unwrap();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["method"], "session/set_config_option");
    assert_eq!(frames[0]["params"]["value"], "dolina-readonly");
    let free = agent_core::ModelInfo { id: "opencode/big-pickle".into(), provider: "opencode".into(), ..Default::default() };
    let frames = stage.driver.set_option(&ChatOption::Model(free)).unwrap();
    assert_eq!(frames[0]["params"], serde_json::json!({"sessionId":SESSION,"configId":"model","value":"opencode/big-pickle"}));
}

/// Dolina registers a conversation only on its first message, so the handshake is logged
/// outside it and the conversation's own log starts mid-session. Restoring must still show it.
#[test]
fn a_conversation_whose_log_starts_after_the_handshake_restores_whole() {
    for name in ["opencode-free.jsonl", "opencode-session.jsonl"] {
        let (stage, _) = play(name, None, PermissionMode::AcceptEdits);
        let first_prompt = stage
            .log
            .iter()
            .position(|record| matches!(record, Record::Out { frame, .. } if frame["method"] == "session/prompt"))
            .unwrap();
        let mut rebuilt = agent_acp::AcpDriver::new(
            &OPENCODE_DIALECT,
            agent_core::DriverOptions { title: None, resume: None, mode: PermissionMode::AcceptEdits },
        );
        rebuilt.restore(None, &[stage.log[first_prompt..].to_vec()]);
        assert_eq!(rebuilt.items(), stage.driver.items(), "{name}");
    }
}
