//! Turn attribution for isolated, tool-free workers. Give each attempt a fresh
//! connection identity supplied by the host, never a value from the model.
//! Deltas are progress only. Diagnostics from engines can include private data
//! and are deliberately omitted from the returned errors.
mod claude;

use claude::Claude;
use serde_json::Value;
use thiserror::Error;

#[derive(Clone, PartialEq, Eq)]
pub enum Completion {
    Success(String),
    Failed(String),
    /// An exited worker returned a response outside the requested contract.
    InvalidOutput,
    Interrupted,
    /// The host must reconcile the native turn before considering a retry.
    Unknown,
}

impl std::fmt::Debug for Completion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Success(_) => "Success(..)",
            Self::Failed(_) => "Failed(..)",
            Self::InvalidOutput => "InvalidOutput",
            Self::Interrupted => "Interrupted",
            Self::Unknown => "Unknown",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum StreamError {
    #[error("invalid or conflicting stream binding")]
    Binding,
    #[error("frame belongs to another connection, request or turn")]
    Foreign,
    #[error("incomplete or inconsistent native event")]
    Protocol,
    #[error("unexpected worker action")]
    UnexpectedAction,
    #[error("native request was rejected")]
    Rejected,
}

use StreamError::{Binding, Foreign, Protocol, Rejected, UnexpectedAction};

struct Codex {
    thread: String,
    turn: String,
    // A later message opening invalidates a previous, possibly interim answer.
    open: Option<String>,
    answer: Option<String>,
}

struct Pi {
    prompt: String,
    model: String,
    started: bool,
    end: Option<Completion>,
    settled: Option<bool>,
}

enum Source {
    Claude(Claude),
    Codex(Codex),
    Pi(Pi),
}

struct Stop {
    id: Value,
    confirmed: bool,
}

/// A single-use event reducer. It does not launch processes, send cancellation
/// commands or release execution slots. The host still has to confirm exit.
pub struct Stream {
    connection: String,
    source: Source,
    stop: Option<Stop>,
    terminal: Option<Completion>,
    invalid: bool,
    delivered: bool,
}

fn text(v: &Value) -> Result<&str, StreamError> {
    v.as_str().filter(|s| !s.trim().is_empty()).ok_or(Protocol)
}

impl Stream {
    /// Bind a single-prompt Claude Code stream-json process to the fresh
    /// --session-id chosen by this host. The native system/init frame must
    /// independently confirm the binding and empty tool catalog.
    pub fn claude(connection: &str, session: &str, model: &str) -> Result<Self, StreamError> {
        Self::new(
            connection,
            session,
            model,
            Source::Claude(Claude::new(session, model)?),
        )
    }

    pub(crate) fn ready_to_forward(&self) -> bool {
        match &self.source {
            Source::Claude(cx) => cx.initialized,
            _ => true,
        }
    }

    /// Bind after checking the response to thread/start and turn/start.
    pub fn codex(connection: &str, thread: &str, turn: &str) -> Result<Self, StreamError> {
        Self::new(
            connection,
            thread,
            turn,
            Source::Codex(Codex {
                thread: thread.into(),
                turn: turn.into(),
                open: None,
                answer: None,
            }),
        )
    }

    /// Bind to a fresh, single-prompt Pi process. Pi events lack per-turn IDs.
    /// Never reuse a connection from a prior attempt, even on native resume.
    pub fn pi(connection: &str, prompt_id: &str, model: &str) -> Result<Self, StreamError> {
        Self::new(
            connection,
            prompt_id,
            model,
            Source::Pi(Pi {
                prompt: prompt_id.into(),
                model: model.into(),
                started: false,
                end: None,
                settled: None,
            }),
        )
    }

    fn new(connection: &str, a: &str, b: &str, source: Source) -> Result<Self, StreamError> {
        if [connection, a, b].iter().any(|s| s.trim().is_empty()) {
            return Err(Binding);
        }
        Ok(Self {
            connection: connection.into(),
            source,
            stop: None,
            terminal: None,
            invalid: false,
            delivered: false,
        })
    }

