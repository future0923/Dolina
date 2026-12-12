//! Record a real OpenCode ACP session as fixture lines, driven by `AcpDriver`.
//!
//!   cargo run -p agent_acp --example record -- <out.jsonl> [options] -- <prompt>...
//!   cargo run -p agent_acp --example record -- --catalog   (print the version check and model catalog)
//!
//! Options: --cwd DIR, --resume SID, --load (prefer session/load), --mode readonly|auto|bypass,
//! --model ID, --effort LEVEL, --decide allow|always|deny|deny:REASON (comma-separated, in order),
//! --cancel-after MS, --queue TEXT (sent while the first turn runs), --dirs A,B.
//!
//! Every frame is kept, including what a restore replays, so tests can check what the log drops.
//! Session ids, UUIDs, paths and times are replaced as the lines are written.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use agent_acp::{AcpDialect, AcpDriver, OPENCODE, OPENCODE_DIALECT};
use agent_core::{
    Activity, AgentAdapter, Answer, ApprovalChoice, ChatDriver, ChatOption, DriverOptions, Effort, ItemKind, Launch,
    ModelInfo, Output, PermissionMode, Process, Record, UserMessage,
};
use serde_json::Value;

static LOADING: AcpDialect = AcpDialect {
    id: "opencode",
    name: "OpenCode",
    modes: OPENCODE_DIALECT.modes,
    auth_method: OPENCODE_DIALECT.auth_method,
    prefer_resume: false,
    native_read_only: true,
    session_lost: |message| message.contains("session not found"),
    retry_meta: OPENCODE_DIALECT.retry_meta,
    denial_stops_turn: OPENCODE_DIALECT.denial_stops_turn,
};

struct Recorder {
    driver: AcpDriver,
    process: Process,
    output: async_channel::Receiver<Output>,
    records: Vec<Record>,
    exited: bool,
}

fn now() -> u64 {
    agent_core::now_ms()
}

impl Recorder {
    fn record(&mut self, record: Record) {
        self.driver.apply(&record);
        self.records.push(record);
    }

    fn write(&mut self, frames: Vec<Value>) {
        for frame in frames {
            self.process.write(&frame).expect("write frame");
            self.record(Record::Out { at: now(), frame });
        }
    }

    fn pump(&mut self) {
        let frames = self.driver.due();
        self.write(frames);
    }

    /// Take what the process says until `done` or the deadline.
    fn until(&mut self, timeout: Duration, mut done: impl FnMut(&mut Recorder) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if done(self) {
                return true;
            }
            match self.output.try_recv() {
                Ok(Output::Frame { at, frame }) => {
                    self.record(Record::In { at, frame });
                    self.pump();
                }
                Ok(Output::Stderr(line)) => eprintln!("stderr: {line}"),
                Ok(Output::Exit(code)) => {
                    self.exited = true;
                    self.record(Record::Exit { at: now(), code, stderr: String::new() });
                    return done(self);
                }
                Err(async_channel::TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(5)),
                Err(async_channel::TryRecvError::Closed) => return done(self),
            }
        }
        false
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let first = args.next().expect("output path");
    if first == "--catalog" {
        let program = OPENCODE.locate().expect("OpenCode not found; set PEREGRINE_OPENCODE_BIN");
        println!("{}", program.display());
        match OPENCODE.catalog(&program) {
            Ok(catalog) => {
                println!("default: {:?}", catalog.default_model.map(|model| model.id));
                for model in catalog.models {
                    println!("{} {:?}", model.id, model.supported_efforts);
                }
            }
            Err(error) => println!("catalog error: {error}"),
        }
        return;
    }
    let out = PathBuf::from(first);
    let mut options: BTreeMap<String, String> = BTreeMap::new();
    let mut prompts = Vec::new();
    let mut rest = false;
    while let Some(arg) = args.next() {
        if rest {
            prompts.push(arg);
        } else if arg == "--" {
            rest = true;
        } else if arg == "--load" {
            options.insert("load".into(), String::new());
        } else if let Some(name) = arg.strip_prefix("--") {
            options.insert(name.into(), args.next().expect("option value"));
        }
    }
    let program = OPENCODE.locate().expect("OpenCode not found; set PEREGRINE_OPENCODE_BIN");
    let cwd = PathBuf::from(options.get("cwd").cloned().unwrap_or_else(|| ".".into())).canonicalize().unwrap();
    let mode = match options.get("mode").map(String::as_str) {
        Some("readonly") => PermissionMode::ReadOnly,
        Some("bypass") => PermissionMode::Bypass,
        _ => PermissionMode::AcceptEdits,
    };
    let resume = options.get("resume").cloned();
    let extra_dirs: Vec<PathBuf> =
        options.get("dirs").map(|dirs| dirs.split(',').map(PathBuf::from).collect()).unwrap_or_default();
    let dialect = if options.contains_key("load") { &LOADING } else { &OPENCODE_DIALECT };
    let driver = AcpDriver::new(dialect, DriverOptions { title: None, resume: resume.clone(), mode });
    let launch = Launch { extra_dirs: extra_dirs.clone(), cwd: cwd.clone(), resume: resume.clone(), mode, extensions: Default::default() };
    let spawn = OPENCODE.command(&program, &launch);
    let (process, output) = Process::spawn(&spawn).expect("spawn OpenCode");
    let mut recorder = Recorder { driver, process, output, records: vec![], exited: false };
    let started = now();

