//! An optional compiled implementation of an installed service. Registration
//! alone never publishes tools, adds jobs, grants access or starts a plugin.
use super::{Mcp, Plugin, Result, Transport, err};
use crate::plugins::{declarative::CallContext, manifest, worker};
use peregrine_plugin_api::jobs::{Provider, accepts, valid_input_schema};
use peregrine_plugin_sdk::{
    commands::{
        Category, Command, Context, Cursor, Handler, JobProvider, Origin, Project, Receipt,
        Registration, Start, State,
    },
    valid_id,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

#[cfg(feature = "ui-test")]
pub(crate) mod fixture;
#[cfg(test)]
mod tests;

static REGISTRY: OnceLock<&'static [Registration]> = OnceLock::new();
const MISMATCH: &str = "原生插件与已审核的服务快照不匹配，请检查安装包与桌面版本";
const INVALID: &str = "原生插件的命令或任务声明不匹配";
const BAD_REPLY: &str = "原生插件返回的任务回执无效";

pub(crate) fn install(entries: &'static [Registration]) {
    assert!(
        REGISTRY.set(entries).is_ok(),
        "command registry already installed"
    );
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn entry<'a>(entries: &'a [Registration], server: &Mcp) -> Result<Option<&'a Registration>> {
    let Some(owner) = server.owner.as_deref() else {
        return Ok(None);
    };
    let mut candidates = entries
        .iter()
        .filter(|e| e.plugin == owner && e.server == server.name);
    let Some(reg) = candidates.next() else {
        return Ok(None);
    };
    if candidates.next().is_some()
        || !manifest::namespace_id(reg.plugin)
        || !valid_id(reg.server)
        || !valid_id(reg.revision)
        || reg.commands.is_empty()
        || reg.commands.len() > 256
        || reg.fingerprints.is_empty()
        || reg.fingerprints.iter().any(|s| !valid_digest(s))
        || !matches!(server.transport, Transport::Stdio { .. })
        || server.secret_name.is_some()
        || server.options.secret_bundle.is_some()
        || server.oauth_client.is_some()
    {
        return Err(MISMATCH.into());
    }
    Ok(Some(reg))
}

/// Include the implementation in a project/category approval independently
/// of the tool descriptions, which a process could also return verbatim.
pub(super) fn linked_revision(server: &Mcp) -> Result<Option<&'static str>> {
    Ok(entry(REGISTRY.get().copied().unwrap_or_default(), server)?.map(|r| r.revision))
}

pub(super) fn bind(plugin: Option<&Plugin>, server: &Mcp) -> Result<Option<Binding>> {
    let Some(reg) = entry(REGISTRY.get().copied().unwrap_or_default(), server)? else {
        return Ok(None);
    };
    let plugin = plugin.ok_or(MISMATCH)?;
    Binding::review(reg, plugin, server).map(Some)
}

struct Method {
    command: Command,
    schema: Value,
    job: Option<String>,
}

pub(super) struct Binding {
    methods: BTreeMap<&'static str, Method>,
    project: bool,
    conversation: bool,
    namespace: String,
}

