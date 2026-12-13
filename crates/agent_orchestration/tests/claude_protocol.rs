//! Deterministic stream-json replays. No subprocess, configuration or model.
mod common;
use agent_orchestration::{StreamError::*, *};
use serde_json::{Value, json};
use std::time::Duration;

const KEY: &str = "connection";
const SESSION: &str = "43a19886-f754-42e2-b50f-771f610d9e52";
const MODEL: &str = "claude-loopback";

fn init() -> Value {
    json!({"type":"system","subtype":"init","session_id":SESSION,"model":MODEL,
        "tools":[],"mcp_servers":[],"additional_directories":[],"permissionMode":"dontAsk"})
}

fn event(e: Value) -> Value {
    json!({"type":"stream_event","event":e,"api_message_id":"msg_1","session_id":SESSION,
        "parent_tool_use_id":null})
}

fn assistant() -> Value {
    json!({"type":"assistant","session_id":SESSION,"parent_tool_use_id":null,
        "message":{"id":"msg_1","model":MODEL,"role":"assistant","stop_reason":null,
          "content":[{"type":"text","text":"ok73"}]}})
}

fn done() -> Value {
    json!({"type":"result","subtype":"success","session_id":SESSION,"num_turns":1,
        "terminal_reason":"completed","stop_reason":"end_turn","is_error":false,
        "begun_message_ids":["msg_1"],"permission_denials":[],"result":"ok73"})
}

fn ack() -> Value {
    json!({"type":"control_response","response":{"request_id":"stop","subtype":"success",
          "response":{"still_queued":[]}}})
}

fn aborted() -> Value {
    json!({"type":"result","session_id":SESSION,"num_turns":2,"subtype":"error_during_execution",
         "terminal_reason":"aborted_streaming","begun_message_ids":["msg_1"],
         "stop_reason":null,"is_error":true,"errors":["private diagnostic"]})
}

fn user_marker() -> Value {
    json!({"type":"user","session_id":SESSION,"message":{"role":"user","content":[
        {"type":"text","text":"[Request interrupted by user]"}]}})
}

fn pending(stream: &mut Stream, frame: Value) {
    assert_eq!(stream.accept(KEY, &frame), Ok(None));
}

fn initialized() -> Stream {
    let mut s = Stream::claude(KEY, SESSION, MODEL).unwrap();
    pending(&mut s, init());
    s
}

fn streaming() -> Stream {
    let mut s = initialized();
    pending(
        &mut s,
        event(json!({"type":"message_start","message":{
        "id":"msg_1","model":MODEL,"role":"assistant","content":[]}})),
    );
    pending(
        &mut s,
        event(json!({"type":"content_block_start","index":0,
        "content_block":{"type":"text","text":""}})),
    );
    pending(
        &mut s,
        event(json!({"type":"content_block_delta","index":0,
        "delta":{"type":"text_delta","text":"ok"}})),
    );
    s
}

#[test]
fn partial_stream_needs_a_matching_answer_and_final_result_once() {
    let mut s = streaming();
    pending(
        &mut s,
        event(json!({"type":"content_block_delta","index":0,
        "delta":{"type":"text_delta","text":"73"}})),
    );
    pending(&mut s, assistant());
    pending(
        &mut s,
        event(json!({"type":"content_block_stop","index":0})),
    );
    pending(
        &mut s,
        event(json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}})),
    );
    pending(&mut s, event(json!({"type":"message_stop"})));
    assert_eq!(
        s.accept(KEY, &done()),
        Ok(Some(Completion::Success("ok73".into())))
    );
    pending(&mut s, done());
    assert_eq!(s.exited(KEY), Ok(None));
}

#[test]
fn interrupted_process_or_delta_alone_never_proves_success() {
    let mut s = streaming();
    assert_eq!(s.exited(KEY), Ok(Some(Completion::Unknown)));
    pending(&mut s, done());
    let mut s = streaming();
    pending(&mut s, assistant());
    assert_eq!(s.accept(KEY, &done()), Err(Protocol));
    let mut s = initialized();
    pending(&mut s, assistant());
    assert_eq!(s.exited(KEY), Ok(Some(Completion::Unknown)));
}

#[test]
fn wrong_session_model_message_or_connection_cannot_replace_the_binding() {
    assert!(matches!(Stream::claude(KEY, "bad", MODEL), Err(Binding)));
    let mut s = streaming();
    assert_eq!(s.accept("stale", &assistant()), Err(Foreign));
    for (mut frame, pointer) in [
        (assistant(), "/session_id"),
        (assistant(), "/message/id"),
        (done(), "/begun_message_ids/0"),
        (event(json!({"type":"message_stop"})), "/api_message_id"),
    ] {
        *frame.pointer_mut(pointer).unwrap() = json!("other");
        assert_eq!(s.accept(KEY, &frame), Err(Foreign));
    }
    pending(&mut s, assistant());
    pending(&mut s, event(json!({"type":"message_stop"})));
    assert_eq!(
        s.accept(KEY, &done()),
        Ok(Some(Completion::Success("ok73".into())))
    );
    let mut wrong = assistant();
    wrong["message"]["model"] = json!("other");
    assert_eq!(initialized().accept(KEY, &wrong), Err(Protocol));
}

