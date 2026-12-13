//! A developer-only watcher. It consumes exactly the same file list as the
//! packer, starts a fresh Worker per stable revision and never uses app data.

use super::*;
use std::io::{self, Write as _};

const POLL: Duration = Duration::from_millis(350);
const CHECK_STOP: Duration = Duration::from_millis(30);

#[derive(Clone)]
pub(crate) enum Task {
    Command { id: String, args: Value },
    Hook(String),
}

pub(super) fn parse(args: &[String]) -> Result<(&Path, Task)> {
    let [trust, path, action, rest @ ..] = args else {
        return Err("用法：--trust-local-code <目录> command <id> <JSON> | hook <测试文本>".into());
    };
    if trust != "--trust-local-code" {
        return Err("不会运行未经授权的本机代码：需要 --trust-local-code；这不是系统沙箱".into());
    }
    let task = match (action.as_str(), rest) {
        ("command", [id, args]) => Task::Command {
            id: id.clone(),
            args: serde_json::from_str(args).map_err(extensions::err)?,
        },
        ("hook", [text]) => Task::Hook(text.clone()),
        _ => return Err("用法：command <id> <JSON> 或 hook <测试文本>".into()),
    };
    Ok((Path::new(path), task))
}

impl Task {
    pub(super) fn execute(&self, worker: &Worker) -> Result<Value> {
        let result = match self {
            Self::Command { id, args } => worker.command(id, args.clone())?,
            Self::Hook(text) => {
                worker.prompt(text)?;
                Value::Null
            }
        };
        Ok(
            json!({"result":result,"notices":std::mem::take(&mut *worker.host.notices.lock().map_err(extensions::err)?)}),
        )
    }
}

/// Reading a source produces a review ticket, not a process. The ticket binds
/// the first revision to the bytes inspected before the user gave consent.
#[derive(Clone)]
pub(crate) struct Review {
    source: PathBuf,
    manifest: WorkerManifest,
    files: Vec<String>,
    digest: String,
}

impl Review {
    pub(crate) fn read(source: &Path) -> Result<Self> {
        let source = source.canonicalize().map_err(extensions::err)?;
        let first = capture(&source)?;
        if first.manifest.api.strip_prefix('^') != Some(api::API) {
            return Err("插件页面请用命令行 run … view 预览；暂不进桌面调试或 watch".into());
        }
        Ok(Self {
            source,
            manifest: first.manifest,
            files: first.files.0.keys().cloned().collect(),
            digest: first.files.digest(),
        })
    }

    pub(crate) fn description(&self) -> (&Path, &WorkerManifest, &[String]) {
        (&self.source, &self.manifest, &self.files)
    }
}

pub(crate) struct Consent {
    pub(crate) capabilities: BTreeSet<Capability>,
    pub(crate) test_hook: bool,
}

pub(crate) enum Revision {
    Ready {
        digest: String,
        commands: Vec<api::Command>,
        test_hook: bool,
    },
    Blocked(Box<WorkerManifest>),
    Invalid(String),
}

#[derive(PartialEq, Eq)]
struct PermissionBaseline {
    id: String,
    runtime: Option<api::runtime::NodeRuntime>,
    capabilities: BTreeSet<Capability>,
    hooks: Vec<Hook>,
}

impl From<&WorkerManifest> for PermissionBaseline {
    fn from(manifest: &WorkerManifest) -> Self {
        Self {
            id: manifest.id.clone(),
            runtime: manifest.runtime.clone(),
            capabilities: manifest.capabilities.clone(),
            hooks: manifest.contributes.hooks.clone(),
        }
    }
}

type Reading = std::result::Result<String, String>;

struct Capture {
    manifest: WorkerManifest,
    files: Files,
}

fn capture(source: &Path) -> Result<Capture> {
    let meta = std::fs::symlink_metadata(source).map_err(extensions::err)?;
    if !meta.is_dir() || source.canonicalize().ok().as_deref() != Some(source) {
        return Err("开发目录已被替换或不是普通目录".into());
    }
    let package = Package::load(source)?;
    let files = Files::collect(&package, &[])?;
    Ok(Capture {
        manifest: package.manifest,
        files,
    })
}

struct Active {
    worker: Arc<Worker>,
    result: mpsc::Receiver<Result<Value>>,
    running: Option<thread::JoinHandle<()>>,
    _snapshot: tempfile::TempDir,
}