    /// Register before sending turn/interrupt, abort or control_request.
    /// Handle Pi clear_queue separately. A successful command response
    /// alone never completes a turn.
    pub fn interrupt(&mut self, request_id: Value) -> Result<(), StreamError> {
        let valid = match &self.source {
            Source::Codex(_) => {
                request_id.is_i64() || request_id.is_u64() || text(&request_id).is_ok()
            }
            Source::Pi(pi) => text(&request_id).is_ok_and(|id| id != pi.prompt),
            Source::Claude(_) => text(&request_id).is_ok_and(|id| id != "initialize"),
        };
        if !valid || self.delivered || self.invalid || self.stop.is_some() {
            return Err(Binding);
        }
        self.stop = Some(Stop {
            id: request_id,
            confirmed: false,
        });
        Ok(())
    }

    /// Forward raw input frames from the selected transport. A foreign frame
    /// changes nothing. On any other error stop the worker and reconcile it.
    /// Only the first definitive outcome is emitted.
    pub fn accept(
        &mut self,
        connection: &str,
        frame: &Value,
    ) -> Result<Option<Completion>, StreamError> {
        if connection != self.connection {
            return Err(Foreign);
        }
        if self.delivered {
            return Ok(None);
        }
        if self.invalid {
            return Err(Protocol);
        }
        let event = match &mut self.source {
            Source::Codex(cx) => cx.frame(frame, self.stop.as_mut()),
            Source::Pi(pi) => pi.frame(frame, self.stop.as_mut()),
            Source::Claude(cx) => cx.frame(frame, self.stop.as_mut()),
        };
        match event {
            Err(error) => {
                self.invalid = error != Foreign;
                return Err(error);
            }
            Ok(Some(result)) => {
                if self.terminal.as_ref().is_some_and(|prior| *prior != result) {
                    self.invalid = true;
                    return Err(Protocol);
                }
                self.terminal = Some(result);
            }
            Ok(None) => {}
        }
        if self.stop.as_ref().is_some_and(|s| !s.confirmed) {
            return Ok(None);
        }
        Ok(self.terminal.take().map(|result| {
            self.delivered = true;
            if self.stop.is_some() && result != Completion::Interrupted {
                // A racing success must not be handed to downstream tasks.
                Completion::Unknown
            } else {
                result
            }
        }))
    }

    /// Use after draining the connection, even for exit code zero.
    pub fn exited(&mut self, connection: &str) -> Result<Option<Completion>, StreamError> {
        if connection != self.connection {
            return Err(Foreign);
        }
        Ok((!std::mem::replace(&mut self.delivered, true)).then_some(Completion::Unknown))
    }
}

impl Codex {
    fn frame(
        &mut self,
        frame: &Value,
        stop: Option<&mut Stop>,
    ) -> Result<Option<Completion>, StreamError> {
        let p = &frame["params"];
        if p.get("threadId").is_some_and(|id| *id != self.thread)
            || p.get("turnId").is_some_and(|id| *id != self.turn)
        {
            return Err(Foreign);
        }
        if let Some(id) = frame.get("id") {
            if frame.get("method").is_some() {
                return Err(UnexpectedAction);
            }
            let pending = stop.filter(|s| s.id == *id).ok_or(Foreign)?;
            if frame.get("error").is_some() || !frame["result"].is_object() {
                return Err(Rejected);
            }
            pending.confirmed = true;
            return Ok(None);
        }
        let method = text(&frame["method"])?;
        if method == "turn/completed" || method == "turn/started" {
            let turn = &p["turn"];
            if text(&p["threadId"])? != self.thread || text(&turn["id"])? != self.turn {
                return Err(Foreign);
            }
            if method == "turn/started" {
                return Ok(None);
            }
            return Ok(Some(match text(&turn["status"])? {
                "completed" if self.open.is_none() && turn["error"].is_null() => {
                    Completion::Success(self.answer.clone().ok_or(Protocol)?)
                }
                "interrupted" => Completion::Interrupted,
                "failed" => Completion::Failed("Codex turn failed".into()),
                _ => return Err(Protocol),
            }));
        }
        if !method.starts_with("item/") {
            return Ok(None);
        }
        text(&p["threadId"])?;
        text(&p["turnId"])?;
        match method {
            "item/started" | "item/completed" => {
                let item = &p["item"];
                match text(&item["type"])? {
                    "agentMessage" => {
                        let id = text(&item["id"])?;
                        if method == "item/started" {
                            self.open_message(id)?;
                        } else {
                            if self.open.as_deref().is_some_and(|open| open != id) {
                                return Err(Protocol);
                            }
                            self.open = None;
                            self.answer = match item
                                .get("phase")
                                .filter(|v| !v.is_null())
                                .map(text)
                                .transpose()?
                            {
                                Some("commentary") => None,
                                None | Some("final_answer") => {
                                    Some(text(&item["text"])?.to_owned())
                                }
                                _ => return Err(Protocol),
                            };
                        }
                    }
                    "userMessage" | "reasoning" => {}
                    _ => return Err(UnexpectedAction),
                }
            }
            "item/agentMessage/delta" => self.open_message(text(&p["itemId"])?)?,
            method if method.starts_with("item/reasoning/") => {}
            _ => return Err(UnexpectedAction),
        }
        Ok(None)
    }