#[test]
fn tool_requests_subagents_and_nested_messages_poison_the_turn() {
    let mut tool = assistant();
    tool["message"]["content"][0]["type"] = json!("tool_use");
    let mut nested = assistant();
    nested["parent_tool_use_id"] = json!("child");
    let mut refused = done();
    refused["permission_denials"] = json!([{"tool_name":"test"}]);
    for frame in [
        tool,
        nested,
        refused,
        user_marker(),
        json!({"type":"control_request","request_id":"approval","request":{"subtype":"can_use_tool"}}),
        json!({"type":"system","session_id":SESSION,"subtype":"task_started"}),
        event(json!({"type":"content_block_start","content_block":{"type":"tool_use"}})),
        event(json!({"type":"content_block_delta","delta":{"type":"input_json_delta"}})),
        event(json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}})),
    ] {
        let mut s = streaming();
        assert_eq!(s.accept(KEY, &frame), Err(UnexpectedAction));
        assert_eq!(s.accept(KEY, &done()), Err(Protocol));
        assert_eq!(s.exited(KEY), Ok(Some(Completion::Unknown)));
    }
}

#[test]
fn result_must_match_final_text_and_not_reach_a_limit_or_second_turn() {
    let mut s = initialized();
    let mut thinking = assistant();
    thinking["message"]["content"] = json!([{"type":"thinking","thinking":"private"}]);
    pending(&mut s, thinking);
    pending(&mut s, assistant());
    assert_eq!(
        s.accept(KEY, &done()),
        Ok(Some(Completion::Success("ok73".into())))
    );
    for (name, bad) in [
        ("result", json!("different")),
        ("stop_reason", json!("max_tokens")),
        ("num_turns", json!(2)),
        ("is_error", json!(true)),
        ("terminal_reason", json!("failed")),
    ] {
        let mut s = initialized();
        pending(&mut s, assistant());
        let mut frame = done();
        frame[name] = bad;
        assert!(s.accept(KEY, &frame).is_err());
        assert_eq!(s.exited(KEY), Ok(Some(Completion::Unknown)));
    }
}

fn stopping() -> Stream {
    let mut s = streaming();
    s.interrupt(json!("stop")).unwrap();
    let mut partial = assistant();
    partial["aborted"] = json!(true);
    partial["message"]["content"][0]["text"] = json!("ok");
    pending(&mut s, partial);
    pending(&mut s, user_marker());
    pending(
        &mut s,
        event(json!({"type":"content_block_stop","index":0})),
    );
    pending(
        &mut s,
        event(json!({"type":"message_delta","delta":{"stop_reason":null}})),
    );
    pending(&mut s, event(json!({"type":"message_stop"})));
    s
}

#[test]
fn a_registered_interrupt_needs_matching_ack_and_aborted_result_in_either_order() {
    for (a, b) in [(ack(), aborted()), (aborted(), ack())] {
        let mut s = stopping();
        let mut other = ack();
        other["response"]["request_id"] = json!("other");
        assert_eq!(s.accept(KEY, &other), Err(Foreign));
        pending(&mut s, a);
        assert_eq!(s.accept(KEY, &b), Ok(Some(Completion::Interrupted)));
        assert_eq!(s.exited(KEY), Ok(None));
    }
}

#[test]
fn refused_lost_or_ambiguous_abort_keeps_uncertainty() {
    let mut wrong = ack();
    wrong["response"]["subtype"] = json!("error");
    let mut s = stopping();
    assert_eq!(s.accept(KEY, &wrong), Err(Rejected));
    assert_eq!(s.exited(KEY), Ok(Some(Completion::Unknown)));
    for frame in [ack(), aborted()] {
        let mut s = stopping();
        pending(&mut s, frame);
        assert_eq!(s.exited(KEY), Ok(Some(Completion::Unknown)));
    }
    let mut s = stopping();
    pending(&mut s, ack());
    let mut error = aborted();
    error["terminal_reason"] = json!("other_error");
    assert_eq!(s.accept(KEY, &error), Ok(Some(Completion::Unknown)));
    let mut s = initialized();
    s.interrupt(json!("stop")).unwrap();
    pending(&mut s, ack());
    pending(&mut s, assistant());
    assert_eq!(s.accept(KEY, &done()), Ok(Some(Completion::Unknown)));
}

#[test]
fn ordinary_execution_errors_never_export_provider_diagnostics() {
    let mut s = initialized();
    pending(&mut s, assistant());
    let mut error = aborted();
    error["terminal_reason"] = json!("error");
    error["num_turns"] = json!(1);
    assert_eq!(
        s.accept(KEY, &error),
        Ok(Some(Completion::Failed("Claude Code turn failed".into())))
    );
}

struct Worker<'a> {
    caps: Capabilities,
    events: std::vec::IntoIter<WorkerEvent>,
    permitted: &'a mut bool,
}

