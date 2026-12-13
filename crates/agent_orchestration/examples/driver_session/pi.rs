//! Shared Pi runtime for the isolated orchestration examples. Every turn
//! has a new sandboxed CLI, a private SSE fixture, and its own stage log.
use agent_core::{
    Activity, AgentAdapter, ChatDriver, DriverOptions, ItemKind, NativeResume, Output,
    PermissionMode, Process, Record, Signal, Spawn, StageLog, StageRunner, UserMessage,
};
use agent_orchestration::{Completion, Stream};
use agent_pi::{PI, PiDriver};
use async_channel::{Receiver, TryRecvError};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
use tempfile::TempDir;

pub(super) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub(super) const MODEL: &str = "workbuddy/deepseek-v4.1-flash";

/// The managed relay looks for commands with shutil.which. Pin the two
/// trusted executables in a private bin directory before clearing PATH.
/// The single-engine probe can still run on a machine without Codex.
pub(super) fn isolated(run: fn(&Path) -> Result<()>) -> Result<()> {
    isolated_with_setup(run, |_| Ok(()))
}

pub(super) fn isolated_with_setup(
    run: fn(&Path) -> Result<()>,
    setup: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    if !cfg!(target_os = "macos") {
        return Err("requires macOS sandbox-exec".into());
    }
    if env::args().nth(1).as_deref() == Some("--isolated") {
        if !env::vars_os().all(|(key, _)| matches!(key.to_str(), Some("PATH" | "HOME" | "TMPDIR")))
        {
            return Err("expected an isolated host environment".into());
        }
        let project = TempDir::new()?;
        return run(&project.path().canonicalize()?);
    }
    let home = TempDir::new()?;
    let bin = home.path().join("bin");
    fs::create_dir(&bin)?;
    #[cfg(target_os = "macos")]
    for name in ["pi", "codex"] {
        let program = env::split_paths(&env::var_os("PATH").unwrap_or_default())
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(name))
            .find(|p| agent_core::executable(p));
        if let Some(program) = program {
            std::os::unix::fs::symlink(program.canonicalize()?, bin.join(name))?;
        } else if name == "pi" {
            return Err("install Pi on PATH".into());
        }
    }
    setup(home.path())?;
    let status = Command::new(env::current_exe()?)
        .arg("--isolated")
        .env_clear()
        .env(
            "PATH",
            env::join_paths([bin.as_path(), Path::new("/usr/bin"), Path::new("/bin")])?,
        )
        .env("HOME", home.path())
        .env("TMPDIR", home.path())
        .current_dir(home.path())
        .status()?;
    if !status.success() {
        return Err("isolated session probe failed".into());
    }
    Ok(())
}

pub(super) fn next(rx: &Receiver<Output>, deadline: Instant) -> Result<Output> {
    while Instant::now() < deadline {
        match rx.try_recv() {
            Ok(Output::Stderr(_)) => continue,
            Ok(output) => return Ok(output),
            Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(5)),
            Err(TryRecvError::Closed) => return Err("protocol closed".into()),
        }
    }
    Err("timed out waiting for protocol evidence".into())
}

