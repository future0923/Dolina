//! Opt-in acceptance bridge. Only the synthetic refund and queue fixtures
//! support a live upstream. Arbitrary project prompts always stay local.

use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    sync::{Arc, OnceLock},
    thread,
    time::{Duration, Instant},
};

use agent_orchestration::{
    Access, Boundary, Capabilities, Engine, Error, ManagedWorker, Request, Result, WorkerEvent,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const MODEL: &str = "workbuddy/deepseek-v4.1-flash";
const CLAUDE_MODEL: &str = "claude-sonnet-4-5";
const CLAUDE_RELAY: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/examples/managed/claude_worker.py"
);
const RELAY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/managed/relay.py");
const MAX_LINE: usize = 2 * 1024 * 1024;

pub const QUEUE_AGENT: &str =
    "你是并发配置审查员。仅返回一个合法 JSON 对象，不要代码围栏、解释或额外字段。";

pub fn queue_task(key: &str) -> String {
    format!(
        "总额度由 requirements 指定。将 {key} 的并发数加一，上限为总额度的一半。返回的根对象仅含一个字段 changes，值为数组，唯一元素的 input 是 {key}，text 是新的十进制数值字符串，末尾含一个换行符。input 必须逐字写成字符串「{key}」。假设结果为 73，示例为 {{\"changes\":[{{\"input\":\"{key}\",\"text\":\"73\\n\"}}]}}。73 仅作格式演示，请自行计算实际结果。"
    )
}