    fn open_message(&mut self, id: &str) -> Result<(), StreamError> {
        if self.open.as_deref().is_some_and(|open| open != id) {
            return Err(Protocol);
        }
        self.answer = None;
        self.open.get_or_insert_with(|| id.to_owned());
        Ok(())
    }
}

impl Pi {
    fn frame(
        &mut self,
        frame: &Value,
        stop: Option<&mut Stop>,
    ) -> Result<Option<Completion>, StreamError> {
        match text(&frame["type"])? {
            "response" => {
                let id = text(&frame["id"])?;
                let prompt = id == self.prompt;
                let pending = stop.filter(|s| s.id == id);
                if !prompt && pending.is_none() {
                    return Err(Foreign);
                }
                let expected = if prompt { "prompt" } else { "abort" };
                if frame.get("command").is_some_and(|cmd| *cmd != expected) {
                    return Err(Protocol);
                }
                if frame["success"] != true {
                    return Err(Rejected);
                }
                if let Some(s) = pending {
                    s.confirmed = true;
                } else {
                    if frame["data"]["disposition"] != "started" {
                        return Err(Rejected);
                    }
                    self.started = true;
                }
            }
            "agent_end" => {
                if frame.get("willRetry").is_some_and(|retry| *retry != false) {
                    return Err(UnexpectedAction);
                }
                let messages = frame["messages"].as_array().ok_or(Protocol)?;
                if messages
                    .iter()
                    .any(|m| m["role"] == "toolResult" || m["stopReason"] == "toolUse")
                {
                    return Err(UnexpectedAction);
                }
                let last = messages.last().ok_or(Protocol)?;
                if last["role"] != "assistant" || last["model"] != self.model {
                    return Err(Protocol);
                }
                let end = match text(&last["stopReason"])? {
                    "aborted" => Completion::Interrupted,
                    "stop" => {
                        let mut answer = String::new();
                        for block in last["content"].as_array().ok_or(Protocol)? {
                            match text(&block["type"])? {
                                "text" => answer.push_str(block["text"].as_str().ok_or(Protocol)?),
                                "thinking" => {}
                                _ => return Err(UnexpectedAction),
                            }
                        }
                        if answer.trim().is_empty() {
                            return Err(Protocol);
                        }
                        Completion::Success(answer)
                    }
                    "error" | "length" => Completion::Failed("Pi response incomplete".into()),
                    _ => return Err(UnexpectedAction),
                };
                if self.end.as_ref().is_some_and(|previous| *previous != end) {
                    return Err(Protocol);
                }
                self.end = Some(end);
            }
            "agent_settled" => {
                let value = frame["aborted"].as_bool().ok_or(Protocol)?;
                if self.settled.replace(value).is_some_and(|old| old != value) {
                    return Err(Protocol);
                }
            }
            "auto_retry_start" | "extension_ui_request" => return Err(UnexpectedAction),
            t if t.starts_with("tool_execution_") => return Err(UnexpectedAction),
            "message_update"
                if frame["assistantMessageEvent"]["type"]
                    .as_str()
                    .is_some_and(|kind| kind.starts_with("toolcall_")) =>
            {
                return Err(UnexpectedAction);
            }
            "message_end" if frame["message"]["stopReason"] == "toolUse" => {
                return Err(UnexpectedAction);
            }
            _ => return Ok(None),
        }
        if let (true, Some(end), Some(aborted)) = (self.started, &self.end, self.settled) {
            if aborted != (*end == Completion::Interrupted) {
                return Err(Protocol);
            }
            return Ok(Some(end.clone()));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CONN: &str = "attempt-1";
    fn codex() -> Stream {
        Stream::codex(CONN, "thread", "turn").unwrap()
    }
    fn codex_item(phase: &str) -> Value {
        json!({"method":"item/completed","params":{"threadId":"thread","turnId":"turn",
               "item":{"id":"message","type":"agentMessage","phase":phase,"text":"private"}}})
    }
    fn terminal(status: &str) -> Value {
        json!({"method":"turn/completed","params":{"threadId":"thread","turn":{"id":"turn","status":status}}})
    }
    fn delta() -> Value {
        json!({"method":"item/agentMessage/delta","params":{"threadId":"thread","turnId":"turn",
               "itemId":"message","delta":"partial"}})
    }
    fn pi() -> Stream {
        Stream::pi(CONN, "go", "model").unwrap()
    }
    fn prompt() -> Value {
        json!({"type":"response","id":"go","command":"prompt","success":true,"data":{"disposition":"started"}})
    }
    fn agent_end(reason: &str) -> Value {
        json!({"type":"agent_end","messages":[{"role":"assistant","model":"model","stopReason":reason,
              "content":[{"type":"thinking","thinking":"do not return"},{"type":"text","text":"answer"}]}]})
    }
    fn settled(aborted: bool) -> Value {
        json!({"type":"agent_settled","aborted":aborted})
    }
    fn pending(s: &mut Stream, event: Value) {
        assert_eq!(s.accept(CONN, &event), Ok(None));
    }

    #[test]
    fn codex_checks_all_three_ids_and_returns_only_final_text_once() {
        let mut s = codex();
        let done = terminal("completed");
        let mut old = codex_item("final_answer");
        assert_eq!(s.accept("attempt-0", &old), Err(Foreign));
        old["params"]["threadId"] = json!("other");
        assert_eq!(s.accept(CONN, &old), Err(Foreign));
        let mut wrong = done.clone();
        wrong["params"]["turn"]["id"] = json!("previous-turn");
        assert_eq!(s.accept(CONN, &wrong), Err(Foreign));
        pending(&mut s, delta());
        pending(&mut s, codex_item("final_answer"));
        let result = s.accept(CONN, &done).unwrap().unwrap();
        assert_eq!(result, Completion::Success("private".into()));
        assert!(!format!("{result:?}").contains("private"));
        pending(&mut s, done);
        assert_eq!(s.exited(CONN), Ok(None));
    }

    #[test]
    fn codex_does_not_promote_a_delta_or_a_commentary() {
        for frame in [delta(), codex_item("commentary")] {
            let mut s = codex();
            pending(&mut s, frame);
            assert_eq!(s.accept(CONN, &terminal("completed")), Err(Protocol));
            assert_eq!(s.exited(CONN), Ok(Some(Completion::Unknown)));
        }
    }

    #[test]
    fn codex_abort_requires_both_signals_in_either_order() {
        let ack = json!({"id":7,"result":{}});
        let done = terminal("interrupted");
        for (a, b) in [(&ack, &done), (&done, &ack)] {
            let mut s = codex();
            pending(&mut s, delta());
            s.interrupt(json!(7)).unwrap();
            assert_eq!(s.accept(CONN, &json!({"id":8,"result":{}})), Err(Foreign));
            assert_eq!(s.accept(CONN, a), Ok(None));
            assert_eq!(s.accept(CONN, b), Ok(Some(Completion::Interrupted)));
        }
    }

    #[test]
    fn exit_after_unconfirmed_abort_requires_reconciliation() {
        let mut s = codex();
        pending(&mut s, delta());
        s.interrupt(json!("stop")).unwrap();
        pending(&mut s, json!({"id":"stop","result":{}}));
        assert_eq!(s.exited("other"), Err(Foreign));
        assert_eq!(s.exited(CONN), Ok(Some(Completion::Unknown)));
        pending(&mut s, terminal("interrupted"));
        assert_eq!(s.exited(CONN), Ok(None));
    }

    #[test]
    fn tool_or_approval_poisons_the_attempt() {
        for frame in [
            json!({"method":"item/started","params":{"threadId":"thread","turnId":"turn","item":{"type":"commandExecution"}}}),
            json!({"method":"item/commandExecution/requestApproval","id":55}),
        ] {
            let mut s = codex();
            pending(&mut s, codex_item("final_answer"));
            assert_eq!(s.accept(CONN, &frame), Err(UnexpectedAction));
            assert_eq!(s.accept(CONN, &terminal("completed")), Err(Protocol));
            assert_eq!(s.exited(CONN), Ok(Some(Completion::Unknown)));
        }
        for kind in [
            "tool_execution_start",
            "auto_retry_start",
            "extension_ui_request",
        ] {
            let mut s = pi();
            assert_eq!(s.accept(CONN, &json!({"type":kind})), Err(UnexpectedAction));
        }
    }

    #[test]
    fn pi_requires_start_end_and_settled() {
        let mut s = pi();
        assert_eq!(s.accept("other", &agent_end("stop")), Err(Foreign));
        pending(&mut s, prompt());
        pending(&mut s, agent_end("stop"));
        pending(&mut s, agent_end("stop"));
        assert_eq!(
            s.accept(CONN, &settled(false)),
            Ok(Some(Completion::Success("answer".into())))
        );
        pending(&mut s, settled(false));
        let mut no_ack = pi();
        pending(&mut no_ack, agent_end("stop"));
        pending(&mut no_ack, settled(false));
        assert_eq!(no_ack.exited(CONN), Ok(Some(Completion::Unknown)));
    }

    #[test]
    fn pi_abort_ack_can_follow_settled_and_late_success_is_withheld() {
        for aborted in [true, false] {
            let mut s = pi();
            pending(&mut s, prompt());
            s.interrupt(json!("stop")).unwrap();
            pending(&mut s, agent_end(if aborted { "aborted" } else { "stop" }));
            pending(&mut s, settled(aborted));
            let ack = json!({"type":"response","id":"stop","command":"abort","success":true});
            let expected = if aborted {
                Completion::Interrupted
            } else {
                Completion::Unknown
            };
            assert_eq!(s.accept(CONN, &ack), Ok(Some(expected)));
        }
    }

    #[test]
    fn pi_rejects_mismatched_terminal_model_or_queued_prompts() {
        let mut queued = prompt();
        queued["data"]["disposition"] = json!("queued");
        assert_eq!(pi().accept(CONN, &queued), Err(Rejected));
        let mut wrong = agent_end("stop");
        wrong["messages"][0]["model"] = json!("other");
        assert_eq!(pi().accept(CONN, &wrong), Err(Protocol));
        let mut s = pi();
        pending(&mut s, prompt());
        pending(&mut s, agent_end("aborted"));
        assert_eq!(s.accept(CONN, &settled(false)), Err(Protocol));
    }

    #[test]
    fn pi_does_not_accept_tool_results_or_a_retry_as_a_final_message() {
        let mut hidden_tool = agent_end("stop");
        hidden_tool["messages"]
            .as_array_mut()
            .unwrap()
            .insert(0, json!({"role":"toolResult"}));
        let mut retry = agent_end("stop");
        retry["willRetry"] = json!(true);
        for end in [hidden_tool, retry] {
            let mut s = pi();
            pending(&mut s, prompt());
            assert_eq!(s.accept(CONN, &end), Err(UnexpectedAction));
            assert_eq!(s.accept(CONN, &settled(false)), Err(Protocol));
        }
    }

    #[test]
    fn binding_errors_and_partial_native_failures() {
        assert!(matches!(Stream::codex(" ", "a", "b"), Err(Binding)));
        let mut s = pi();
        assert_eq!(s.interrupt(json!("go")), Err(Binding));
        pending(&mut s, prompt());
        pending(&mut s, agent_end("length"));
        assert!(matches!(
            s.accept(CONN, &settled(false)),
            Ok(Some(Completion::Failed(_)))
        ));
        assert_eq!(s.interrupt(json!("abort")), Err(Binding));
    }
}