impl Binding {
    fn review(reg: &Registration, plugin: &Plugin, service: &Mcp) -> Result<Self> {
        if plugin.id != reg.plugin || plugin.worker.is_some() {
            return Err(MISMATCH.into());
        }
        let fingerprint = worker::fingerprint(&plugin.dir)?;
        if !reg.fingerprints.contains(&fingerprint.as_str()) {
            return Err(MISMATCH.into());
        }
        let doc = manifest::Manifest::load(&plugin.dir)?.ok_or(MISMATCH)?;
        let Some(Transport::Stdio { argv }) = doc.mcp.as_ref().and_then(|m| m.get(reg.server))
        else {
            return Err(MISMATCH.into());
        };
        let Transport::Stdio { argv: installed } = &service.transport else {
            return Err(MISMATCH.into());
        };
        if doc.id != plugin.id
            || doc.version != plugin.version
            || doc.declarations != plugin.declarations
            || installed.len() != argv.len()
        {
            return Err(MISMATCH.into());
        }
        for (arg, live) in argv.iter().zip(installed) {
            let same = match manifest::package_arg(arg, &plugin.dir)? {
                Some(relative) => plugin.dir.join(relative) == Path::new(live),
                None => arg == live,
            };
            if !same {
                return Err(MISMATCH.into());
            }
        }
        let d = &plugin.declarations;
        let tools = d.tools.get(reg.server).ok_or(INVALID)?;
        if tools.len() != reg.commands.len()
            || d.ui
                .as_ref()
                .is_some_and(|ui| ui.provider.server == reg.server)
        {
            return Err(INVALID.into());
        }
        let mut methods = BTreeMap::new();
        for &command in reg.commands {
            let spec = tools.get(command.name).ok_or(INVALID)?;
            if spec
                .category
                .is_none_or(|c| c.key() != command.category.as_str())
                || command.input.len() > 65536
                || command.description.trim().is_empty()
                || command.description.len() > 4096
                || command.description.contains('\0')
            {
                return Err(INVALID.into());
            }
            let schema: Value = serde_json::from_str(command.input).map_err(|_| INVALID)?;
            if !valid_input_schema(&schema)
                || command.category == Category::External
                    && spec.target.as_ref().is_none_or(|target| {
                        schema["properties"][target.argument.as_str()]["type"] != "string"
                    })
            {
                return Err(INVALID.into());
            }
            let mut jobs = d.jobs.iter().filter(|job| {
                matches!(&job.provider, Provider::Mcp { server, execute }
                    if server == reg.server && execute == command.name)
            });
            let job = match (command.handler, jobs.next(), jobs.next()) {
                (Handler::Call(_), None, None) => None,
                (Handler::Job(_), Some(job), None)
                    if job.input == schema && d.surface_job(reg.server, command.name).is_some() =>
                {
                    Some(job.id.clone())
                }
                _ => return Err(INVALID.into()),
            };
            if methods
                .insert(
                    command.name,
                    Method {
                        command,
                        schema,
                        job,
                    },
                )
                .is_some()
            {
                return Err(INVALID.into());
            }
        }
        let namespace = format!(
            "{:x}",
            Sha256::digest(format!("{}\0{}", reg.plugin, reg.server))
        );
        Ok(Self {
            methods,
            project: d.wants(CallContext::Project),
            conversation: d.wants(CallContext::Conversation),
            namespace,
        })
    }

    pub(super) fn tools(&self) -> Vec<Value> {
        self.methods
            .values()
            .map(|method| {
                let command = method.command;
                json!({
                    "name": command.name,
                    "description": command.description,
                    "inputSchema": method.schema,
                    "annotations": {
                        "readOnlyHint": command.category == Category::Read,
                        "destructiveHint": command.category == Category::Destructive
                    }
                })
            })
            .collect()
    }

    pub(super) fn validate(&self, name: &str, args: &Value) -> Result<()> {
        let method = self.methods.get(name).ok_or(INVALID)?;
        if !accepts(&method.schema, args)
            || args.to_string().len() > 8192
            || args.get("_meta").is_some()
        {
            return Err("原生命令的参数不符合已审核的输入定义".into());
        }
        Ok(())
    }