fn check_queue(request: &Request) -> Result<()> {
    let key = match request.engine {
        Engine::Pi => "patch",
        Engine::Codex => "tests",
        Engine::Claude => return Err(Error::Unauthorized),
    };
    if request.agent_instructions != QUEUE_AGENT
        || request.task_instructions != queue_task(key)
        || request.inputs.len() != 2
        || request.inputs.get("requirements").map(String::as_str) != Some("10\n")
        || request.inputs.get(key).map(String::as_str) != Some("4\n")
    {
        return Err(Error::Unauthorized);
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Message {
    Pi {
        prompt: String,
    },
    Codex {
        thread: String,
        turn: String,
    },
    Claude {
        session: String,
    },
    Frame {
        frame: Value,
    },
    Interrupt {
        id: Value,
    },
    Forward {
        digest: Option<String>,
    },
    Progress {},
    Finished {
        requests: u32,
        forwarded: u32,
        timing: Option<[u64; 2]>,
    },
    #[serde(skip)]
    Eof,
}

#[derive(PartialEq)]
enum Authorization {
    Waiting,
    Requested,
    Granted,
}

enum Mode {
    Hold,
    Fixture { live: bool },
    ClaudeFixture { interrupt: bool },
    Project { reply: String },
    QueueLive,
}

struct Payload {
    bytes: Vec<u8>,
    digest: Option<String>,
}

impl Mode {
    fn live(&self) -> bool {
        matches!(self, Self::Fixture { live: true } | Self::QueueLive)
    }

    fn checked_model(&self, engine: Engine) -> Result<&'static str> {
        match (self, engine) {
            (Self::ClaudeFixture { .. }, Engine::Claude) => Ok(CLAUDE_MODEL),
            (Self::ClaudeFixture { .. }, _) | (_, Engine::Claude) => Err(Error::Unauthorized),
            _ => Ok(MODEL),
        }
    }

    fn payload(&self, request: &Request) -> Result<Payload> {
        let (body, digest, limit) = match self {
            Self::Fixture { .. } | Self::Hold => (
                json!({
                    "engine": request.engine,
                    "model": request.model,
                    "agent": request.agent_instructions,
                    "task": request.task_instructions,
                    "id": request.task,
                    "inputs": request.inputs,
                }),
                None,
                64_000,
            ),
            Self::Project { .. } | Self::QueueLive | Self::ClaudeFixture { .. } => {
                if matches!(self, Self::QueueLive) {
                    check_queue(request)?;
                }
                // Keep the keys in lexical order even with preserve_order
                // enabled. The inputs already come from a BTreeMap.
                let prompt = serde_json::to_string(&json!({
                    "agent": request.agent_instructions,
                    "inputs": request.inputs,
                    "task": request.task_instructions,
                }))?;
                if prompt.len() > 256 * 1024 {
                    return Err(Error::Invalid("project message"));
                }
                let digest = format!("{:x}", Sha256::digest(prompt.as_bytes()));
                let mut body = json!({
                    "engine": request.engine,
                    "model": request.model,
                    "prompt": prompt,
                });
                if let Self::ClaudeFixture { interrupt } = self {
                    body["interrupt"] = Value::Bool(*interrupt);
                }
                if let Self::Project { reply } = self {
                    if reply.len() > 65_536 || reply.trim().is_empty() {
                        return Err(Error::Invalid("project message"));
                    }
                    body["reply"] = Value::String(reply.clone());
                }
                (body, Some(digest), 1024 * 1024)
            }
        };
        let mut bytes = serde_json::to_vec(&body)?;
        if bytes.len() >= limit {
            return Err(Error::Invalid("relay payload"));
        }
        bytes.push(b'\n');
        Ok(Payload { bytes, digest })
    }
}

struct Relay {
    child: Child,
    _dir: TempDir,
    input: Option<SyncSender<Vec<u8>>>,
    output: Receiver<Message>,
    digest: Option<String>,
    authorization: Authorization,
    aborting: bool,
    interrupted: bool,
    finished: bool,
    eof: bool,
}

impl Relay {
    fn spawn(mode: &Mode, payload: Payload) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let mut cmd = Command::new("python3");
        let script = match mode {
            Mode::ClaudeFixture { .. } => CLAUDE_RELAY,
            _ => RELAY,
        };
        cmd.args(["-I", "-B", script])
            .current_dir(dir.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").ok_or(Error::State)?)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if mode.live() {
            cmd.env("HOME", std::env::var_os("HOME").ok_or(Error::State)?);
        }
        cmd.args(match mode {
            Mode::Hold => &["--hold"][..],
            Mode::Fixture { live: true } => &["--live"][..],
            Mode::Fixture { live: false } | Mode::ClaudeFixture { .. } => &[],
            Mode::Project { .. } => &["--project"],
            Mode::QueueLive => &["--queue-live"],
        });
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);

        // Keep both pipes off the supervisor thread. A full pipe must never
        // prevent a revocation check or unboundedly delay an interrupt.
        let (input, commands) = mpsc::sync_channel::<Vec<u8>>(2);
        let (events, output) = mpsc::sync_channel(8);
        let mut relay = Self {
            child: cmd.spawn()?,
            _dir: dir,
            input: Some(input),
            output,
            digest: payload.digest,
            authorization: Authorization::Waiting,
            aborting: false,
            interrupted: false,
            finished: false,
            eof: false,
        };
        let mut stdin = relay.child.stdin.take().ok_or(Error::State)?;
        let mut reader = BufReader::new(relay.child.stdout.take().ok_or(Error::State)?);
        thread::Builder::new().spawn(move || {
            for bytes in std::iter::once(payload.bytes).chain(commands) {
                if stdin.write_all(&bytes).is_err() {
                    break;
                }
            }
        })?;
        thread::Builder::new().spawn(move || {
            let mut line = Vec::new();
            loop {
                line.clear();
                let mut bounded = reader.by_ref().take(MAX_LINE as u64 + 1);
                match bounded.read_until(b'\n', &mut line) {
                    Ok(0) => {
                        let _ = events.send(Message::Eof);
                        break;
                    }
                    Ok(n) if n <= MAX_LINE && line.ends_with(b"\n") => {}
                    _ => break,
                }
                let Ok(message) = serde_json::from_slice(&line) else {
                    break;
                };
                if events.send(message).is_err() {
                    break;
                }
            }
        })?;
        Ok(relay)
    }

    fn send(&self, bytes: &[u8]) -> Result<()> {
        self.input
            .as_ref()
            .ok_or(Error::State)?
            .try_send(bytes.to_vec())
            .map_err(|_| Error::State)
    }

    fn abort(&mut self) -> Result<()> {
        if !self.aborting && !self.finished {
            self.send(b"abort\n")?;
            self.aborting = true;
        }
        Ok(())
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = self.abort();
        self.input.take();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        // Last resort for a stalled relay: only the dedicated process group.
        #[cfg(unix)]
        let _ = Command::new("/bin/kill")
            .args(["-KILL", "--", &format!("-{}", self.child.id())])
            .env_clear()
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct Bridge {
    engine: Engine,
    mode: Mode,
    on_progress: Box<dyn FnMut() -> Result<bool> + Send>,
    progress: bool,
    relay: Option<Relay>,
    timing: Arc<OnceLock<[u64; 2]>>,
}

impl Bridge {
    #[allow(dead_code, reason = "Only the refund example uses this constructor")]
    pub fn new(
        engine: Engine,
        live: bool,
        on_progress: impl FnMut() -> Result<bool> + Send + 'static,
    ) -> Self {
        Self {
            engine,
            mode: Mode::Fixture { live },
            on_progress: Box::new(on_progress),
            progress: false,
            relay: None,
            timing: Arc::default(),
        }
    }

    /// Isolated Claude stream-json acceptance probe. This mode has no live route.
    #[allow(dead_code, reason = "Only the Claude example uses this constructor")]
    pub fn claude_fixture(interrupt: bool) -> Self {
        Self {
            engine: Engine::Claude,
            mode: Mode::ClaudeFixture { interrupt },
            on_progress: Box::new(move || Ok(interrupt)),
            progress: false,
            relay: None,
            timing: Arc::default(),
        }
    }

    /// Local endpoints stay open until the control host cancels the group.
    #[allow(dead_code, reason = "Only used by the group stop acceptance probe")]
    pub fn waiting_fixture(
        engine: Engine,
        on_text: impl FnMut() -> Result<bool> + Send + 'static,
    ) -> Self {
        let mut worker = Self::new(engine, false, on_text);
        worker.mode = match engine {
            Engine::Claude => Mode::ClaudeFixture { interrupt: true },
            Engine::Pi | Engine::Codex => Mode::Hold,
        };
        worker
    }

    /// Exercise the actual CLI transport with a single host-scripted response.
    /// No credential, provider selection or live switch exists for this mode.
    #[allow(dead_code, reason = "Only the project example uses this constructor")]
    pub fn project(engine: Engine, reply: String) -> Self {
        Self {
            engine,
            mode: Mode::Project { reply },
            on_progress: Box::new(|| Ok(false)),
            progress: false,
            relay: None,
            timing: Arc::default(),
        }
    }

    /// One fixed synthetic request, checked by both host and relay.
    #[allow(
        dead_code,
        reason = "Only the queue acceptance example uses this constructor"
    )]
    pub fn queue_live(engine: Engine) -> Self {
        Self {
            engine,
            mode: Mode::QueueLive,
            on_progress: Box::new(|| Ok(false)),
            progress: false,
            relay: None,
            timing: Arc::default(),
        }
    }

    #[allow(dead_code, reason = "Only used by the queue acceptance example")]
    pub fn interval(&self) -> Arc<OnceLock<[u64; 2]>> {
        self.timing.clone()
    }

    fn checked_payload(&self, request: &Request) -> Result<Payload> {
        if self.relay.is_some()
            || request.engine != self.engine
            || request.model != self.mode.checked_model(self.engine)?
            || request.access != Access::InputOnly
            || request.scope.is_some()
            || !request.tools.is_empty()
        {
            return Err(Error::Unauthorized);
        }
        self.mode.payload(request)
    }
}