// Reconcile the driver-issued refresh IDs. The prompt ACK can trigger an
// earlier get_state, which cannot certify quiescence after agent_settled.
fn drain_refresh(runner: &mut StageRunner, rx: &Receiver<Output>, until: Instant) -> Result<()> {
    let mut pending = BTreeMap::new();
    let mut last_state = None;
    for record in StageLog::read(runner.log_path().ok_or("missing log")?)? {
        match record {
            Record::Out { frame, .. } => {
                let id = frame["id"].as_str().ok_or("missing request id")?.to_owned();
                if frame["type"] == "get_state" {
                    last_state = Some(id.clone());
                }
                pending.insert(id, frame["type"].clone());
            }
            Record::In { frame, .. } if frame["type"] == "agent_settled" => {
                last_state = None;
            }
            Record::In { frame, .. } if frame["type"] == "response" => {
                let id = frame["id"].as_str().ok_or("missing response id")?;
                assert_eq!(pending.remove(id).as_ref(), Some(&frame["command"]));
                assert_eq!(frame["success"], true);
            }
            _ => {}
        }
    }
    let id = last_state.ok_or("no fresh state query")?;
    assert!(pending.contains_key(&id));
    while !pending.is_empty() {
        let output = next(rx, until)?;
        let Output::Frame { frame, .. } = &output else {
            return Err("early Pi exit".into());
        };
        assert_eq!(frame["type"], "response");
        let key = frame["id"].as_str().ok_or("no response id")?;
        assert_eq!(pending.remove(key).as_ref(), Some(&frame["command"]));
        assert_eq!(frame["success"], true);
        if key == id {
            let data = &frame["data"];
            assert_eq!(data["isStreaming"], false);
            assert_eq!(data["isCompacting"], false);
            assert_eq!(data["pendingMessageCount"], 0);
        }
        runner.receive(output);
    }
    let driver = runner.driver();
    let state = driver.state();
    assert!(state.native_confirmed && state.synced && driver.due().is_empty());
    assert!(driver.ready());
    assert_eq!(driver.activity(), Activity::Idle);
    assert!(!state.running && !state.compacting && state.live.is_none());
    assert!(state.queue.steering.is_empty() && state.queue.follow_up.is_empty());
    Ok(())
}

fn transcript(driver: &dyn ChatDriver) -> Vec<(&'static str, &str)> {
    driver
        .items()
        .iter()
        .map(|item| match &item.kind {
            ItemKind::User { text } => {
                assert!(driver.state().turn_of(item.id).is_some());
                ("user", text.as_str())
            }
            ItemKind::Assistant {
                text,
                streaming: false,
            } => ("assistant", text.as_str()),
            _ => panic!("unexpected or unfinished item"),
        })
        .collect()
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Gateway {
    port: u16,
    token: String,
}

// The gateway capability lives outside the sandboxed CLI's HOME. Only
// the clean host may pass it to its private relay over the stdin pipe.
fn gateway(home: &Path, cli_home: &Path) -> Result<Gateway> {
    let root = home.canonicalize()?;
    if env::var_os("TMPDIR").as_deref() != Some(home.as_os_str())
        || !env::vars_os().all(|(key, _)| matches!(key.to_str(), Some("PATH" | "HOME" | "TMPDIR")))
        || cli_home.canonicalize()?.parent().and_then(Path::parent) != Some(&root)
    {
        return Err("missing isolated gateway host".into());
    }
    let path = home.join("parent-gateway.json");
    let meta = fs::symlink_metadata(&path)?;
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
        return Err("linked gateway configuration".into());
    }
    if !meta.is_file() || meta.len() > 512 {
        return Err("invalid gateway file".into());
    }
    let config: Gateway =
        serde_json::from_slice(&fs::read(&path)?).map_err(|_| "invalid gateway configuration")?;
    if config.port == 0
        || config.token.len() != 48
        || !config.token.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return Err("invalid gateway capability".into());
    }
    Ok(config)
}

#[derive(Clone, Copy)]
pub(super) enum Source<'a> {
    Fixture { reply: &'a str, stall: bool },
    Gateway,
}

pub(super) struct Live {
    pub(super) model: Process,
    pub(super) events: Receiver<Output>,
    pub(super) rx: Receiver<Output>,
    pub(super) until: Instant,
}

