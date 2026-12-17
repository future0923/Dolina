//! A stage: one driver, the process behind it while it runs, and the log of
//! everything that happened. Every record is logged and applied in the same
//! step, and an outgoing frame before it is written, so the log always
//! rebuilds what the window showed.

mod packed;
mod context;
pub use context::REFERENCE_HEADER;

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use serde_json::Value;

use crate::agent::{Launch, Spawn};
use crate::driver::{Answer, ChatDriver, ChatOption, Record, Rejection, SessionCommand, UserMessage};
use crate::model::Level;
use crate::now_ms;
use crate::process::{Output, Process};

/// Lines of the process's error output kept for its exit record.
const STDERR_TAIL: usize = 20;

/// A stage log: one `Record` per line.
pub struct StageLog {
    path: PathBuf,
    file: File,
}

impl StageLog {
    /// A new, empty log in `dir`.
    pub fn create(dir: &Path) -> std::io::Result<StageLog> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        std::fs::create_dir_all(dir)?;
        let name = format!("{}-{}-{}.jsonl", now_ms(), std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = dir.join(name);
        let mut options = OpenOptions::new();
        options.create_new(true).append(true);
        #[cfg(unix)]
        options.mode(0o600);
        let file = options.open(&path)?;
        Ok(StageLog { path, file })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn append(&mut self, record: &Record) -> std::io::Result<()> {
        let mut line = serde_json::to_vec(record)?;
        line.push(b'\n');
        self.file.write_all(&line)
    }

    /// Every record in a log. A line cut short by a crash is skipped.
    pub fn read(path: &Path) -> std::io::Result<Vec<Record>> {
        let mut reader = BufReader::new(File::open(path)?);
        let mut records = Vec::new();
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line)? > 0 {
            if line.starts_with(b"{\"Deltas\":") || line.starts_with(b"{\"Images\":") {
                if let Err(error) = packed::decode(path, &line, &mut records) {
                    log::warn!("cannot recover packed stage entry: {error}");
                }
            } else if let Ok(record) = serde_json::from_slice(&line) {
                records.push(record);
            }
            line.clear();
        }
        Ok(records)
    }

    /// One corrupt/unreadable stage does not prevent other stages from replaying.
    pub fn read_stages(dir: &Path) -> Vec<Vec<Record>> {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(error) => {
                log::warn!("cannot read stages in {}: {error}", dir.display());
                return Vec::new();
            }
        };
        let mut paths: Vec<_> = entries.filter_map(Result::ok).map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "jsonl")).collect();
        paths.sort_by_cached_key(|path| {
            let mut fields = path.file_stem().and_then(|name| name.to_str()).unwrap_or_default().split('-');
            let number = |field: Option<&str>| field.and_then(|n| n.parse::<u64>().ok()).unwrap_or_default();
            (number(fields.next()), number(fields.next()), number(fields.next()), path.clone())
        });
        paths.into_iter().filter_map(|path| Self::read(&path)
            .inspect_err(|error| log::warn!("cannot read stage {}: {error}", path.display())).ok()).collect()
    }

    /// Delete logs in `dir` not written to for `max_age`, and all but the newest `keep`.
    pub fn prune(dir: &Path, max_age: Duration, keep: usize) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let now = SystemTime::now();
        let mut logs: Vec<(SystemTime, PathBuf)> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "jsonl"))
            .map(|path| (std::fs::metadata(&path).and_then(|metadata| metadata.modified()).unwrap_or(now), path))
            .collect();
        logs.sort_by(|a, b| b.0.cmp(&a.0));
        for (index, (modified, path)) in logs.iter().enumerate() {
            if index >= keep || now.duration_since(*modified).unwrap_or_default() > max_age {
                if std::fs::remove_file(&path).is_ok() {
                    let _ = std::fs::remove_dir_all(path.with_extension("images"));
                }
            }
        }
    }
}

/// Rebuild a driver's items and state from a log.
pub fn replay(driver: &mut dyn ChatDriver, records: &[Record]) {
    for record in records {
        driver.apply(record);
    }
}

pub struct StageRunner {
    driver: Box<dyn ChatDriver>,
    /// The log is opened lazily, once per runtime stage.
    log_dir: Option<PathBuf>,
    log: Option<StageLog>,
    log_attempted: bool,
    launch_record: Option<Record>,
    process: Option<Process>,
    runtime: Option<crate::runtime::SearchProbe>,
    runtime_enabled: bool,
    stderr: VecDeque<String>,
}