impl ManagedWorker for Bridge {
    fn enforce_cost_ceiling(&mut self, _microusd: u64) -> Result<()> {
        // Fixtures can guarantee a zero provider charge. The live bridge
        // has no provider-side hard cap and must decline budgeted work.
        if self.mode.live() {
            Err(Error::Budget)
        } else {
            Ok(())
        }
    }

    fn requires_signed_approval(&self) -> bool {
        matches!(self.mode, Mode::QueueLive)
    }

    fn destination(&self) -> Option<&str> {
        match self.mode {
            Mode::Project { .. } => Some("local:project-loopback"),
            Mode::Fixture { .. } | Mode::ClaudeFixture { .. } | Mode::Hold => None,
            Mode::QueueLive => Some("fixture:queue-live"),
        }
    }

    fn preflight(&self, request: &Request) -> Result<()> {
        self.checked_payload(request).map(drop)
    }

    fn capabilities(&self) -> Result<Capabilities> {
        if !cfg!(target_os = "macos") {
            return Err(Error::Unauthorized);
        }
        Ok(Capabilities {
            engine: self.engine,
            model: self.mode.checked_model(self.engine)?.into(),
            boundary: Boundary::InputOnly,
            tools: Default::default(),
            extra_tools: Default::default(),
        })
    }

    fn start(&mut self, _connection: &str, request: &Request) -> Result<()> {
        self.relay = Some(Relay::spawn(&self.mode, self.checked_payload(request)?)?);
        Ok(())
    }

