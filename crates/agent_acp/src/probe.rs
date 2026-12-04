//! A short-lived ACP connection for metadata: never opens a session that lasts.

use std::thread;
use std::time::{Duration, Instant};

use agent_core::{Output, Process, Spawn};
use serde_json::Value;

use crate::driver::{PROTOCOL_VERSION, initialize, request};

#[derive(Debug)]
pub(crate) struct CallError {
    pub code: Option<i64>,
    pub message: String,
}

impl From<String> for CallError {
    fn from(message: String) -> Self {
        CallError { code: None, message }
    }
}

pub(crate) struct Probe {
    name: &'static str,
    process: Process,
    output: async_channel::Receiver<Output>,
    until: Instant,
    next: u64,
    commands_update: Option<Value>,
    pub init: Value,
}

impl Probe {
    pub fn open(name: &'static str, spawn: &Spawn, timeout: Duration) -> Result<Self, CallError> {
        let (process, output) = Process::spawn(spawn).map_err(|error| error.to_string())?;
        let mut probe = Probe { name, process, output, until: Instant::now() + timeout, next: 1, commands_update: None, init: Value::Null };
        let id = probe.take_id();
        probe.process.write(&initialize(id)).map_err(|error| error.to_string())?;
        probe.init = probe.receive(id)?;
        if probe.init["protocolVersion"].as_u64() != Some(PROTOCOL_VERSION) {
            return Err(format!("{name} 的 ACP 协议版本不是 {PROTOCOL_VERSION}").into());
        }
        Ok(probe)
    }

    fn take_id(&mut self) -> u64 {
        let id = self.next;
        self.next += 1;
        id
    }

    fn capture_commands(&mut self, frame: Value) {
        if frame["method"] == "session/update" && frame["params"]["update"]["sessionUpdate"] == "available_commands_update" {
            self.commands_update = Some(frame);
        }
    }

    pub fn commands(&mut self, session_id: &Value) -> Option<Value> {
        let until = self.until.min(Instant::now() + Duration::from_millis(300));
        loop {
            if let Some(frame) = self.commands_update.take()
                && frame["params"]["sessionId"] == *session_id
            {
                return Some(frame["params"]["update"].clone());
            }
            if Instant::now() >= until { return None; }
            match self.output.try_recv() {
                Ok(Output::Frame { frame, .. }) => self.capture_commands(frame),
                Ok(Output::Exit(_)) | Err(async_channel::TryRecvError::Closed) => return None,
                Err(async_channel::TryRecvError::Empty) => thread::sleep(Duration::from_millis(10)),
                Ok(_) => {}
            }
        }
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, CallError> {
        let id = self.take_id();
        self.process.write(&request(id, method, params)).map_err(|error| error.to_string())?;
        self.receive(id)
    }

    fn receive(&mut self, id: u64) -> Result<Value, CallError> {
        let name = self.name;
        while Instant::now() < self.until {
            match self.output.try_recv() {
                Ok(Output::Frame { frame, .. }) if frame["id"] == id && frame.get("method").is_none() => {
                    if let Some(result) = frame.get("result") {
                        return Ok(result.clone());
                    }
                    return Err(CallError {
                        code: frame["error"]["code"].as_i64(),
                        message: frame["error"]["message"].as_str().unwrap_or("无效的响应").to_owned(),
                    });
                }
                Ok(Output::Exit(code)) => return Err(format!("{name} 已退出（{code:?}）").into()),
                Ok(Output::Frame { frame, .. }) => self.capture_commands(frame),
                Err(async_channel::TryRecvError::Closed) => return Err(format!("{name} 已断开").into()),
                Err(async_channel::TryRecvError::Empty) => thread::sleep(Duration::from_millis(10)),
                Ok(_) => {}
            }
        }
        Err(format!("{name} 响应超时").into())
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        self.process.shutdown(Duration::from_millis(300));
    }
}