impl StageRunner {
    pub fn new(driver: Box<dyn ChatDriver>, log_dir: Option<PathBuf>) -> Self {
        StageRunner { driver, log_dir, log: None, log_attempted: false, launch_record: None, process: None, runtime: None, runtime_enabled: false, stderr: VecDeque::new() }
    }

    /// If browsing already started a process, start a replayable log for
    /// user activity without feeding a duplicate Start to the live driver.
    pub fn use_log_directory(&mut self, dir: PathBuf) {
        if self.log_dir.as_ref() == Some(&dir) { return; }
        self.log_dir = Some(dir);
        self.log = None;
        self.log_attempted = false;
        if self.has_process() {
            if let Some(launch) = self.launch_record.clone() { self.log(&launch); }
            self.log(&Record::Start { at: now_ms() });
        }
    }

    pub fn driver(&self) -> &dyn ChatDriver {
        self.driver.as_ref()
    }

    pub fn driver_mut(&mut self) -> &mut dyn ChatDriver {
        self.driver.as_mut()
    }

    pub fn log_path(&self) -> Option<&Path> {
        self.log.as_ref().map(StageLog::path)
    }

    pub fn has_process(&self) -> bool {
        self.process.is_some()
    }

    pub fn search_probe(&self) -> Option<&crate::runtime::SearchProbe> {
        self.runtime.as_ref().filter(|_| self.runtime_enabled)
    }