    if let Some(model) = options.get("model") {
        let option = ChatOption::Model(ModelInfo { id: model.clone(), provider: "opencode".into(), ..Default::default() });
        recorder.driver.set_option(&option).expect("model");
        recorder.record(Record::Setting { at: now(), option });
    }
    if let Some(level) = options.get("effort") {
        let level = Effort::ALL.into_iter().find(|effort| effort.as_str() == level).expect("effort");
        recorder.record(Record::Setting { at: now(), option: ChatOption::Effort(level) });
    }
    recorder.record(Record::Launch { at: now(), resume: resume.clone(), cwd: cwd.clone(), extra_dirs, subagent_display: Default::default() });
    recorder.record(Record::Start { at: now() });
    recorder.pump();
    let ready = recorder.until(Duration::from_secs(90), |r| r.driver.ready() || r.driver.startup_error().is_some() || r.exited);
    eprintln!("ready={ready} error={:?}", recorder.driver.startup_error());

    let mut decisions: Vec<String> =
        options.get("decide").map(|list| list.split(',').map(str::to_owned).collect()).unwrap_or_default();
    decisions.reverse();
    let cancel_after = options.get("cancel-after").map(|ms| Duration::from_millis(ms.parse().unwrap()));
    let mut queued = options.get("queue").cloned();
    if recorder.driver.ready() {
        for (index, prompt) in prompts.iter().enumerate() {
            let message = UserMessage { text: prompt.clone(), follow_up: false, references: vec![], images: Vec::new() };
            let frames = recorder.driver.send(&message).expect("send");
            recorder.write(frames);
            let sent = Instant::now();
            let mut cancelled = false;
            let finished = recorder.until(Duration::from_secs(180), |r| {
                if r.exited {
                    return true;
                }
                if index == 0
                    && let Some(text) = queued.take()
                {
                    let message = UserMessage { text, follow_up: false, references: vec![], images: Vec::new() };
                    assert!(r.driver.queues(&message));
                    r.record(Record::Queue { at: now(), text: message.text, references: vec![], images: Vec::new() });
                }
                if let Some(after) = cancel_after
                    && !cancelled
                    && sent.elapsed() >= after
                {
                    cancelled = true;
                    r.record(Record::Interrupt { at: now() });
                    let frames = r.driver.interrupt();
                    r.write(frames);
                }
                if r.driver.activity() == Activity::Waiting {
                    let request = r.driver.items().iter().rev().find_map(|item| match &item.kind {
                        ItemKind::Tool(tool) => tool.approval_request.clone(),
                        _ => None,
                    });
                    if let Some(request) = request {
                        let decision = decisions.pop().unwrap_or_else(|| "allow".into());
                        let (choice, reason) = match decision.split_once(':') {
                            Some(("deny", reason)) => (ApprovalChoice::Deny, reason.to_owned()),
                            _ if decision == "deny" => (ApprovalChoice::Deny, String::new()),
                            _ if decision == "always" => (ApprovalChoice::AllowForSession, String::new()),
                            _ => (ApprovalChoice::Allow, String::new()),
                        };
                        let answer = Answer::Approval { choice, edited: None, reason };
                        let frames = r.driver.respond(&request, &answer).expect("respond");
                        r.record(Record::Answer { at: now(), request_id: request, answer });
                        r.write(frames);
                    }
                }
                !r.driver.state().running && r.driver.state().queue.follow_up.is_empty() && r.driver.ready()
            });
            eprintln!("turn {index} finished={finished}");
            if !finished && cancelled && !recorder.exited {
                // The grace a stop gets before the process is ended.
                recorder.process.shutdown(Duration::ZERO);
                recorder.until(Duration::from_secs(5), |r| r.exited);
            }
            if recorder.exited {
                break;
            }
        }
    }
    if !recorder.exited {
        recorder.process.shutdown(Duration::from_secs(2));
        recorder.record(Record::Exit { at: now(), code: None, stderr: String::new() });
    }