    fn context(
        &self,
        caller: &Caller<'_>,
        origin: Origin,
        request_id: String,
        timeout: Duration,
    ) -> Context {
        let project = caller.project;
        let key = format!(
            "{:x}",
            Sha256::digest(project.root.as_os_str().as_encoded_bytes())
        );
        Context {
            origin,
            request_id,
            // The synthetic cwd still scopes storage, but isn't a project grant.
            project: (self.project && !caller.is_chat()).then(|| project.clone()),
            conversation: None,
            storage: caller
                .root
                .join("native-data")
                .join("services")
                .join(&self.namespace)
                .join(key),
            environment_digest: None,
            deadline: Instant::now() + timeout,
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(super) fn call(
        &self,
        caller: &Caller<'_>,
        mut params: Value,
        timeout: Duration,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Value> {
        let name = params["name"].as_str().ok_or(INVALID)?;
        self.validate(name, &params["arguments"])?;
        let command = self.methods[name].command;
        let mut context = self.context(
            caller,
            caller.origin.clone(),
            agent_core::ConversationId::new_v4().to_string(),
            timeout,
        );
        if self.conversation && context.origin == Origin::Agent {
            context.conversation = params["_meta"]["peregrine/sourceConversation"]
                .as_str()
                .map(str::to_owned);
        }
        if command.category == Category::External {
            let digest = params["_meta"]["peregrine/environmentDigest"]
                .as_str()
                .filter(|digest| valid_digest(digest) && !caller.is_chat())
                .ok_or("请配置有效的项目环境后重试")?;
            context.environment_digest = Some(digest.to_owned());
        }
        let input = params["arguments"].take();
        dispatch(context, check, move |cx| {
            let data = match command.handler {
                Handler::Call(f) => f(cx, input)?,
                Handler::Job(provider) => receipt(
                    provider.start(cx, Start { input, scope: None })?,
                    "start",
                    &Cursor::default(),
                )?,
            };
            Ok(
                json!({"content":[{"type":"text","text":data.to_string()}],"structuredContent":data}),
            )
        })
    }

    pub(super) fn job(
        &self,
        caller: &Caller<'_>,
        name: &str,
        method: &str,
        params: Value,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Value> {
        let command = self.methods.get(name).ok_or(INVALID)?;
        let Handler::Job(provider) = command.command.handler else {
            return Err(INVALID.into());
        };
        let job = command.job.as_deref().ok_or(INVALID)?;
        if params["job"] != job {
            return Err(INVALID.into());
        }
        let op = method.strip_prefix("jobs.").ok_or(INVALID)?;
        let (origin, request) = if op == "describe" {
            (
                Origin::Host,
                agent_core::ConversationId::new_v4().to_string(),
            )
        } else {
            let id = params["plan"].as_u64().filter(|i| *i != 0).ok_or(INVALID)?;
            let title = params["planTitle"].as_str().map(str::to_owned);
            let request = identifier(&params["requestId"])?;
            (Origin::Plan { id, title }, request)
        };
        if op == "start" {
            self.validate(name, &params["input"])?;
        }
        let context = self.context(caller, origin, request, Duration::from_secs(30));
        let op = op.to_owned();
        let schema = command.schema.clone();
        dispatch(context, check, move |cx| {
            run_job(provider, cx, &schema, &op, params)
        })
    }
}

pub(super) struct Caller<'a> {
    pub root: &'a Path,
    pub project: &'a Project,
    pub origin: Origin,
}

impl Caller<'_> {
    pub(super) fn is_chat(&self) -> bool {
        self.project.root.starts_with(self.root.join("chats"))
            || crate::store::is_chat_dir(&self.project.root)
    }
}

fn identifier(value: &Value) -> Result<String> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 160 && !s.chars().any(char::is_control))
        .map(str::to_owned)
        .ok_or_else(|| BAD_REPLY.into())
}

fn receipt(receipt: Receipt, op: &str, cursor: &Cursor) -> Result<Value> {
    let missing = receipt.state == State::Missing;
    if missing && (op != "lookup" || receipt.handle.is_some() || receipt.progress.is_some()) {
        return Err(BAD_REPLY.into());
    }
    if !missing {
        let handle = receipt.handle.as_deref().ok_or(BAD_REPLY)?;
        if handle.is_empty()
            || handle.len() > 160
            || handle.chars().any(char::is_control)
            || cursor.handle.as_deref().is_some_and(|prev| prev != handle)
            || (receipt.cursor < cursor.cursor
                && (receipt.cursor != 0 || receipt.progress.is_some()))
            || receipt.progress.as_ref().is_some_and(|p| {
                p["run"]["runId"] != handle || p["run"]["state"] != receipt.state.as_str()
            })
            || (op == "result"
                && !matches!(
                    receipt.state,
                    State::Passed
                        | State::Failed
                        | State::Error
                        | State::Cancelled
                        | State::Interrupted
                ))
        {
            return Err(BAD_REPLY.into());
        }
    }
    Ok(receipt.into_value())
}