pub(super) fn launch(
    home: &Path,
    runner: &mut StageRunner,
    history: &[(&str, &str)],
    source: Source<'_>,
) -> Result<Live> {
    let home_str = home.to_str().ok_or("non-UTF8 fixture path")?.to_owned();
    let mut spawn = Spawn {
        program: "/usr/bin/python3".into(),
        args: vec![
            "-I".into(),
            "-B".into(),
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/examples/driver_session/model.py"
            )
            .into(),
        ],
        env: ["HOME", "TMPDIR", "PI_CODING_AGENT_DIR", "XDG_CONFIG_HOME"]
            .map(|k| (k.to_owned(), home_str.clone()))
            .to_vec(),
        cwd: home.to_owned(),
    };
    // Only the host-side relay can resolve the private bin entries. Pi
    // runs with a system-only PATH and its sandbox allows only its binary.
    spawn.env.push(("PATH".into(), "/usr/bin:/bin".into()));
    spawn.env.push(("PI_OFFLINE".into(), "1".into()));
    let host = PathBuf::from(env::var_os("HOME").ok_or("missing isolated HOME")?);
    let pi = host.join("bin/pi").canonicalize()?;
    let (model, events) = Process::spawn_clean_protocol(&spawn, 65536)?;
    let seconds = match source {
        Source::Fixture { reply, stall } => {
            model.write(&json!({"pi": pi, "history": history, "reply": reply, "stall": stall}))?;
            20
        }
        Source::Gateway => {
            let gateway = gateway(&host, home)?;
            model.write(&json!({"pi": pi, "history": history, "gateway": gateway}))?;
            60
        }
    };
    let until = Instant::now() + Duration::from_secs(seconds);
    let Output::Frame { frame, .. } = next(&events, until)? else {
        return Err("model unavailable".into());
    };
    spawn.program = "/usr/bin/sandbox-exec".into();
    spawn.args = serde_json::from_value(frame["args"].clone())?;
    if let Some(file) = runner.driver().state().session_ref.clone() {
        spawn.args.extend(["--session".into(), file]);
    }
    let rx = runner.start(&spawn)?;
    Ok(Live {
        model,
        events,
        rx,
        until,
    })
}

/// Run one turn in a fresh process. Supply a prior native reference only
/// after the scheduler verifies its checkpoint. The fixture checks the
/// preceding request and answer both on restore and on the wire.
pub(super) fn turn(
    root: &Path,
    name: &str,
    prior: Option<(&NativeResume, &str, &str)>,
    prompt: &str,
    reply: &str,
    hooks: (impl FnOnce() -> Result<()>, impl FnOnce() -> Result<()>),
) -> Result<(NativeResume, String, Output)> {
    run_turn(
        root,
        name,
        prior,
        prompt,
        Source::Fixture {
            reply,
            stall: false,
        },
        hooks,
    )
}

/// Explicit opt-in only. The normal probe never tries to load a gateway.
#[allow(
    dead_code,
    reason = "only the separate gateway host opts into forwarding"
)]
pub(super) fn gateway_turn(
    root: &Path,
    name: &str,
    prior: Option<(&NativeResume, &str, &str)>,
    prompt: &str,
    hooks: (impl FnOnce() -> Result<()>, impl FnOnce() -> Result<()>),
) -> Result<(NativeResume, String, Output)> {
    run_turn(root, name, prior, prompt, Source::Gateway, hooks)
}