    /// Called only once a user submission has a live, idle target. The caller
    /// keeps the draft pending until the private RPC completes or is cancelled.
    pub fn prepare_runtime(&mut self) -> Result<bool, Rejection> {
        if self.driver.runtime_pending() { return Ok(true); }
        if self.driver.activity() != crate::Activity::Idle || !self.driver.ready() { return Ok(false); }
        if let (Some(process), Some(probe)) = (&self.process, &self.runtime)
            && let Some(frame) = self.driver.prepare_runtime(probe)
        {
            process.write(&frame).map_err(|error| Rejection(error.to_string()))?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Start the process. Its output arrives on the receiver, for `receive`.
    pub fn start(&mut self, spawn: &Spawn) -> std::io::Result<async_channel::Receiver<Output>> {
        self.start_inner(spawn, None)
    }

    pub fn start_with_launch(&mut self, spawn: &Spawn, launch: &Launch) -> std::io::Result<async_channel::Receiver<Output>> {
        self.start_inner(spawn, Some(launch))
    }

    fn start_inner(&mut self, spawn: &Spawn, launch: Option<&Launch>) -> std::io::Result<async_channel::Receiver<Output>> {
        // Pi uses the non-handshake entry point and opts in via its RPC extension.
        let search = launch.is_some_and(|l| l.extensions.runtime_search)
            || spawn.env.iter().any(|(k, v)| k == "DOLINA_RUNTIME_SEARCH" && v == "1");
        let (process, output, runtime) = Process::spawn_stage(spawn, search)?;
        self.runtime_enabled = launch.is_some_and(|l| l.extensions.runtime_search);
        self.runtime = Some(runtime);
        self.process = Some(process);
        self.stderr.clear();
        self.launch_record = None;
        if let Some(launch) = launch {
            self.driver.configure_extensions(&launch.extensions);
            let record = Record::Launch { at: now_ms(), resume: launch.resume.clone(), cwd: launch.cwd.clone(),
                extra_dirs: launch.extra_dirs.clone(), subagent_display: launch.extensions.subagent_display.clone() };
            self.launch_record = Some(record.clone());
            self.record(record);
        }
        self.record(Record::Start { at: now_ms() });
        self.pump();
        Ok(output)
    }

    pub fn receive(&mut self, output: Output) {
        match output {
            Output::Frame { at, frame } => {
                if self.driver.runtime_ack(&frame) { return; }
                if let (Some(process), Some(runtime)) = (&self.process, &mut self.runtime)
                    && let Some(reply) = self.driver.runtime_reply(&frame, runtime)
                {
                    let _ = process.write(&reply);
                    return;
                }
                let kept = self.driver.logged(&frame);
                // The driver sees every frame, the log only what replays the same.
                self.driver.apply(&Record::In { at, frame });
                if let Some(frame) = kept {
                    self.log(&Record::In { at, frame });
                }
                self.pump();
            }
            Output::Stderr(line) => {
                log::debug!("agent: {line}");
                if self.stderr.len() == STDERR_TAIL {
                    self.stderr.pop_front();
                }
                self.stderr.push_back(line);
            }
            Output::Exit(code) => {
                self.runtime = None;
                self.process = None;
                let stderr = self.stderr.drain(..).collect::<Vec<_>>().join("\n");
                self.record(Record::Exit { at: now_ms(), code, stderr });
                self.close_log();
            }
        }
    }

    /// Let go of an idle process. The caller shuts it down off the main thread.
    pub fn release(&mut self) -> Option<Process> {
        let process = self.process.take()?;
        self.runtime = None;
        self.record(Record::Exit { at: now_ms(), code: None, stderr: String::new() });
        self.close_log();
        Some(process)
    }

    pub fn send(&mut self, message: &UserMessage) -> Result<(), Rejection> {
        if self.driver.queues(message) {
            self.queue(message);
            return Ok(());
        }
        let frames = self.driver.send(message)?;
        self.write(frames)
    }

    pub fn send_recorded(&mut self, message: &UserMessage, dir: PathBuf) -> Result<(), Rejection> {
        self.send_recorded_with_context(message, dir, None).map(|_| ())
    }

    /// Scope the note to the outgoing user prompt. No synthetic turn or
    /// additional user log entry, including on rejected or queued sends.
    /// Returns whether a note was actually attached to a submitted prompt.
    pub fn send_recorded_with_context(
        &mut self, message: &UserMessage, dir: PathBuf, note: Option<&str>,
    ) -> Result<bool, Rejection> {
        if self.driver.queues(message) {
            if self.process.is_none() {
                return Err(Rejection("智能体未运行".into()));
            }
            self.use_log_directory(dir);
            self.queue(message);
            return Ok(false);
        }
        let frames = self.driver.send(message)?;
        self.write_with_log(frames, Some(dir), note)
    }

    /// Handoff-only submission. Commit the intent after driver validation but
    /// before the first possible write. An ordinary turn never takes this path.
    pub fn send_handoff(
        &mut self, message: &UserMessage, dir: PathBuf, note: Option<&str>,
        before_write: impl FnOnce() -> Result<(), Rejection>,
    ) -> Result<bool, Rejection> {
        if self.process.is_none() || self.driver.queues(message) {
            return Err(Rejection("交接需要等待接手的智能体就绪".into()));
        }
        let frames = self.driver.send(message)?;
        if frames.is_empty() {
            return Err(Rejection("接手的智能体没有生成发送请求".into()));
        }
        before_write()?;
        self.write_with_log(frames, Some(dir), note)
    }

    fn queue(&mut self, message: &UserMessage) {
        self.record(Record::Queue { at: now_ms(), text: message.text.clone(), references: message.references.clone(), images: message.images.clone() });
        self.pump();
    }

    pub fn cancel_queued(&mut self, id: u64) -> bool {
        if !self.driver.cancelable_follow_ups().contains(&id) {
            return false;
        }
        self.record(Record::CancelQueued { at: now_ms(), id });
        true
    }

    pub fn respond(&mut self, request_id: &str, answer: Answer) -> Result<(), Rejection> {
        let frames = self.driver.respond(request_id, &answer)?;
        self.record(Record::Answer { at: now_ms(), request_id: request_id.to_string(), answer });
        self.write(frames)
    }

    pub fn interrupt(&mut self) {
        self.record(Record::Interrupt { at: now_ms() });
        let frames = self.driver.interrupt();
        let _ = self.write(frames);
    }

    /// A private RPC reply, valid only on this process's pipe. The executor's
    /// eventual result is replayable, the live capability and request are not.
    pub fn stop_command(&mut self, item: u64, handle: &str) -> Result<(), Rejection> {
        let process = self.process.as_ref().ok_or_else(|| Rejection("智能体未运行".into()))?;
        let frame = self.driver.take_command_stop(item, handle)
            .ok_or_else(|| Rejection("命令已结束或控制请求已失效".into()))?;
        process.write(&frame).map_err(|error| Rejection(error.to_string()))
    }

    pub fn set_option(&mut self, option: ChatOption) -> Result<(), Rejection> {
        let frames = self.driver.set_option(&option)?;
        if let ChatOption::Mode(mode) = &option && *mode != self.driver.state().mode
            && let Some(runtime) = &mut self.runtime
        {
            runtime.invalidate();
        }
        self.record(Record::Setting { at: now_ms(), option });
        self.write(frames)
    }

    pub fn command(&mut self, command: &SessionCommand) -> Result<(), Rejection> {
        let frames = self.driver.command(command)?;
        self.write(frames)
    }

    pub fn note(&mut self, level: Level, text: String) {
        self.record(Record::Note { at: now_ms(), level, text });
    }

    fn pump(&mut self) {
        let frames = self.driver.due();
        if let Err(error) = self.write(frames) {
            self.note(Level::Error, format!("发送失败：{error}"));
        }
    }

    fn write(&mut self, frames: Vec<Value>) -> Result<(), Rejection> {
        self.write_with_log(frames, None, None).map(|_| ())
    }

    fn write_with_log(&mut self, frames: Vec<Value>, mut dir: Option<PathBuf>, mut note: Option<&str>) -> Result<bool, Rejection> {
        let mut attached = false;
        for frame in frames {
            let Some(process) = self.process.clone() else {
                return Err(Rejection("智能体未运行".into()));
            };
            // On a broken pipe the driver must not pretend the prompt started.
            let at = now_ms();
            let mut wire = self.driver.wire_frame(&frame);
            if let Some(text) = note && context::append(wire.get_or_insert_with(|| frame.clone()), text) {
                attached = true;
                note = None;
            }
            process.write(wire.as_ref().unwrap_or(&frame)).map_err(|error| Rejection(error.to_string()))?;
            if let Some(dir) = dir.take() {
                self.use_log_directory(dir);
            }
            self.record(Record::Out { at, frame });
        }
        Ok(attached)
    }

    fn record(&mut self, record: Record) {
        self.log(&record);
        self.driver.apply(&record);
    }

    fn log(&mut self, record: &Record) {
        if self.log.is_none()
            && !self.log_attempted
            && let Some(dir) = &self.log_dir
        {
            self.log_attempted = true;
            self.log = StageLog::create(dir)
                .inspect_err(|error| log::warn!("creating a stage log in {} failed, logging is off: {error}", dir.display()))
                .ok();
        }
        if let Some(log) = &mut self.log
            && let Err(error) = log.append(record)
        {
            log::warn!("writing the stage log {} failed, logging stops: {error}", log.path().display());
            self.log = None;
        }
    }

    fn close_log(&mut self) {
        if let Some(log) = self.log.take() {
            drop(log.file);
            packed::schedule(log.path);
        }
        self.log_attempted = false;
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::driver::{Answer, ChatOption};
    use crate::model::{ApprovalChoice, QuestionAnswer};
    use crate::state::Effort;

    #[test]
    fn a_log_reads_back_what_was_written() {
        let dir = std::env::temp_dir().join(format!("agent-core-log-{}", now_ms()));
        let records = vec![
            Record::Start { at: 1 },
            Record::Out { at: 2, frame: json!({ "type": "prompt", "message": "hi\u{2028}there" }) },
            Record::In { at: 3, frame: json!({ "type": "agent_start" }) },
            Record::Note { at: 4, level: Level::Warning, text: "note".into() },
            Record::Setting { at: 5, option: ChatOption::Effort(Effort::High) },
            Record::Answer {
                at: 6,
                request_id: "u1".into(),
                answer: Answer::Approval { choice: ApprovalChoice::AllowForSession, edited: None, reason: String::new() },
            },
            Record::Answer { at: 7, request_id: "q1".into(), answer: Answer::Question { answer: QuestionAnswer::Entered("x".into()) } },
            Record::Exit { at: 8, code: Some(0), stderr: String::new() },
        ];
        let mut log = StageLog::create(&dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(log.path()).unwrap().permissions().mode() & 0o077, 0);
        }
        for record in &records {
            log.append(record).unwrap();
        }
        // A line cut short by a crash is skipped.
        std::fs::OpenOptions::new().append(true).open(log.path()).unwrap().write_all(b"{\"dir\":\"in\",\"at\"").unwrap();
        assert_eq!(StageLog::read(log.path()).unwrap(), records);
        let line = std::fs::read_to_string(log.path()).unwrap();
        assert!(line.contains(r#"{"dir":"option","at":5,"option":{"kind":"effort","value":"high"}}"#));

        StageLog::prune(&dir, Duration::from_secs(3600), 0);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir(&dir);
    }
}
