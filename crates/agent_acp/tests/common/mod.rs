#![allow(dead_code)]

use agent_acp::{AcpDialect, AcpDriver};
use agent_core::{Answer, ChatDriver, DriverOptions, PermissionMode, Record, UserMessage};
use serde_json::{Value, json};

/// A stage as `StageRunner` keeps it: the driver sees every frame, the log what it keeps.
pub struct Stage {
    pub driver: AcpDriver,
    pub log: Vec<Record>,
}

impl Stage {
    pub fn new(dialect: &'static AcpDialect, resume: Option<&str>, mode: PermissionMode) -> Stage {
        Stage {
            driver: AcpDriver::new(dialect, DriverOptions { title: None, resume: resume.map(str::to_owned), mode }),
            log: vec![],
        }
    }

    pub fn record(&mut self, record: Record) {
        match record {
            Record::In { at, frame } => {
                let kept = self.driver.logged(&frame);
                self.driver.apply(&Record::In { at, frame });
                if let Some(frame) = kept {
                    self.log.push(Record::In { at, frame });
                }
            }
            other => {
                self.driver.apply(&other);
                self.log.push(other);
            }
        }
    }

    pub fn input(&mut self, frame: Value) {
        self.record(Record::In { at: 10, frame });
    }

    /// Write what the driver owes, as the runner's pump does.
    pub fn pump(&mut self) -> Vec<Value> {
        let frames = self.driver.due();
        for frame in &frames {
            self.record(Record::Out { at: 10, frame: frame.clone() });
        }
        frames
    }

    pub fn write(&mut self, frames: Vec<Value>) -> Vec<Value> {
        for frame in &frames {
            self.record(Record::Out { at: 10, frame: frame.clone() });
        }
        frames
    }

    pub fn send(&mut self, text: &str) -> Vec<Value> {
        let message = UserMessage { text: text.into(), follow_up: false, references: vec![], images: Vec::new() };
        if self.driver.queues(&message) {
            self.record(Record::Queue { at: 10, text: text.into(), references: vec![], images: Vec::new() });
            return self.pump();
        }
        let frames = self.driver.send(&message).expect("send");
        self.write(frames)
    }

    pub fn answer(&mut self, request: &str, answer: Answer) -> Vec<Value> {
        let frames = self.driver.respond(request, &answer).expect("respond");
        self.record(Record::Answer { at: 10, request_id: request.into(), answer });
        self.write(frames)
    }

    pub fn stop(&mut self) -> Vec<Value> {
        self.record(Record::Interrupt { at: 10 });
        let frames = self.driver.interrupt();
        self.write(frames)
    }

    /// A fresh driver rebuilt from the log, as reopening a conversation does.
    pub fn replay(&self, dialect: &'static AcpDialect, resume: Option<&str>, mode: PermissionMode) -> AcpDriver {
        let mut rebuilt = AcpDriver::new(dialect, DriverOptions { title: None, resume: resume.map(str::to_owned), mode });
        rebuilt.restore(None, &[self.log.clone()]);
        rebuilt
    }
}

pub fn result(id: &Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

pub fn update(session: &str, update: Value) -> Value {
    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":session,"update":update}})
}

pub fn read_fixture(name: &str) -> Vec<Record> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures").join(name);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{name}: {error}: {line}")))
        .collect()
}