fn run_turn(
    root: &Path,
    name: &str,
    prior: Option<(&NativeResume, &str, &str)>,
    prompt: &str,
    source: Source<'_>,
    (before_send, before_shutdown): (impl FnOnce() -> Result<()>, impl FnOnce() -> Result<()>),
) -> Result<(NativeResume, String, Output)> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err("expected a fixture directory name".into());
    }
    let home = root.join(name);
    let logs = root.join(format!("{name}-logs"));
    let sessions = home.join("sessions");
    let resume = if let Some((reference, _, _)) = prior {
        let path = reference.path().ok_or("missing prior session file")?;
        if path.parent() != Some(&sessions) || path.canonicalize()? != path {
            return Err("prior session outside the isolated fixture".into());
        }
        Some(PI.resume_argument(reference)?)
    } else {
        fs::create_dir_all(&sessions)?;
        None
    };
    let mut driver = PiDriver::new(DriverOptions {
        title: None,
        resume,
        mode: PermissionMode::ReadOnly,
    });
    let mut history = vec![];
    if let Some((reference, first, previous_reply)) = prior {
        let stages = StageLog::read_stages(&logs);
        assert_eq!(stages.len(), 1);
        driver.restore(Some(PI.load_history(reference)?), &stages);
        history.extend([("user", first), ("assistant", previous_reply)]);
        assert_eq!(transcript(&driver), history);
    }
    history.push(("user", prompt));
    let mut runner = StageRunner::new(Box::new(driver), Some(logs));
    let Live {
        model: _model,
        events,
        rx,
        until,
    } = launch(&home, &mut runner, &history, source)?;
    if let Some((reference, _, _)) = prior {
        drain_refresh(&mut runner, &rx, until)?;
        assert_eq!(&native(&runner, &home)?, reference);
    }
    let message = UserMessage {
        text: prompt.to_owned(),
        ..Default::default()
    };
    // Wait for the resumed native identity above before consuming a single-use
    // permission. A later write error cannot prove the prompt was unsent.
    before_send()?;
    runner.send(&message)?;
    assert_eq!(runner.driver().activity(), Activity::Running);
    let records = StageLog::read(runner.log_path().ok_or("missing log")?)?;
    let Some(Record::Out { frame, .. }) = records.last() else {
        return Err("no prompt".into());
    };
    assert_eq!(frame["type"], "prompt");
    let connection = uuid::Uuid::new_v4().to_string();
    let mut stream = Stream::pi(
        &connection,
        frame["id"].as_str().ok_or("missing id")?,
        MODEL,
    )?;
    let mut streamed = String::new();
    let answer = loop {
        let output = next(&rx, until)?;
        let Output::Frame { frame, .. } = &output else {
            return Err("Pi exited before settling".into());
        };
        if frame["type"] == "message_update"
            && frame["assistantMessageEvent"]["type"] == "text_delta"
        {
            streamed.push_str(
                frame["assistantMessageEvent"]["delta"]
                    .as_str()
                    .ok_or("invalid Pi delta")?,
            );
        }
        let done = if frame["type"] == "response" && frame["command"] != "prompt" {
            None // Driver refresh traffic is checked by drain_refresh.
        } else {
            stream.accept(&connection, frame)?
        };
        runner.receive(output);
        let finished = runner
            .driver_mut()
            .take_signals()
            .contains(&Signal::Finished);
        if let Some(Completion::Success(text)) = done {
            assert!(finished);
            break text;
        }
        if finished || done.is_some() {
            return Err("Pi did not complete the expected text turn".into());
        }
    };
    drain_refresh(&mut runner, &rx, until)?;
    match source {
        Source::Fixture { reply, .. } if reply != answer => {
            return Err("fixture reply mismatch".into());
        }
        Source::Gateway => {
            let Output::Frame { frame, .. } = next(&events, until)? else {
                return Err("missing gateway completion evidence".into());
            };
            if frame["sha256"] != format!("{:x}", Sha256::digest(answer.as_bytes())) {
                return Err("gateway reply mismatch".into());
            }
        }
        _ => {}
    }
    history.push(("assistant", &answer));
    if transcript(runner.driver()) != history || streamed != answer {
        return Err("driver and streamed answer disagree".into());
    }
    let reference = native(&runner, &home)?;
    if let Some((previous, _, _)) = prior {
        assert_eq!(previous, &reference);
    }
    assert!(matches!(next(&events, until)?, Output::Exit(Some(0))));
    before_shutdown()?;
    // release() appends a synthetic Record::Exit(None). Only the OS exit
    // on the original receiver proves this process really stopped.
    let process = runner.release().ok_or("missing Pi process")?;
    process.shutdown(Duration::from_secs(4));
    let exit = next(&rx, until)?;
    assert!(matches!(exit, Output::Exit(Some(0))));
    assert!(!process.is_running() && stream.exited(&connection)?.is_none());
    PI.resume_argument(&reference)?;
    // Native history omits per-turn timing summaries. Check every
    // recorded role and text block directly against the live transcript.
    let saved = PI.load_history(&reference)?;
    let messages = saved["messages"].as_array().ok_or("no native messages")?;
    if messages.len() != history.len() {
        return Err("unexpected native message count".into());
    }
    for (message, (role, text)) in messages.iter().zip(history) {
        let content = &message["content"];
        let same_text = content == text
            || matches!(content.as_array().map(Vec::as_slice), Some([block])
            if block["type"] == "text" && block["text"] == text);
        if message["role"] != role || !same_text {
            return Err("native transcript disagrees with live driver".into());
        }
    }
    Ok((reference, answer, exit))
}

fn native(runner: &StageRunner, home: &Path) -> Result<NativeResume> {
    let state = runner.driver().state();
    let path = PathBuf::from(state.session_ref.as_ref().ok_or("no file")?).canonicalize()?;
    assert_eq!(path.parent(), Some(home.join("sessions").as_path()));
    Ok(NativeResume::Provider {
        id: state
            .provider_session_id
            .clone()
            .ok_or("missing session id")?,
        path: Some(path),
    })
}