impl Drop for Active {
    fn drop(&mut self) {
        self.worker.stop();
        if let Some(running) = self.running.take() {
            let _ = running.join();
        }
    }
}

fn start(
    state: &Path,
    snapshot: &Capture,
    node: &Node,
    task: &Task,
    granted: &PermissionBaseline,
    test_hook: bool,
) -> Result<Active> {
    let directory = tempfile::Builder::new()
        .prefix("revision-")
        .tempdir_in(state)
        .map_err(extensions::err)?;
    snapshot.files.write_to(directory.path())?;
    let package = Package::load(directory.path())?;
    let mut worker = Worker::new(
        node.clone(),
        package,
        state,
        granted.capabilities.clone(),
    );
    worker.host.observe = test_hook;
    let worker = Arc::new(worker);
    let owned = worker.clone();
    let task = task.clone();
    let (sender, result) = mpsc::channel();
    let running = thread::Builder::new()
        .name("plugin dev invocation".into())
        .spawn(move || {
            let _ = sender.send(task.execute(&owned));
        })
        .map_err(extensions::err)?;
    Ok(Active {
        worker,
        result,
        running: Some(running),
        _snapshot: directory,
    })
}

/// Runtime shared by the CLI and a future desktop review surface. Nothing
/// registers here in the installed catalog, command palette, or chat hooks.
/// Drive `poll` and `invoke` from a background owner, not a UI render callback.
pub(crate) struct DeveloperSession {
    active: Option<Active>,
    state: tempfile::TempDir,
    source: PathBuf,
    baseline: PermissionBaseline,
    test_hook: bool,
    node: Node,
    pending: Option<Reading>,
    applied: Option<Reading>,
    ready: Option<Capture>,
}

impl DeveloperSession {
    pub(crate) fn start(review: Review, consent: Consent) -> Result<Self> {
        if consent.capabilities != review.manifest.capabilities {
            return Err("请先确认插件声明的全部宿主权限".into());
        }
        if consent.test_hook
            && !review
                .manifest
                .contributes
                .hooks
                .contains(&Hook::PromptBefore)
        {
            return Err("未声明可测试的发送前钩子".into());
        }
        let first = capture(&review.source)?;
        if first.files.digest() != review.digest {
            return Err("文件在审核后发生变化，请重新查看权限".into());
        }
        let node = node_runtime::worker(&extensions::root(), review.manifest.runtime.as_ref())?;
        let state = tempfile::Builder::new()
            .prefix("peregrine-worker-watch-")
            .tempdir()
            .map_err(extensions::err)?;
        Ok(Self {
            active: None,
            state,
            source: review.source,
            baseline: PermissionBaseline::from(&review.manifest),
            test_hook: consent.test_hook,
            node,
            pending: Some(Ok(review.digest)),
            applied: None,
            ready: None,
        })
    }

    /// Two observations of the same bytes debounce editor saves. A reload
    /// invalidates previous results and cancels work against the old revision;
    /// only the CLI explicitly chooses to run an action on every Ready event.
    pub(crate) fn poll(&mut self) -> Option<Revision> {
        let observed = capture(&self.source);
        let key = observed
            .as_ref()
            .map(|snapshot| snapshot.files.digest())
            .map_err(Clone::clone);
        let stable = self.applied.as_ref() != Some(&key) && self.pending.as_ref() == Some(&key);
        self.pending = Some(key.clone());
        if !stable {
            return None;
        }
        drop(self.active.take());
        self.ready = None;
        self.applied = Some(key.clone());
        Some(match observed {
            Ok(snapshot) if PermissionBaseline::from(&snapshot.manifest) != self.baseline => {
                Revision::Blocked(Box::new(snapshot.manifest))
            }
            Ok(snapshot) => {
                let commands = snapshot.manifest.contributes.commands.clone();
                self.ready = Some(snapshot);
                Revision::Ready {
                    digest: key.ok()?,
                    commands,
                    test_hook: self.test_hook,
                }
            }
            Err(error) => Revision::Invalid(error),
        })
    }

