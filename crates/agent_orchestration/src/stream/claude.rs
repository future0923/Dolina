//! Single-turn Claude Code stream-json. Match the host's session, native
//! message and selected model. A partial assistant response, message_stop,
//! or successful control response is never a completed task by itself.
use serde_json::Value;
use uuid::Uuid;

use super::{
    Completion, Stop, StreamError,
    StreamError::{Binding, Foreign, Protocol, Rejected, UnexpectedAction},
    text,
};

pub(super) struct Claude {
    session: String,
    model: String,
    pub(super) initialized: bool,
    message: Option<String>,
    answer: Option<String>,
    streaming: bool,
    message_stopped: bool,
    end_reason: Option<String>,
    finished: bool,
    aborted: bool,
    interrupted_marker: bool,
}

impl Claude {
    pub(super) fn new(session: &str, model: &str) -> Result<Self, StreamError> {
        let uuid = Uuid::parse_str(session).map_err(|_| Binding)?;
        if uuid.is_nil() || uuid.hyphenated().to_string() != session {
            return Err(Binding);
        }
        Ok(Self {
            session: session.into(),
            model: model.into(),
            initialized: false,
            message: None,
            answer: None,
            streaming: false,
            message_stopped: false,
            end_reason: None,
            finished: false,
            aborted: false,
            interrupted_marker: false,
        })
    }

    pub(super) fn frame(
        &mut self,
        frame: &Value,
        stop: Option<&mut Stop>,
    ) -> Result<Option<Completion>, StreamError> {
        let kind = text(&frame["type"])?;
        // A control response is scoped to the isolated transport and request
        // ID. Claude Code does not include a session ID on all control replies.
        if (!matches!(kind, "control_response" | "control_request")
            || frame.get("session_id").is_some())
            && text(&frame["session_id"])? != self.session
        {
            return Err(Foreign);
        }
        if !frame["parent_tool_use_id"].is_null() {
            return Err(UnexpectedAction);
        }
        if kind == "control_response" {
            let response = &frame["response"];
            let pending = stop
                .filter(|s| response["request_id"] == s.id)
                .ok_or(Foreign)?;
            if response["subtype"] != "success" || !response["error"].is_null() {
                return Err(Rejected);
            }
            if response["response"]
                .get("still_queued")
                .is_some_and(|v| !v.as_array().is_some_and(Vec::is_empty))
            {
                return Err(UnexpectedAction);
            }
            pending.confirmed = true;
            return Ok(None);
        }
        if self.finished {
            return Err(Protocol);
        }
        match kind {
            "system" if frame["subtype"] == "init" => {
                if self.initialized || text(&frame["model"])? != self.model {
                    return Err(Protocol);
                }
                // Absence of the tool, MCP or permission report is not
                // evidence that those capabilities are disabled.
                if frame["permissionMode"] != "dontAsk"
                    || !frame["tools"].as_array().is_some_and(Vec::is_empty)
                    || !frame["mcp_servers"].as_array().is_some_and(Vec::is_empty)
                    || frame
                        .get("additional_directories")
                        .is_some_and(|s| !s.as_array().is_some_and(Vec::is_empty))
                {
                    return Err(UnexpectedAction);
                }
                self.initialized = true;
            }
            "control_request" | "system" => return Err(UnexpectedAction),
            _ if !self.initialized => return Err(Protocol),
            "stream_event" => {
                let event = &frame["event"];
                if let Some(id) = frame.get("api_message_id") {
                    let expected = if event["type"] == "message_start" {
                        text(&event["message"]["id"])?
                    } else {
                        self.message.as_deref().ok_or(Protocol)?
                    };
                    if text(id)? != expected {
                        return Err(Foreign);
                    }
                }
                self.event(event)?;
            }
            // Claude Code 2.1.339 injects this synthetic user message on
            // interrupt. It is not an invitation to run a second turn.
            "user" if stop.is_some() && !self.interrupted_marker => {
                let msg = &frame["message"];
                if msg["role"] != "user"
                    || msg["content"]
                        != serde_json::json!([{"type":"text","text":"[Request interrupted by user]"}])
                {
                    return Err(UnexpectedAction);
                }
                self.interrupted_marker = true;
            }
            "assistant" => {
                if !frame["error"].is_null() {
                    return Err(Rejected);
                }
                let msg = &frame["message"];
                self.bind_message(msg)?;
                if let Some(aborted) = frame.get("aborted") {
                    self.aborted |= aborted.as_bool().ok_or(Protocol)?;
                }
                self.reason(&msg["stop_reason"])?;
                let mut answer = String::new();
                for block in msg["content"].as_array().ok_or(Protocol)? {
                    match text(&block["type"])? {
                        "text" => answer.push_str(block["text"].as_str().ok_or(Protocol)?),
                        "thinking" | "redacted_thinking" => {}
                        _ => return Err(UnexpectedAction),
                    }
                }
                // Some CLIs deliver a separate thinking block before text.
                // Do not retain the block or promote it to the final answer.
                if !answer.trim().is_empty() {
                    if self.answer.as_ref().is_some_and(|old| old != &answer) {
                        return Err(Protocol);
                    }
                    self.answer = Some(answer);
                }
            }
            "result" => {
                let done = self.result(frame, stop.is_some())?;
                self.finished = true;
                return Ok(Some(done));
            }
            _ => return Err(UnexpectedAction),
        }
        Ok(None)
    }