    fn poll(&mut self, wait: Duration) -> Result<WorkerEvent> {
        let relay = self.relay.as_mut().ok_or(Error::State)?;
        if relay.eof {
            return match relay.child.try_wait()? {
                Some(status) if status.success() => Ok(WorkerEvent::Exited),
                Some(_) => Err(Error::State),
                None => {
                    thread::sleep(wait);
                    Ok(WorkerEvent::Idle)
                }
            };
        }
        let message = match relay.output.recv_timeout(wait) {
            Ok(msg) => msg,
            Err(RecvTimeoutError::Timeout) => return Ok(WorkerEvent::Idle),
            Err(RecvTimeoutError::Disconnected) => return Err(Error::State),
        };
        if relay.finished {
            if !matches!(message, Message::Eof) {
                return Err(Error::State);
            }
            relay.eof = true;
            return Ok(WorkerEvent::Idle);
        }
        Ok(match message {
            Message::Claude { session } if self.engine == Engine::Claude => {
                WorkerEvent::Claude { session }
            }
            Message::Pi { prompt } => WorkerEvent::Pi { prompt },
            Message::Codex { thread, turn } => WorkerEvent::Codex { thread, turn },
            Message::Frame { frame } => WorkerEvent::Frame(frame),
            Message::Interrupt { id } if relay.aborting && !relay.interrupted => {
                relay.interrupted = true;
                WorkerEvent::Interrupt(id)
            }
            Message::Forward { digest }
                if relay.authorization == Authorization::Waiting
                    && !relay.aborting
                    && digest == relay.digest =>
            {
                relay.authorization = Authorization::Requested;
                WorkerEvent::Forward
            }
            Message::Progress {}
                if !self.progress && relay.authorization == Authorization::Granted =>
            {
                self.progress = true;
                if (self.on_progress)()? {
                    relay.abort()?;
                }
                WorkerEvent::Idle
            }
            Message::Finished {
                requests: 1,
                forwarded,
                timing,
            } if timing.is_some() == matches!(self.mode, Mode::QueueLive)
                && forwarded == u32::from(self.mode.live())
                && relay.authorization == Authorization::Granted
                && (!relay.aborting || relay.interrupted) =>
            {
                if let Some([sent, first]) = timing {
                    if first < sent {
                        return Err(Error::Invalid("relay timing"));
                    }
                    self.timing.set([sent, first]).map_err(|_| Error::State)?;
                }
                relay.finished = true;
                relay.input.take();
                WorkerEvent::Idle
            }
            _ => return Err(Error::Invalid("relay protocol")),
        })
    }

    fn permit(&mut self) -> Result<()> {
        let relay = self.relay.as_mut().ok_or(Error::State)?;
        if relay.aborting || relay.authorization != Authorization::Requested {
            return Err(Error::State);
        }
        relay.send(b"permit\n")?;
        relay.authorization = Authorization::Granted;
        Ok(())
    }

    fn interrupt(&mut self) -> Result<()> {
        self.relay.as_mut().ok_or(Error::State)?.abort()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_cannot_enter_the_other_bridges() {
        for mode in [
            Mode::Hold,
            Mode::Project { reply: "ok".into() },
            Mode::Fixture { live: false },
            Mode::Fixture { live: true },
            Mode::QueueLive,
        ] {
            assert!(mode.checked_model(Engine::Claude).is_err());
        }
        let mode = Mode::ClaudeFixture { interrupt: false };
        assert!(!mode.live());
        assert!(mode.checked_model(Engine::Pi).is_err());
        assert!(mode.checked_model(Engine::Codex).is_err());
        assert_eq!(mode.checked_model(Engine::Claude).unwrap(), CLAUDE_MODEL);
    }

    #[test]
    fn queue_preflight_accepts_only_the_pinned_wire_frames() -> Result<()> {
        // SHA-256 covers the whole host line including its final LF.
        for (engine, key, expected) in [
            (
                Engine::Pi,
                "patch",
                "b831135e2aedc6b355dc727c4ce3d5d06e5731361457f39833a80d8143a77468",
            ),
            (
                Engine::Codex,
                "tests",
                "d0965a08dccf8ab6e8594ef57154e7aee956d2b66f4aac86a342f77353008900",
            ),
        ] {
            let worker = Bridge::queue_live(engine);
            let mut request = Request {
                agent: "test".into(),
                revision: 1,
                task: "test".into(),
                engine,
                model: MODEL.into(),
                agent_instructions: QUEUE_AGENT.into(),
                task_instructions: queue_task(key),
                inputs: [
                    ("requirements".into(), "10\n".into()),
                    (key.into(), "4\n".into()),
                ]
                .into(),
                tools: Default::default(),
                access: Access::InputOnly,
                scope: None,
                timeout_seconds: 60,
            };
            assert!(worker.requires_signed_approval());
            assert_eq!(worker.destination(), Some("fixture:queue-live"));
            let payload = worker.checked_payload(&request)?;
            assert_eq!(format!("{:x}", Sha256::digest(payload.bytes)), expected);
            request.task_instructions.push(' ');
            assert!(worker.preflight(&request).is_err());
            request.task_instructions = queue_task(key);
            request.inputs.insert("extra".into(), "unapproved".into());
            assert!(worker.preflight(&request).is_err());
            let local = Bridge::project(engine, "mock".into());
            assert!(!local.requires_signed_approval());
            assert!(!local.mode.live());
            assert!(local.preflight(&request).is_ok());
        }
        Ok(())
    }
}