    pub(crate) fn invoke(&mut self, task: &Task) -> Result<()> {
        if self.active.is_some() {
            return Err("调试命令正在运行".into());
        }
        if matches!(task, Task::Hook(_)) && !self.test_hook {
            return Err("未开启钩子测试".into());
        }
        let ready = self.ready.as_ref().ok_or("开发快照尚未就绪")?;
        let fresh = capture(&self.source)?;
        if self
            .applied
            .as_ref()
            .and_then(|value| value.as_ref().ok())
            .map(String::as_str)
            != Some(fresh.files.digest().as_str())
        {
            return Err("文件已变化，等开发快照重载后再运行".into());
        }
        // Use the captured bytes, not a path into the live source.
        self.active = Some(start(
            self.state.path(),
            ready,
            &self.node,
            task,
            &self.baseline,
            self.test_hook,
        )?);
        Ok(())
    }

    pub(crate) fn take_result(&mut self) -> Option<Result<Value>> {
        let run = self.active.as_ref()?;
        let result = match run.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Disconnected) => Err("Worker 开发任务提前结束".into()),
            Err(mpsc::TryRecvError::Empty) => return None,
        };
        drop(self.active.take());
        Some(result)
    }
}

fn emit(event: Value) -> Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{event}")
        .and_then(|()| out.flush())
        .map_err(extensions::err)
}