    fn bind_message(&mut self, m: &Value) -> Result<(), StreamError> {
        let id = text(&m["id"])?;
        if self.message.as_deref().is_some_and(|old| old != id) {
            return Err(Foreign);
        }
        if m["role"] != "assistant" || text(&m["model"])? != self.model {
            return Err(Protocol);
        }
        self.message.get_or_insert_with(|| id.to_owned());
        Ok(())
    }

    fn reason(&mut self, reason: &Value) -> Result<(), StreamError> {
        if reason.is_null() {
            return Ok(());
        }
        let value = text(reason)?;
        if matches!(value, "tool_use" | "pause_turn") {
            return Err(UnexpectedAction);
        }
        if self.end_reason.as_deref().is_some_and(|old| old != value) {
            return Err(Protocol);
        }
        self.end_reason = Some(value.into());
        Ok(())
    }

    fn event(&mut self, event: &Value) -> Result<(), StreamError> {
        let kind = text(&event["type"])?;
        if kind == "message_start" {
            if self.streaming || self.message.is_some() {
                return Err(Protocol);
            }
            let msg = &event["message"];
            if !msg["content"].as_array().is_some_and(Vec::is_empty) {
                return Err(UnexpectedAction);
            }
            if !msg["stop_reason"].is_null() {
                return Err(Protocol);
            }
            self.bind_message(msg)?;
            self.streaming = true;
            return Ok(());
        }
        if !self.streaming || self.message_stopped {
            return Err(Protocol);
        }
        match kind {
            "content_block_start" => match text(&event["content_block"]["type"])? {
                "text" | "thinking" | "redacted_thinking" => {}
                _ => return Err(UnexpectedAction),
            },
            "content_block_delta" => match text(&event["delta"]["type"])? {
                "text_delta" | "thinking_delta" | "signature_delta" => {}
                _ => return Err(UnexpectedAction),
            },
            "content_block_stop" => {}
            "message_delta" => self.reason(&event["delta"]["stop_reason"])?,
            "message_stop" => self.message_stopped = true,
            _ => return Err(UnexpectedAction),
        }
        Ok(())
    }

    fn result(&self, frame: &Value, stopping: bool) -> Result<Completion, StreamError> {
        if let Some(ids) = frame.get("begun_message_ids") {
            let ids = ids.as_array().ok_or(Protocol)?;
            match (ids.as_slice(), self.message.as_deref()) {
                ([], None) => {}
                ([id], Some(expected)) if text(id)? == expected => {}
                _ => return Err(Foreign),
            }
        }
        let marker = stopping && self.interrupted_marker;
        if (frame["num_turns"] != 1 && !(marker && frame["num_turns"] == 2))
            || frame
                .get("permission_denials")
                .is_some_and(|d| !d.as_array().is_some_and(Vec::is_empty))
        {
            return Err(UnexpectedAction);
        }
        match (text(&frame["subtype"])?, frame["is_error"].as_bool()) {
            ("success", Some(false)) => {
                if self.aborted
                    || self.interrupted_marker
                    || frame["stop_reason"] != "end_turn"
                    || frame
                        .get("terminal_reason")
                        .is_some_and(|v| v != "completed")
                    || self.end_reason.as_deref().is_some_and(|r| r != "end_turn")
                    || (self.streaming && !self.message_stopped)
                    || frame
                        .get("errors")
                        .is_some_and(|e| !e.as_array().is_some_and(Vec::is_empty))
                {
                    return Err(Protocol);
                }
                let answer = text(&frame["result"])?;
                if self.answer.as_deref() != Some(answer) {
                    return Err(Protocol);
                }
                Ok(Completion::Success(answer.into()))
            }
            // The same execution error can occur without a stop. The outer
            // reducer additionally requires the exact interrupt acknowledgement
            // and the supervisor must observe worker exit before releasing a slot.
            ("error_during_execution", Some(true))
                if stopping
                    && frame["terminal_reason"] == "aborted_streaming"
                    && frame.get("stop_reason").is_some_and(Value::is_null)
                    && self.end_reason.is_none()
                    && (frame["result"].is_null() || frame["result"] == "") =>
            {
                Ok(Completion::Interrupted)
            }
            ("error_during_execution" | "error_max_turns" | "error_max_budget_usd", Some(true)) => {
                Ok(Completion::Failed("Claude Code turn failed".into()))
            }
            _ => Err(Protocol),
        }
    }
}