fn run_job(
    provider: &dyn JobProvider,
    cx: &Context,
    schema: &Value,
    op: &str,
    mut params: Value,
) -> Result<Value> {
    if op == "describe" {
        let offer = provider.describe(cx)?;
        if offer.scope.trim().is_empty()
            || offer.scope.chars().count() > 512
            || offer.scope.chars().any(char::is_control)
            || offer.presets.len() > 64
            || offer.presets.iter().any(|p| {
                p.title.trim().is_empty()
                    || p.title.len() > 256
                    || p.title.chars().any(char::is_control)
                    || !accepts(schema, &p.input)
                    || p.input.get("_meta").is_some()
                    || p.input.to_string().len() > 8192
            })
        {
            return Err(INVALID.into());
        }
        return Ok(offer.into_value());
    }
    let cursor = Cursor {
        cursor: params["cursor"].as_u64().ok_or(INVALID)?,
        handle: if params["handle"].is_null() {
            None
        } else {
            Some(identifier(&params["handle"])?)
        },
    };
    let output = match op {
        "start" if cursor.handle.is_none() => {
            let scope = params["scope"].as_str().ok_or(INVALID)?.to_owned();
            provider.start(
                cx,
                Start {
                    input: params["input"].take(),
                    scope: Some(scope),
                },
            )?
        }
        "lookup" if cursor.handle.is_none() => provider.lookup(cx, cursor.clone())?,
        "cancel" if cursor.handle.is_some() => provider.cancel(cx, cursor.clone())?,
        "status" if cursor.handle.is_some() => provider.status(cx, cursor.clone())?,
        "result" if cursor.handle.is_some() => provider.result(cx, cursor.clone())?,
        _ => return Err(INVALID.into()),
    };
    receipt(output, op, &cursor)
}

// Native handlers are trusted but fallible. Timed-out work still occupies a
// slot until it exits. Never retry a write on a panic, timeout or lost reply.
fn dispatch(
    cx: Context,
    check: &dyn Fn() -> Result<()>,
    work: impl FnOnce(&Context) -> Result<Value> + Send + 'static,
) -> Result<Value> {
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    struct Slot;
    impl Drop for Slot {
        fn drop(&mut self) {
            ACTIVE.fetch_sub(1, Ordering::Release);
        }
    }
    check()?;
    cx.check()?;
    ACTIVE
        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < 32).then_some(n + 1)
        })
        .map_err(|_| "原生命令繁忙，请稍后重试")?;
    let slot = Slot;
    let (tx, rx) = mpsc::sync_channel(1);
    let cancellation = cx.cancelled.clone();
    let deadline = cx.deadline;
    std::thread::Builder::new()
        .name("plugin-command".into())
        .spawn(move || {
            let _slot = slot;
            let reply = catch_unwind(AssertUnwindSafe(|| {
                cx.check()?;
                let value = work(&cx)?;
                cx.check()?;
                if serde_json::to_vec(&value).map_err(err)?.len() >= 4 * 1024 * 1024 {
                    return Err("原生命令结果超过大小限制".into());
                }
                Ok(value)
            }))
            .unwrap_or_else(|_| Err("原生命令异常退出，操作结果待核对".into()));
            let _ = tx.send(reply);
        })
        .map_err(err)?;
    loop {
        if let Err(e) = check() {
            cancellation.store(true, Ordering::Release);
            return Err(e);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            cancellation.store(true, Ordering::Release);
            return Err("原生命令超时，操作结果待核对".into());
        }
        match rx.recv_timeout(remaining.min(Duration::from_millis(40))) {
            Ok(result) => {
                check()?;
                return result;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("原生命令连接中断，操作结果待核对".into());
            }
        }
    }
}