pub(crate) fn watch(args: impl Iterator<Item = std::ffi::OsString>) -> Result<()> {
    let args = args
        .map(|arg| arg.into_string().map_err(|_| "参数不是 UTF-8".to_owned()))
        .collect::<Result<Vec<_>>>()?;
    let (source, task) = parse(&args)?;
    let review = Review::read(source)?;
    let (directory, manifest, files) = review.description();
    let consent = Consent {
        capabilities: manifest.capabilities.clone(),
        test_hook: matches!(task, Task::Hook(_)),
    };
    let startup = json!({"event":"watching","plugin":manifest.id,"source":directory,"files":files});
    let mut session = DeveloperSession::start(review, consent)?;
    let input = Arc::new(AtomicBool::new(false));
    let reader = input.clone();
    // Closing stdin stops the watcher, including an invocation in flight. The
    // CLI closes this pipe on Ctrl-C to let the host reap its Worker and scratch data.
    thread::Builder::new()
        .name("plugin dev shutdown".into())
        .spawn(move || {
            let mut byte = [0];
            let _ = io::stdin().lock().read(&mut byte);
            reader.store(true, Ordering::Release);
        })
        .map_err(extensions::err)?;

    emit(startup)?;
    let mut next = Instant::now() + POLL;
    while !input.load(Ordering::Acquire) {
        if Instant::now() >= next {
            match session.poll() {
                Some(Revision::Ready {
                    digest,
                    commands,
                    test_hook,
                }) => match session.invoke(&task) {
                    Ok(()) => emit(
                        json!({"event":"reload","digest":digest,"commands":commands,"testHook":test_hook}),
                    )?,
                    Err(error) => emit(json!({"event":"error","stage":"start","message":error}))?,
                },
                Some(Revision::Blocked(_)) => emit(
                    json!({"event":"blocked","reason":"permission_changed","message":"插件 ID、能力或钩子已变化；重新核对后重新启动 watch"}),
                )?,
                Some(Revision::Invalid(error)) => {
                    emit(json!({"event":"error","stage":"validate","message":error}))?
                }
                None => {}
            }
            next = Instant::now() + POLL;
        }
        if let Some(result) = session.take_result() {
            match result {
                Ok(result) => emit(
                    json!({"event":"result","result":result["result"],"notices":result["notices"]}),
                )?,
                Err(error) => emit(json!({"event":"error","stage":"invoke","message":error}))?,
            }
        }
        thread::sleep(CHECK_STOP);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn example() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/trusted-worker");
        extensions::catalog::copy_tree(&source, dir.path()).unwrap();
        dir
    }

    fn approve(review: &Review) -> Consent {
        Consent {
            capabilities: review.manifest.capabilities.clone(),
            test_hook: false,
        }
    }

    #[test]
    fn review_receipt_denies_missing_consent_and_changes_before_start() {
        let dir = example();
        let review = Review::read(dir.path()).unwrap();
        let unconfirmed = DeveloperSession::start(
            review,
            Consent {
                capabilities: BTreeSet::new(),
                test_hook: false,
            },
        );
        assert!(unconfirmed.err().unwrap().contains("全部宿主权限"));

        let review = Review::read(dir.path()).unwrap();
        let consent = approve(&review);
        let path = dir.path().join("main.mjs");
        let mut js = fs::read_to_string(&path).unwrap();
        js.push_str("\n// Edit made after the initial review.\n");
        fs::write(path, js).unwrap();
        assert!(
            DeveloperSession::start(review, consent)
                .err()
                .unwrap()
                .contains("审核后发生变化")
        );
    }

    #[test]
    #[ignore = "requires real Node.js 20+, no model calls"]
    fn real_worker_desktop_session_reloads_without_automatically_running() {
        let dir = example();
        let review = Review::read(dir.path()).unwrap();
        let consent = approve(&review);
        let mut session = DeveloperSession::start(review, consent).unwrap();
        assert!(matches!(session.poll(), Some(Revision::Ready { .. })));
        assert!(
            session.active.is_none(),
            "review and reload must not launch the Worker"
        );
        assert!(
            session
                .invoke(&Task::Hook("synthetic".into()))
                .unwrap_err()
                .contains("未开启钩子测试")
        );
        let command = Task::Command {
            id: "increment".into(),
            args: json!({"amount":2}),
        };
        let wait = |session: &mut DeveloperSession| {
            let until = Instant::now() + Duration::from_secs(3);
            loop {
                if let Some(result) = session.take_result() {
                    break result.unwrap();
                }
                assert!(Instant::now() < until, "Worker command did not finish");
                thread::sleep(Duration::from_millis(5));
            }
        };
        session.invoke(&command).unwrap();
        assert_eq!(wait(&mut session)["result"]["count"], 2);

        let path = dir.path().join("main.mjs");
        let js = fs::read_to_string(&path)
            .unwrap()
            .replace("args.amount : 1", "args.amount * 10 : 1");
        fs::write(path, js).unwrap();
        assert!(
            session
                .invoke(&command)
                .unwrap_err()
                .contains("等开发快照重载")
        );
        assert!(session.poll().is_none());
        assert!(matches!(session.poll(), Some(Revision::Ready { .. })));
        assert!(session.active.is_none());
        session.invoke(&command).unwrap();
        assert_eq!(wait(&mut session)["result"]["count"], 22);

        let path = dir.path().join(crate::plugins::manifest::FILE);
        let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        manifest["capabilities"]
            .as_array_mut()
            .unwrap()
            .push(json!("settings:own"));
        fs::write(path, manifest.to_string()).unwrap();
        assert!(session.poll().is_none());
        assert!(matches!(session.poll(), Some(Revision::Blocked(_))));
        assert!(session.invoke(&command).is_err());
        let scratch = session.state.path().to_owned();
        drop(session);
        assert!(!scratch.exists());
    }

    #[test]
    #[ignore = "requires real Node.js 20+, no model calls"]
    fn real_worker_desktop_session_discards_an_inflight_old_revision() {
        let dir = example();
        let source = dir.path().join("main.mjs");
        fs::write(
            &source,
            r#"
import {mkdirSync, writeFileSync} from 'node:fs';
import {serve} from './sdk.mjs';
serve({commands: {increment() {
  const own = new URL('../example.trusted-worker/', import.meta.url);
  mkdirSync(own, {recursive: true});
  writeFileSync(new URL('started', own), 'fixture');
  return new Promise(() => {setInterval(() => {}, 50);});
}}});
"#,
        )
        .unwrap();
        let review = Review::read(dir.path()).unwrap();
        let consent = approve(&review);
        let mut session = DeveloperSession::start(review, consent).unwrap();
        let signal = session.state.path().join("example.trusted-worker").join("started");
        assert!(matches!(session.poll(), Some(Revision::Ready { .. })));
        let task = Task::Command {
            id: "increment".into(),
            args: json!({}),
        };
        session.invoke(&task).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !signal.exists() {
            assert!(
                Instant::now() < deadline,
                "first Worker never entered its command"
            );
            thread::sleep(Duration::from_millis(5));
        }
        let old = session.active.as_ref().unwrap().worker.clone();
        fs::write(
            &source,
            "import {serve} from './sdk.mjs'; serve({commands:{increment:()=>42}});",
        )
        .unwrap();
        assert!(session.poll().is_none());
        assert!(matches!(session.poll(), Some(Revision::Ready { .. })));
        assert!(old.revoked.load(Ordering::Acquire));
        assert!(
            session.take_result().is_none(),
            "old results are not visible after reload"
        );
        session.invoke(&task).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(result) = session.take_result() {
                assert_eq!(result.unwrap()["result"], 42);
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
    }
}