impl ManagedWorker for Worker<'_> {
    fn capabilities(&self) -> Result<Capabilities> {
        Ok(self.caps.clone())
    }
    fn start(&mut self, _: &str, request: &Request) -> Result<()> {
        assert_eq!(request.engine, Engine::Claude);
        Ok(())
    }
    fn poll(&mut self, _: Duration) -> Result<WorkerEvent> {
        self.events.next().ok_or(Error::State)
    }
    fn permit(&mut self) -> Result<()> {
        *self.permitted = true;
        Ok(())
    }
    fn interrupt(&mut self) -> Result<()> {
        Ok(())
    }
}

fn reserve(db: &mut Store, access: Access) -> Result<(Owner, Context, Dispatch)> {
    let (owner, mut plan, mut ctx) = common::setup();
    plan.workflow.tasks.truncate(1);
    plan.workflow.finish.after = vec!["check-req".into()];
    plan.agents[0].engine = Engine::Claude;
    let (grant, caps) = ctx.routes.get_mut("req-reviewer").unwrap();
    grant.engine = Engine::Claude;
    grant.model = MODEL.into();
    caps.engine = Engine::Claude;
    caps.model = MODEL.into();
    if access == Access::ReadOnly {
        plan.agents[0].access = access;
        plan.agents[0].tools = vec![Tool::Read];
        grant.access = access;
        grant.scope = Some("snapshot".into());
        grant.tools.insert(Tool::Read);
        caps.tools.insert(Tool::Read);
        caps.boundary = Boundary::ReadOnly {
            scope: "snapshot".into(),
        };
    }
    let id = db.start(&owner, "review", &plan, &ctx, 1)?;
    let job = db.claim(&owner, id, &ctx, 2)?.pop().unwrap();
    Ok((owner, ctx, job))
}

#[test]
fn supervisor_confirms_native_init_before_releasing_the_relay() -> Result<()> {
    use WorkerEvent::*;
    for case in [
        "missing",
        "tools",
        "model",
        "session",
        "mcp_servers",
        "additional_directories",
        "permissionMode",
        "missing:tools",
        "missing:permissionMode",
        "missing:mcp_servers",
        "early-assistant",
        "valid",
    ] {
        let mut db = Store::memory()?;
        let (owner, ctx, job) = reserve(&mut db, Access::InputOnly)?;
        let id = job.ticket.run();
        let mut events = vec![Claude {
            session: SESSION.into(),
        }];
        if case != "missing" {
            let mut native = init();
            match case {
                "tools" | "mcp_servers" | "additional_directories" => {
                    native[case] = json!(["unapproved"])
                }
                "model" | "permissionMode" => native[case] = json!("other"),
                key if key.starts_with("missing:") => {
                    native
                        .as_object_mut()
                        .unwrap()
                        .remove(key.strip_prefix("missing:").unwrap());
                }
                "session" => native["session_id"] = json!("other"),
                _ => {}
            }
            events.push(Frame(native));
        }
        if case == "early-assistant" {
            events.push(Frame(assistant()));
        }
        events.extend([Forward, Frame(assistant()), Frame(done()), Exited]);
        let mut permitted = false;
        let worker = Worker {
            caps: ctx.routes["req-reviewer"].1.clone(),
            events: events.into_iter(),
            permitted: &mut permitted,
        };
        let result = db.supervise(&owner, job, &ctx, worker, || 3);
        let snapshot = db.snapshot(&owner, id)?;
        let task = &snapshot.tasks[0];
        assert!(
            matches!(&task.current().unwrap().binding,Some(NativeTurn::Claude{session}) if session==SESSION)
        );
        if case == "valid" {
            result?;
            assert!(permitted);
            assert_eq!(task.state, State::Succeeded);
            assert_eq!(
                db.inbox(&owner, id, 0)?[0].entries[0].output.as_deref(),
                Some("ok73")
            );
        } else {
            assert!(!permitted);
            assert!(result.is_err());
            assert_eq!(task.state, State::Uncertain);
            assert_eq!(db.available()?.claude, Limits::default().claude - 1);
            assert!(db.inbox(&owner, id, 0)?.is_empty());
        }
    }
    Ok(())
}

#[test]
fn claude_text_transport_refuses_a_read_capable_role_before_start() -> Result<()> {
    let mut db = Store::memory()?;
    let (owner, ctx, job) = reserve(&mut db, Access::ReadOnly)?;
    let run = job.ticket.run();
    let mut permitted = false;
    let worker = Worker {
        caps: ctx.routes["req-reviewer"].1.clone(),
        events: vec![].into_iter(),
        permitted: &mut permitted,
    };
    assert!(matches!(
        db.supervise(&owner, job, &ctx, worker, || 3),
        Err(Error::Unauthorized)
    ));
    assert!(!permitted);
    assert!(
        db.snapshot(&owner, run)?.tasks[0]
            .current()
            .unwrap()
            .native
            .is_none()
    );
    assert_eq!(db.available()?, Limits::default());
    Ok(())
}