    for item in recorder.driver.items() {
        eprintln!("{:?}", item.kind);
    }
    eprintln!("session: {:?}", recorder.driver.state().provider_session_id);
    std::fs::write(&out, sanitize(&recorder.records, started, &cwd, &launch.extra_dirs)).expect("write fixture");
}

/// Replace what identifies this machine and run: session ids, UUIDs, paths and times.
fn sanitize(records: &[Record], started: u64, cwd: &std::path::Path, extra_dirs: &[PathBuf]) -> String {
    let mut sessions: Vec<String> = Vec::new();
    let mut uuids: Vec<String> = Vec::new();
    let home = dirs::home_dir().map(|home| home.to_string_lossy().into_owned());
    let mut lines = String::new();
    for record in records {
        let mut value = serde_json::to_value(record).unwrap();
        value["at"] = Value::from(record.at().saturating_sub(started));
        let mut line = value.to_string();
        line = line.replace(&format!("/private{}", cwd.display()), "/work/repo");
        line = line.replace(&cwd.display().to_string(), "/work/repo");
        for (index, dir) in extra_dirs.iter().enumerate() {
            line = line.replace(&format!("/private{}", dir.display()), &format!("/work/extra{}", index + 1));
            line = line.replace(&dir.display().to_string(), &format!("/work/extra{}", index + 1));
        }
        if let Some(home) = &home {
            line = line.replace(home.as_str(), "/home/user");
        }
        line = replace_tokens(&line, &mut sessions, |rest| {
            rest.starts_with("ses_").then(|| rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(rest.len()))
        }, |index| format!("ses_{:04}", index + 1));
        line = replace_tokens(&line, &mut uuids, uuid_at, |index| format!("00000000-0000-4000-8000-{:012}", index + 1));
        lines.push_str(&line);
        lines.push('\n');
    }
    lines
}

fn uuid_at(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    if bytes.len() < 36 {
        return None;
    }
    for (index, byte) in bytes[..36].iter().enumerate() {
        let dash = matches!(index, 8 | 13 | 18 | 23);
        if dash != (*byte == b'-') || (!dash && !byte.is_ascii_hexdigit()) {
            return None;
        }
    }
    Some(36)
}

fn replace_tokens(
    line: &str,
    seen: &mut Vec<String>,
    token: impl Fn(&str) -> Option<usize>,
    name: impl Fn(usize) -> String,
) -> String {
    let mut out = String::with_capacity(line.len());
    let mut index = 0;
    while index < line.len() {
        let rest = &line[index..];
        let boundary = index == 0 || !line[..index].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_');
        if boundary && let Some(length) = token(rest).filter(|length| *length > 4) {
            let found = &rest[..length];
            let position = seen.iter().position(|seen| seen == found).unwrap_or_else(|| {
                seen.push(found.to_owned());
                seen.len() - 1
            });
            out.push_str(&name(position));
            index += length;
            continue;
        }
        let next = rest.chars().next().unwrap();
        out.push(next);
        index += next.len_utf8();
    }
    out
}
