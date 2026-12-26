use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read as _, Write as _};
use std::io::{Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex, TryLockError,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use agent_core::{Output, Process, Spawn};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[cfg(test)]
use super::Scope;
use super::{
    Library, Mcp, PluginGrants, Result, Transport, err, knowledge, memory, native_commands, read_json,
};
use super::approval::{ToolCall, WaitMode};
use dolina_plugin_sdk::commands::{Origin, Project as CommandProject};

mod push_stream;
#[cfg(test)]
mod http_tests;
use push_stream::{PushStream, SseEvent};

const HANDSHAKE_TIME: Duration = Duration::from_secs(10);
const CALL_TIME: Duration = Duration::from_secs(60);
const FRAME_LIMIT: u64 = 4 * 1024 * 1024;
const LIST_CHANGED: &str = "notifications/tools/list_changed";
const ROOTS_CHANGED: &str = "notifications/roots/list_changed";
const TOOLS_CACHE_AGE: Duration = Duration::from_secs(30);

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Target {
    Handoff(crate::session::handoff_context::Source),
    Questions { gate: super::approval::Client },
    Work { gate: super::approval::Client },
    Schedules {root:PathBuf,project:PathBuf,providers:Vec<String>},
    Knowledge {
        root: PathBuf,
        project: PathBuf,
        disabled: BTreeSet<String>,
        #[serde(default)]
        plugin_on: PluginGrants,
    },
    Memory {
        root: PathBuf,
        #[serde(default)]
        extra: Vec<PathBuf>,
        project: PathBuf,
        /// The agent the conversation runs, by id.
        #[serde(default)]
        agent: String,
        read_only: bool,
    },
    Computer {
        root: PathBuf,
        grant: super::computer::Grant,
        gate: super::approval::Client,
    },
    Images {
        root: PathBuf,
        project: PathBuf,
    },
    Proxy {
        root: PathBuf,
        project: PathBuf,
        /// The agent the conversation runs, by id.
        #[serde(default)]
        agent: String,
        servers: Vec<Mcp>,
        #[serde(default)]
        plugin_on: PluginGrants,
        merged: bool,
        #[serde(default)]
        gate: Option<super::approval::Client>,
        #[serde(default)]
        read_only: bool,
    },
    Tasks(crate::task_sources::AgentSource),
    /// 主 Agent 自动调用: calls go back to the window that started the conversation.
    Crew {
        endpoint: crate::crew::call::Endpoint,
        conversation: String,
        #[serde(default)]
        development: bool,
        #[serde(default)]
        delegation: bool,
        // Derived from the parent, independent of isolated development support.
        #[serde(default)]
        read_only: bool,
        #[serde(default = "crew_roles_default")]
        roles: bool,
    },
}

enum Wire {
    Stdio {
        process: Process,
        output: async_channel::Receiver<Output>,
    },
    Http {
        client: reqwest::blocking::Client,
        url: String,
        session: Option<String>,
        protocol: Option<String>,
        oauth: Option<super::oauth::Binding>,
        headers: reqwest::header::HeaderMap,
    },
}

struct Upstream {
    wire: Wire,
    _node: Option<crate::plugins::node_runtime::Node>,
    next: u64,
    tool_catalog: Arc<Mutex<ToolCatalog>>,
    push: Option<PushStream>,
    session_expired: bool,
    capabilities: Value,
    /// Directories answered to `roots/list`. `None` means the client does not offer roots to this server.
    roots: Option<Vec<PathBuf>>,
}

#[derive(Default)]
struct ToolCatalog {
    notifications: bool,
    generation: u64,
    latest: Option<(Instant, Vec<Value>)>,
}

impl ToolCatalog {
    fn observe(&mut self, frame: &Value) {
        if frame["method"] == LIST_CHANGED && frame.get("id").is_none() {
            self.invalidate();
        }
    }

    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.latest = None;
    }
}

fn read_line(reader: &mut impl BufRead) -> Result<Option<String>> {
    let mut line = String::new();
    let bytes = reader
        .take(FRAME_LIMIT + 1)
        .read_line(&mut line)
        .map_err(err)?;
    if bytes as u64 > FRAME_LIMIT {
        return Err("MCP 帧超过 4 MB".into());
    }
    Ok((bytes != 0).then_some(line))
}

impl Upstream {
    fn open(transport: &Transport, cwd: &Path, secret: Option<(&str, &str)>) -> Result<Self> {
        Self::open_auth(transport, cwd, &secret.into_iter().collect::<Vec<_>>(), None, false, None, &|_| Ok(()))
    }

    fn open_auth(
        transport: &Transport,
        cwd: &Path,
        secrets: &[(&str, &str)],
        oauth: Option<super::oauth::Binding>,
        clean: bool,
        roots: Option<Vec<PathBuf>>,
        on_spawn: &dyn Fn(&Process) -> Result<()>,
    ) -> Result<Self> {
        let wire = match transport {
            Transport::Stdio { argv } => {
                let (program, args) = argv.split_first().ok_or("MCP 服务没有启动命令")?;
                let mut env: Vec<_> = secrets.iter().copied()
                    .map(|(name, value)| (name.to_owned(), value.to_owned()))
                    .collect();
                if clean {
                    let path = std::env::join_paths(std::env::split_paths(agent_core::agent_path()).filter(|path| path.is_absolute()))
                        .map_err(err)?;
                    env.push(("PATH".into(), path.to_string_lossy().into_owned()));
                }
                let spawn = Spawn {
                    program: PathBuf::from(program),
                    args: args.to_owned(),
                    env,
                    cwd: cwd.to_owned(),
                };
                let (process, output) = if clean { Process::spawn_clean(&spawn) } else { Process::spawn(&spawn) }.map_err(err)?;
                on_spawn(&process)?;
                Wire::Stdio { process, output }
            }
            Transport::Plugin { manifest, sha256, .. } => {
                let spawn = Spawn {
                    program: super::headless_program()?,
                    args: vec![
                        "--plugin-host".into(),
                        manifest.to_str().ok_or("插件路径不是 UTF-8")?.into(),
                        sha256.clone(),
                    ],
                    env: Vec::new(),
                    cwd: manifest.parent().ok_or("缺少插件目录")?.to_owned(),
                };
                let (process, output) = Process::spawn_clean(&spawn).map_err(err)?;
                on_spawn(&process)?;
                Wire::Stdio { process, output }
            }
            Transport::Http { url } => {
                let mut headers = reqwest::header::HeaderMap::new();
                for &(name, secret) in secrets {
                    let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
                        .map_err(|_| "MCP 请求头名称无效")?;
                    let mut secret = reqwest::header::HeaderValue::from_str(secret)
                        .map_err(|_| "MCP 请求头值无效")?;
                    secret.set_sensitive(true);
                    headers.insert(name, secret);
                }
                let client = reqwest::blocking::Client::builder()
                    .timeout(CALL_TIME)
                    .redirect(reqwest::redirect::Policy::none())
                    .default_headers(headers.clone())
                    .build()
                    .map_err(err)?;
                Wire::Http {
                    client,
                    url: url.clone(),
                    session: None,
                    protocol: None,
                    oauth,
                    headers,
                }
            }
        };
        let roots = roots.filter(|_| matches!(wire, Wire::Stdio { .. }));
        let mut server = Self { wire, _node: None, next: 1, tool_catalog: Default::default(), push: None, session_expired: false, capabilities: Value::Null, roots };
        server.initialize(&|| Ok(()))?;
        Ok(server)
    }

    fn initialize(&mut self, check: &dyn Fn() -> Result<()>) -> Result<()> {
        self.push = None;
        self.tool_catalog = Default::default();
        self.session_expired = false;
        if let Wire::Http { session, protocol, .. } = &mut self.wire {
            *session = None;
            *protocol = None;
        }
        let client_capabilities = if self.roots.is_some() { json!({"roots":{"listChanged":true}}) } else { json!({}) };
        let init = self.call_checked(
            "initialize",
            json!({"protocolVersion":"2025-03-26","capabilities":client_capabilities,
            "clientInfo":{"name":"Dolina","version":env!("CARGO_PKG_VERSION")}}),
            HANDSHAKE_TIME, check,
        )?;
        let changes = init["capabilities"]["tools"]["listChanged"] == true;
        self.capabilities = init["capabilities"].clone();
        if let Wire::Http { protocol, .. } = &mut self.wire {
            *protocol = init["protocolVersion"].as_str().map(str::to_owned);
        }
        self.exchange(
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            None, HANDSHAKE_TIME, check,
        )?;
        if changes {
            match &self.wire {
                Wire::Stdio { .. } => self.tool_catalog.lock().map_err(err)?.notifications = true,
                Wire::Http { url, session, protocol, oauth, headers, .. } => {
                    self.push = PushStream::start(url, session.as_deref(), protocol.as_deref(), oauth.clone(), headers.clone(), self.tool_catalog.clone());
                }
            }
        }
        Ok(())
    }

    /// Tells a server offered roots that the conversation project's directories changed.
    fn update_roots(&mut self, dirs: Vec<PathBuf>) -> Result<()> {
        if self.roots.as_ref().is_none_or(|roots| *roots == dirs) {
            return Ok(());
        }
        self.roots = Some(dirs);
        if let Wire::Stdio { process, .. } = &mut self.wire {
            process.write(&json!({"jsonrpc":"2.0","method":ROOTS_CHANGED})).map_err(err)?;
        }
        Ok(())
    }

    fn roots_reply(roots: Option<&Vec<PathBuf>>, request: &Value) -> Value {
        let Some(roots) = roots else {
            return json!({"jsonrpc":"2.0","id":request["id"],"error":{"code":-32601,"message":"Method not found"}});
        };
        let roots: Vec<Value> = roots
            .iter()
            .filter_map(|dir| {
                let uri = reqwest::Url::from_file_path(dir).ok()?;
                let name = dir.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                Some(json!({"uri": uri.as_str(), "name": name}))
            })
            .collect();
        json!({"jsonrpc":"2.0","id":request["id"],"result":{"roots":roots}})
    }

    #[cfg(test)]
    fn call(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        self.call_checked(method, params, timeout, &|| Ok(()))
    }

    fn call_checked(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Value> {
        let id = self.next;
        self.next += 1;
        let frame = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        let reply = if method == "tools/call"
            && let Wire::Http {
                client,
                url,
                session,
                protocol,
                oauth, headers,
            } = &self.wire
        {
            check()?;
            let fresh = || Upstream {
                _node: None,
                wire: Wire::Http {
                    client: client.clone(),
                    url: url.clone(),
                    session: session.clone(),
                    protocol: protocol.clone(),
                    oauth: oauth.clone(), headers: headers.clone(),
                },
                next: 0,
                tool_catalog: self.tool_catalog.clone(), push: None, session_expired: false,
                capabilities: self.capabilities.clone(),
                roots: None,
            };
            let mut request = fresh();
            let (send, receive) = std::sync::mpsc::sync_channel(1);
            let stopping = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let worker_stop = stopping.clone();
            std::thread::spawn(move || {
                let _ = send.send(request.exchange(frame, Some(id), timeout, &|| {
                    if worker_stop.load(std::sync::atomic::Ordering::Acquire) {
                        Err("本轮已停止".into())
                    } else {
                        Ok(())
                    }
                }));
            });
            loop {
                match receive.recv_timeout(Duration::from_millis(160)) {
                    Ok(result) => break result?,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        return Err("MCP HTTP 响应提前结束".into());
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if let Err(error) = check() {
                            stopping.store(true, std::sync::atomic::Ordering::Release);
                            let mut cancel = fresh();
                            std::thread::spawn(move || {
                                let _ = cancel.exchange(
                                    json!({"jsonrpc":"2.0","method":"notifications/cancelled",
                                "params":{"requestId":id,"reason":"Turn stopped"}}),
                                    None,
                                    HANDSHAKE_TIME,
                                    &|| Ok(()),
                                );
                            });
                            return Err(error);
                        }
                    }
                }
            }
        } else {
            self.exchange(frame, Some(id), timeout, check)?
        }
        .ok_or("MCP 服务没有回复")?;
        check()?;
        if let Some(error) = reply["error"]["message"].as_str() {
            return Err(error.chars().take(300).collect());
        }
        reply
            .get("result")
            .cloned()
            .ok_or_else(|| "MCP 服务返回了无效结果".into())
    }

    fn exchange(
        &mut self,
        frame: Value,
        id: Option<u64>,
        timeout: Duration,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Option<Value>> {
        check()?;
        match &mut self.wire {
            Wire::Stdio { process, output } => {
                process.write(&frame).map_err(err)?;
                let Some(id) = id else {
                    return Ok(None);
                };
                let deadline = Instant::now() + timeout;
                let mut next_check = Instant::now() + Duration::from_millis(160);
                loop {
                    match output.try_recv() {
                        Ok(Output::Frame { frame, .. })
                            if frame["id"].as_u64() == Some(id)
                                && frame.get("method").is_none() =>
                        {
                            return Ok(Some(frame));
                        }
                        Ok(Output::Frame { frame, .. })
                            if frame["method"] == "roots/list" && frame.get("id").is_some() =>
                        {
                            process.write(&Self::roots_reply(self.roots.as_ref(), &frame)).map_err(err)?;
                        }
                        Ok(Output::Frame { frame, .. }) => self.tool_catalog.lock().map_err(err)?.observe(&frame),
                        Ok(Output::Exit(_)) | Err(async_channel::TryRecvError::Closed) => {
                            return Err("MCP 进程提前退出".into());
                        }
                        _ => {}
                    }
                    if Instant::now() >= deadline {
                        return Err("等待 MCP 服务响应超时".into());
                    }
                    if Instant::now() >= next_check {
                        if let Err(error) = check() {
                            let _ = process.write(&json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":id,"reason":"Turn stopped"}}));
                            return Err(error);
                        }
                        next_check = Instant::now() + Duration::from_millis(160);
                    }
                    std::thread::sleep(Duration::from_millis(8));
                }
            }
            Wire::Http {
                client,
                url,
                session,
                protocol,
                oauth, ..
            } => {
                let mut request = client
                    .post(&*url)
                    .timeout(timeout)
                    .header("accept", "application/json, text/event-stream")
                    .json(&frame);
                if let Some(session) = session {
                    request = request.header("mcp-session-id", session.as_str());
                }
                if let Some(protocol) = protocol {
                    request = request.header("mcp-protocol-version", protocol.as_str());
                }
                let bearer = oauth
                    .as_ref()
                    .map(super::oauth::Binding::header)
                    .transpose()?
                    .flatten();
                if let Some(bearer) = &bearer {
                    let mut header = reqwest::header::HeaderValue::from_str(bearer)
                        .map_err(|_| "OAuth 请求头无效")?;
                    header.set_sensitive(true);
                    request = request.header(reqwest::header::AUTHORIZATION, header);
                }
                check()?;
                let reply = request.send().map_err(|error| err(error.without_url()))?;
                if reply.status() == reqwest::StatusCode::UNAUTHORIZED {
                    if let (Some(oauth), Some(bearer)) = (oauth, bearer) {
                        oauth.invalidate(&bearer);
                    }
                    return Err(super::oauth::LOGIN_REQUIRED.into());
                }
                if reply.status() == reqwest::StatusCode::NOT_FOUND && session.is_some() {
                    self.session_expired = true;
                }
                if !reply.status().is_success() {
                    return Err(format!("MCP HTTP 服务返回 {}", reply.status().as_u16()));
                }
                if frame["method"] == "initialize" {
                    *session = reply
                        .headers()
                        .get("mcp-session-id")
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned);
                }
                let Some(id) = id else {
                    return Ok(None);
                };
                if reply
                    .headers()
                    .get("content-type")
                    .and_then(|value| value.to_str().ok())
                    .is_some_and(|value| value.starts_with("text/event-stream"))
                {
                    let mut stream = BufReader::new(reply);
                    let mut event = SseEvent::default();
                    while let Some(line) = read_line(&mut stream)? {
                        if let Some(value) = event.line(&line, &mut None)? {
                            if value["id"].as_u64() == Some(id) && value.get("method").is_none() {
                                return Ok(Some(value));
                            }
                            self.tool_catalog.lock().map_err(err)?.observe(&value);
                        }
                    }
                    return Err("MCP 事件流在返回结果前结束".into());
                }
                let mut content = Vec::new();
                reply
                    .take(FRAME_LIMIT + 1)
                    .read_to_end(&mut content)
                    .map_err(err)?;
                if content.len() > FRAME_LIMIT as usize {
                    return Err("MCP 响应太大".into());
                }
                let value: Value = serde_json::from_slice(&content).map_err(err)?;
                if value["id"].as_u64() != Some(id) {
                    return Err("MCP 响应 ID 不匹配".into());
                }
                Ok(Some(value))
            }
        }
    }

    fn tools(&mut self) -> Result<Vec<Value>> {
        self.tools_checked(&|| Ok(()))
    }

    fn list_tools(&mut self) -> Result<Vec<Value>> {
        if let Wire::Stdio { output, .. } = &self.wire {
            let mut catalog = self.tool_catalog.lock().map_err(err)?;
            if catalog.notifications {
                let mut drained = false;
                for _ in 0..128 {
                    match output.try_recv() {
                        Ok(Output::Frame { frame, .. }) => catalog.observe(&frame),
                        Ok(Output::Exit(_)) | Err(async_channel::TryRecvError::Closed) => return Err("MCP 进程提前退出".into()),
                        Err(async_channel::TryRecvError::Empty) => { drained = true; break; }
                        Ok(_) => {}
                    }
                }
                if !drained { catalog.invalidate(); }
            }
        }
        let source = self.tool_catalog.clone();
        let generation = {
            let catalog = source.lock().map_err(err)?;
            if catalog.notifications && let Some((at, tools)) = &catalog.latest && at.elapsed() < TOOLS_CACHE_AGE {
                return Ok(tools.clone());
            }
            catalog.generation
        };
        let tools = self.tools()?;
        let mut catalog = self.tool_catalog.lock().map_err(err)?;
        if Arc::ptr_eq(&source, &self.tool_catalog) && catalog.notifications
            && generation == catalog.generation && tools.len() <= 256
            && serde_json::to_vec(&tools).is_ok_and(|bytes| bytes.len() <= 256 * 1024)
        {
            catalog.latest = Some((Instant::now(), tools.clone()));
        }
        Ok(tools)
    }

    fn tools_checked(&mut self, check: &dyn Fn() -> Result<()>) -> Result<Vec<Value>> {
        let result = self.fetch_pages(check);
        if self.session_expired && result.is_err() {
            self.initialize(check)?;
            return self.fetch_pages(check);
        }
        result
    }

    fn fetch_pages(&mut self, check: &dyn Fn() -> Result<()>) -> Result<Vec<Value>> {
        let mut tools = Vec::new();
        let mut cursor = None;
        for _ in 0..8 {
            let params =
                cursor.map_or_else(|| json!({}), |cursor: String| json!({"cursor":cursor}));
            let result = self.call_checked("tools/list", params, HANDSHAKE_TIME, check)?;
            tools.extend(
                result["tools"]
                    .as_array()
                    .ok_or("MCP 工具列表格式错误")?
                    .iter()
                    .cloned(),
            );
            cursor = result["nextCursor"].as_str().map(str::to_owned);
            if cursor.is_none() {
                return Ok(tools);
            }
        }
        Err("MCP 工具列表超过分页上限".into())
    }
}

#[derive(Debug, Clone)]
pub(super) struct ToolSummary {
    pub name: String,
    pub description: String,
    pub read_only: bool,
}

pub(super) fn probe(
    transport: &Transport,
    cwd: &Path,
    secret: Option<(&str, &str)>,
) -> Result<Vec<ToolSummary>> {
    describe(Upstream::open(transport, cwd, secret)?)
}

pub(super) fn probe_fields(transport: &Transport, cwd: &Path, fields: &[(String,String)]) -> Result<Vec<ToolSummary>> {
    let secrets = fields.iter().map(|(k,v)| (k.as_str(),v.as_str())).collect::<Vec<_>>();
    describe(Upstream::open_auth(transport,cwd,&secrets,None,false,None,&|_| Ok(()))?)
}

pub(super) fn probe_saved(root: &Path, server: &Mcp, cwd: &Path) -> Result<Vec<ToolSummary>> {
    if !super::sharing::safe_source(server) {
        return Err("来源命令需要手动配置，请停止共享后手动添加".into());
    }
    if native_commands::linked_revision(server)?.is_some() {
        let library = Library::load(root)?;
        let plugin = library.plugins.iter().find(|p| Some(&p.id) == server.owner.as_ref());
        let native = native_commands::bind(plugin, server)?.ok_or("没有匹配的原生服务")?;
        return Ok(descriptions(&native.tools()));
    }
    describe(open_saved(root, server, cwd)?)
}

fn record_capabilities(root: &Path, server: &str, capabilities: &Value) -> Result<()> {
    let dir = root.join("mcp");
    fs::create_dir_all(&dir).map_err(err)?;
    let line = json!({
        "server": server,
        "resources": capabilities.get("resources").is_some_and(|v| !v.is_null()),
        "prompts": capabilities.get("prompts").is_some_and(|v| !v.is_null()),
        "at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    });
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("capabilities.jsonl"))
        .map_err(err)?;
    use std::io::Write;
    writeln!(file, "{line}").map_err(err)?;
    Ok(())
}

fn describe(mut upstream: Upstream) -> Result<Vec<ToolSummary>> {
    Ok(descriptions(&upstream.tools()?))
}

fn descriptions(tools: &[Value]) -> Vec<ToolSummary> {
    tools
        .iter()
        .filter_map(|tool| {
            Some(ToolSummary {name: tool["name"].as_str()?.to_owned(), description: tool["description"].as_str().unwrap_or_default().to_owned(), read_only: read_only_tool(tool)})
        })
        .collect()
}

pub(super) fn saved_secret(server: &Mcp) -> Result<Option<(&str, String)>> {
    let Some(key) = server.secret_name.as_deref() else {
        return Ok(None);
    };
    let paths = crate::model_config::Paths::detect();
    crate::model_config::keychain_get(&paths, &super::mcp_key_id(&server.name, key))
        .map(|secret| Some((key, secret)))
        .ok_or_else(|| "无法从钥匙串读取该服务的密钥".into())
}

fn read_only_tool(tool: &Value) -> bool {
    tool["annotations"]["readOnlyHint"] == true && tool["annotations"]["destructiveHint"] != true
}

fn visible_tool(server: &Mcp, tool: &Value, writes: bool) -> bool {
    let name = tool["name"].as_str().unwrap_or_default();
    // A memory service reads in group conversations and when the conversation
    // is read-only by name, not by trusting the service's own annotations.
    let reads = if super::same_server(&server.name, memory::SERVICE) {
        matches!(name, "memory_search" | "memory_context")
    } else {
        read_only_tool(tool)
    };
    !name.is_empty() && (reads || writes && server.ask_writes)
        && !server.blocked.contains(name) && server.listed_tool(name)
}

// Installing a new plugin version moves its executable to a new snapshot
// directory. The running conversation adopts the reviewed replacement instead
// of rejecting every call until the next turn.
fn upgraded_plugin(live: &Mcp, requested: &Mcp) -> bool {
    live.owner.is_some() && live.owner == requested.owner
        && matches!((&live.transport, &requested.transport),
            (Transport::Stdio { .. }, Transport::Stdio { .. }) | (Transport::Plugin { .. }, Transport::Plugin { .. }))
}

fn active_server<'a>(
    library: &'a Library, requested: &Mcp, project: &Path, grants: &PluginGrants,
) -> Option<&'a Mcp> {
    library.mcp.iter().find(|live| {
        live.name == requested.name
            && (live.transport == requested.transport || upgraded_plugin(live, requested))
            && live.owner == requested.owner
            && live.secret_name == requested.secret_name
            && live.oauth_client == requested.oauth_client
            && live.options.imported_from == requested.options.imported_from
            && super::sharing::safe_source(live)
            && live.options.agents == requested.options.agents
            && live.options.manual == requested.options.manual
            && live.options.secret_bundle == requested.options.secret_bundle
            && live.on
            && live.scope.includes(project)
            && library.owner_active(live.owner.as_deref(), project, grants)
    })
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct PoolKey {
    root: PathBuf,
    project: PathBuf,
    session: Option<PathBuf>,
    config: String,
    managed_http: Option<String>,
}

// Plugin upgrades can replace an absolute executable path without changing
// the service name or version. Only the old package's stdio connection retires.
struct PluginStdio {
    owner: String,
    name: String,
    argv: Vec<String>,
}

impl PluginStdio {
    fn from_server(server: &Mcp) -> Option<Self> {
        let Transport::Stdio { argv } = &server.transport else { return None };
        Some(Self { owner: server.owner.clone()?, name: server.name.clone(), argv: argv.clone() })
    }

    fn matches(&self, server: &Mcp) -> bool {
        server.owner.as_ref() == Some(&self.owner) && server.name == self.name
            && matches!(&server.transport, Transport::Stdio { argv } if *argv == self.argv)
    }
}

struct Pooled {
    plugin_stdio: Option<PluginStdio>,
    retired: AtomicBool,
    turns: Mutex<VecDeque<Arc<()>>>,
    upstream: Mutex<Option<Upstream>>,
    process: Mutex<Option<Process>>,
    detached: Mutex<Instant>,
    idle: Option<Duration>,
}

// A completion subscription can renew faster than a blocked caller's next
// cancellation check. Give each exchange a place in line, not each broker:
// the next slice must queue behind callers already waiting on this wire.
struct WireTurn<'a> {
    slot: &'a Pooled,
    ticket: Arc<()>,
}

impl<'a> WireTurn<'a> {
    fn join(slot: &'a Pooled) -> Result<Self> {
        let ticket = Arc::new(());
        slot.turns.lock().map_err(err)?.push_back(ticket.clone());
        Ok(Self { slot, ticket })
    }

    fn first(&self) -> Result<bool> {
        Ok(self.slot.turns.lock().map_err(err)?.front()
            .is_some_and(|ticket| Arc::ptr_eq(ticket, &self.ticket)))
    }
}

impl Drop for WireTurn<'_> {
    fn drop(&mut self) {
        // Cancellation and timeouts can remove a waiter from any position.
        if let Ok(mut turns) = self.slot.turns.lock() {
            turns.retain(|ticket| !Arc::ptr_eq(ticket, &self.ticket));
        }
    }
}

impl Pooled {
    fn release_retired_stdio(&self) {
        if self.plugin_stdio.is_some() && self.retired.load(Ordering::Acquire)
            && let Ok(mut wire) = self.upstream.try_lock()
        {
            wire.take();
            if let Ok(mut process) = self.process.lock() { process.take(); }
        }
    }
}

struct ReleaseRetiredStdio<'a>(&'a Pooled);

impl Drop for ReleaseRetiredStdio<'_> {
    fn drop(&mut self) {
        self.0.release_retired_stdio();
    }
}

static POOL: Mutex<BTreeMap<PoolKey, Arc<Pooled>>> = Mutex::new(BTreeMap::new());
static POOL_CLOSED: AtomicBool = AtomicBool::new(false);

fn trim_pool(pool: &mut BTreeMap<PoolKey, Arc<Pooled>>, now: Instant) {
    pool.retain(|_, slot| {
        Arc::strong_count(slot) > 1
            || slot.idle.is_none_or(|idle| {
                slot.detached
                    .lock()
                    .is_ok_and(|at| now.saturating_duration_since(*at) < idle)
            })
    });
}

// A new login can change the visible tools even when the endpoint and client ID stay the same.
pub(super) fn retire_http(root: &Path, name: &str) {
    let root = super::canonical(root);
    if let Ok(mut pool) = POOL.lock() {
        pool.retain(|key, slot| {
            if key.root != root || key.managed_http.as_deref() != Some(name) { return true; }
            slot.retired.store(true, Ordering::Release);
            if let Ok(mut wire) = slot.upstream.try_lock() { wire.take(); }
            false
        });
    }
}

pub(super) fn retire_replaced_stdio(root: &Path, current: &[Mcp]) {
    let root = super::canonical(root);
    if let Ok(mut pool) = POOL.lock() {
        pool.retain(|key, slot| {
            let Some(previous) = &slot.plugin_stdio else { return true };
            if key.root != root || current.iter().any(|mcp| previous.matches(mcp)) {
                return true;
            }
            // Do not interrupt a running call. Its owner releases both handles
            // in with_upstream after reading the response, without replaying it.
            slot.retired.store(true, Ordering::Release);
            slot.release_retired_stdio();
            false
        });
    }
}

pub(super) fn reap_pool() {
    if let Ok(mut pool) = POOL.lock() {
        trim_pool(&mut pool, Instant::now());
    }
}

pub(crate) fn shutdown_pool() {
    POOL_CLOSED.store(true, Ordering::Release);
    if let Ok(mut pool) = POOL.lock() {
        for slot in std::mem::take(&mut *pool).into_values() {
            slot.retired.store(true, Ordering::Release);
            if let Ok(mut wire) = slot.upstream.try_lock() { wire.take(); }
            if let Ok(mut process) = slot.process.lock()
                && let Some(process) = process.take()
            {
                process.kill();
            }
        }
    }
}

// Both transports use the same descriptor checks, approvals, audit record
// and success notification. The native branch never leases an MCP process.
enum CommandEndpoint<'a> {
    Process(&'a mut Upstream),
    Native(native_commands::Binding, native_commands::Caller<'a>),
}

impl CommandEndpoint<'_> {
    fn tools_checked(&mut self, check: &dyn Fn() -> Result<()>) -> Result<Vec<Value>> {
        match self {
            Self::Process(upstream) => upstream.tools_checked(check),
            Self::Native(binding, _) => {
                check()?;
                Ok(binding.tools())
            }
        }
    }

    fn invoke(
        &mut self,
        params: Value,
        timeout: Duration,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Value> {
        match self {
            Self::Process(upstream) => upstream.call_checked("tools/call", params, timeout, check),
            Self::Native(binding, caller) => binding.call(caller, params, timeout, check),
        }
    }
}

// A page job has host provenance but no gesture. It uses the same visibility
// and project approval rules as an ordinary tool.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CallerMode {
    Agent,
    HostRead,
    HostJob,
    Button,
}

pub(super) struct Broker {
    root: PathBuf,
    project: PathBuf,
    session: PathBuf,
    conversation: String,
    servers: Vec<Mcp>,
    plugin_on: PluginGrants,
    project_reviews: BTreeMap<String, super::project_sources::Review>,
    read_only: bool,
    caller: CallerMode,
    projection: bool,
    extra_dirs: Vec<PathBuf>,
    /// Display name of the project in Dolina's sidebar.
    project_name: String,
    leases: Mutex<BTreeMap<String, Arc<Pooled>>>,
}

impl Drop for Broker {
    fn drop(&mut self) {
        if let Ok(leases) = self.leases.get_mut() {
            // Serialize detach with acquisitions/reaping so the idle clock starts at release.
            let _pool = POOL.lock().ok();
            for slot in std::mem::take(leases).into_values() {
                if let Ok(mut at) = slot.detached.lock() {
                    *at = Instant::now();
                }
            }
        }
        reap_pool();
    }
}

impl Broker {
    pub(super) fn new(
        root: &Path,
        project: &Path,
        session: &Path,
        conversation: &str,
        servers: Vec<Mcp>,
        read_only: bool,
    ) -> Self {
        let project = super::canonical(project);
        // Page buttons and conversation cards have no session. They still describe the saved project.
        let saved = crate::store::load_projects_at(&root.join("projects.json")).unwrap_or_default();
        let owner = crate::store::owning_project(&saved, &project).filter(|entry| super::canonical(&entry.cwd) == project);
        let project_name = owner.map_or_else(|| crate::store::project_name(&project), crate::store::Project::name);
        let extra_dirs = owner.map(|entry| entry.config.extra_dirs.clone()).unwrap_or_default();
        let broker = Self {
            root: super::canonical(root),
            project,
            session: session.to_owned(),
            conversation: conversation.into(),
            servers,
            plugin_on: PluginGrants::new(),
            project_reviews: BTreeMap::new(),
            read_only,
            caller: CallerMode::Agent,
            projection: false,
            extra_dirs: Vec::new(),
            project_name,
            leases: Mutex::new(BTreeMap::new()),
        };
        broker.with_extra_dirs(&extra_dirs)
    }

    pub(super) fn host_read(mut self) -> Self {
        self.read_only = true;
        self.caller = CallerMode::HostRead;
        self
    }

    // Job-backed projections use a second stdio client to the same service.
    // A long-running tools/call owns its wire until its response arrives.
    pub(super) fn projection(mut self, enabled: bool) -> Self {
        self.projection = enabled && self.caller == CallerMode::HostRead;
        self
    }

    pub(super) fn host_job(mut self) -> Self {
        self.caller = CallerMode::HostJob;
        self
    }

    pub(super) fn user_gesture(mut self) -> Self {
        self.caller = CallerMode::Button;
        self
    }

    // UI access is a host decision. Tool arguments cannot select this mode.
    fn hidden_from_caller(&self, plugin: Option<&super::Plugin>, server: &str, tool: &str) -> bool {
        !matches!(self.caller, CallerMode::HostRead | CallerMode::Button)
            && plugin.is_some_and(|p| p.declarations.ui_only(server, tool))
    }

    pub(super) fn with_extra_dirs(mut self, dirs: &[PathBuf]) -> Self {
        self.extra_dirs = dirs.iter().map(|dir| super::canonical(dir)).filter(|dir| *dir != self.project).collect();
        self
    }

    /// The conversation project's directories, root first.
    fn project_dirs(&self) -> Vec<&Path> {
        std::iter::once(self.project.as_path()).chain(self.extra_dirs.iter().map(PathBuf::as_path)).collect()
    }

    /// Local servers the user added, and plugin services that declare the `project` context,
    /// see the conversation project's directories as MCP roots.
    fn offered_roots(&self, server: &Mcp) -> Result<Option<Vec<PathBuf>>> {
        if self.project_reviews.contains_key(&server.name) || !matches!(server.transport, Transport::Stdio { .. }) {
            return Ok(None);
        }
        let offered = match &server.owner {
            None => true,
            Some(owner) => Library::load(&self.root)?
                .plugins
                .iter()
                .find(|plugin| &plugin.id == owner)
                .is_some_and(|plugin| plugin.declarations.wants(crate::plugins::declarative::CallContext::Project)),
        };
        Ok(offered.then(|| self.project_dirs().into_iter().map(Path::to_path_buf).collect()))
    }

    pub(super) fn with_plugin_grants(mut self, grants: PluginGrants) -> Self {
        self.plugin_on = grants;
        self
    }

    pub(super) fn with_project_reviews(mut self, reviews: BTreeMap<String, super::project_sources::Review>) -> Self {
        self.project_reviews = reviews;
        self
    }

    pub(super) fn page_request(&self,target:&super::service_ui::Target,mut params:Value)->Result<Value>{
        let server=self.server(&target.server)?;
        let check=|| {
            let library=Library::load(&self.root)?;
            let live=self.server(&target.server)?;
            if !target.authorized(&library) || server.transport!=live.transport ||
                live.owner.as_deref()!=Some(&target.plugin) || !matches!(live.transport,Transport::Stdio{..}) {
                return Err("页面来源已变化".into())
            }
            Ok(())
        };
        check()?;
        if target.project_context {
            params["project"]=json!({"root":self.project,"name":self.project_name,"dirs":self.project_dirs()});
        }
        let method=if params.get("action").is_some(){"dolina/ui/event"}else{"dolina/ui/open"};
        self.with_upstream(&server,&check,|upstream|upstream.call_checked(method,params,Duration::from_secs(8),&check))
    }

    pub(super) fn job_request(
        &self,
        name: &str,
        expected: &super::Plugin,
        execute: &str,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        let owner = expected.id.as_str();
        let (server, plugin) = self.server_with_owner(name)?;
        let check = || {
            let (live, installed) = self.server_with_owner(name)?;
            if installed.as_ref().is_none_or(|p| {
                p.dir != expected.dir || p.declarations != expected.declarations
            }) || live.owner.as_deref() != Some(owner)
                || !matches!(live.transport, Transport::Stdio { .. })
                || live.transport != server.transport
                || !live.ask_writes
                || live.options.manual
                || live.blocked.contains(execute)
                || live.allowed.as_ref().is_some_and(|list| !list.iter().any(|tool| tool == execute))
            {
                return Err("插件运行授权已变更".into());
            }
            Ok(())
        };
        check()?;
        let result = if let Some(binding) = native_commands::bind(plugin.as_ref(), &server)? {
            let project = self.command_project();
            binding.job(&self.command_caller(&project), execute, method, params, &check)
        } else {
            self.with_upstream(&server, &check, |upstream| {
                upstream.call_checked(method, params, Duration::from_secs(30), &check)
            })
        };
        if result.is_ok() && matches!(method, "jobs.start" | "jobs.cancel" | "jobs.result") {
            super::jobs::changes(&self.root, &self.project, owner, name, true);
        }
        result
    }

    fn server(&self, name: &str) -> Result<Mcp> {
        self.server_with_owner(name).map(|(server, _)| server)
    }

    // Read tool restrictions and the active transport from the same snapshot.
    fn server_with_owner(&self, name: &str) -> Result<(Mcp, Option<super::Plugin>)> {
        let requested = self
            .servers
            .iter()
            .find(|item| item.name == name)
            .ok_or("未知 MCP 服务")?;
        if let Some(review) = self.project_reviews.get(name) {
            return (requested.owner.is_none() && super::project_sources::approved(&self.root, &self.project, review))
                .then(|| (requested.clone(), None)).ok_or_else(|| "项目 MCP 审核已撤销或来源已变更".into());
        }
        let library = Library::load(&self.root)?;
        let live = active_server(&library, requested, &self.project, &self.plugin_on)
            .cloned()
            .ok_or("MCP 服务已禁用，或配置在启动后发生变化")?;
        let owner = live.owner.as_ref().and_then(|id| library.plugins.into_iter().find(|p| &p.id == id));
        Ok((live, owner))
    }

    fn lease(&self, server: &Mcp) -> Result<Arc<Pooled>> {
        let project_source = self.project_reviews.contains_key(&server.name);
        let idle = if project_source {
            Some(Duration::ZERO)
        } else {
            match server.idle_minutes {
                0 => None,
                5 | 10 | 30 => Some(Duration::from_secs(60 * u64::from(server.idle_minutes))),
                _ => Some(Duration::from_secs(600)),
            }
        };
        let config = serde_json::to_string(&(
            &server.name,
            &server.transport,
            &server.owner,
            &server.scope,
            &server.secret_name,
            &server.options.secret_bundle,
            &server.oauth_client,
            self.projection && server.owner.is_some() && !project_source
                && matches!(server.transport, Transport::Stdio { .. }),
            server.per_session,
            server.idle_minutes,
            self.project_reviews.get(&server.name),
        ))
        .map_err(err)?;
        let mut leases = self.leases.lock().map_err(err)?;
        if let Some(slot) = leases.get(&config)
            && !slot.retired.load(Ordering::Acquire)
        {
            return Ok(slot.clone());
        }
        let key = PoolKey {
            root: self.root.clone(),
            project: self.project.clone(),
            session: if project_source && matches!(server.transport, Transport::Http { .. }) {
                Some(self.session.clone())
            } else if server.per_session {
                Some(PathBuf::from(&self.conversation))
            } else {
                None
            },
            managed_http: (!project_source && matches!(server.transport, Transport::Http { .. })).then(|| server.name.clone()),
            config: config.clone(),
        };
        let mut pool = POOL.lock().map_err(err)?;
        if POOL_CLOSED.load(Ordering::Acquire) {
            return Err("MCP 运行时已关闭".into());
        }
        trim_pool(&mut pool, Instant::now());
        if pool.len() >= 128 && !pool.contains_key(&key) {
            return Err("MCP 运行时已达连接上限，请关闭不再使用的会话".into());
        }
        let slot = pool
            .entry(key)
            .or_insert_with(|| {
                Arc::new(Pooled {
                    plugin_stdio: PluginStdio::from_server(server),
                    retired: AtomicBool::new(false),
                    turns: Mutex::default(),
                    upstream: Mutex::new(None),
                    process: Mutex::new(None),
                    detached: Mutex::new(Instant::now()),
                    idle,
                })
            })
            .clone();
        leases.insert(config, slot.clone());
        Ok(slot)
    }

    fn with_upstream<T>(
        &self,
        server: &Mcp,
        check: &dyn Fn() -> Result<()>,
        run: impl FnOnce(&mut Upstream) -> Result<T>,
    ) -> Result<T> {
        if !self.project_reviews.contains_key(&server.name) && server.options.relogin.is_some() {
            check()?;
            super::oauth::login_after_change(&self.root, server, check, |url| {
                let status = std::process::Command::new("/usr/bin/open").arg(url).status().map_err(err)?;
                status.success().then_some(()).ok_or_else(|| "无法打开浏览器登录".into())
            })?;
        }
        let slot = self.lease(server)?;
        // Declared before the wire so retirement is checked *after* unlocking,
        // even when a cancelled check returns early or an upgrade races unlock.
        let _release = ReleaseRetiredStdio(&slot);
        let until = Instant::now() + CALL_TIME;
        let turn = WireTurn::join(&slot)?;
        let mut wire = loop {
            check()?;
            let attempt = if turn.first()? {
                slot.upstream.try_lock()
            } else {
                Err(TryLockError::WouldBlock)
            };
            match attempt {
                Ok(wire) => break wire,
                Err(TryLockError::WouldBlock) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(_) => return Err("MCP 服务正忙或无法访问".into()),
            }
        };
        if slot.retired.load(Ordering::Acquire) { return Err("MCP 服务配置已变化".into()); }
        let roots = self.offered_roots(server)?;
        if wire.is_none() {
            self.server(&server.name)?;
            let on_spawn = |process: &Process| {
                let mut handle = slot.process.lock().map_err(err)?;
                if POOL_CLOSED.load(Ordering::Acquire) {
                    return Err("MCP 运行时已关闭".into());
                }
                *handle = Some(process.clone());
                Ok(())
            };
            let opened = if self.project_reviews.contains_key(&server.name) {
                // A repository declaration must not inherit provider secrets or
                // borrow auth tokens from a similarly named managed MCP service.
                Upstream::open_auth(&server.transport, &self.project, &[], None, true, None, &on_spawn)
            } else {
                open_saved_observed(&self.root, server, &self.project, roots.clone(), &on_spawn)
            };
            match opened {
                Ok(opened) => *wire = Some(opened),
                Err(error) => {
                    slot.process.lock().map_err(err)?.take();
                    return Err(error);
                }
            }
        } else if let Some(roots) = roots {
            wire.as_mut().expect("upstream initialized").update_roots(roots)?;
        }
        check()?;
        let result = run(wire.as_mut().expect("upstream initialized"));
        if result.is_err() || slot.retired.load(Ordering::Acquire) {
            // Never replay calls. A later request can reconnect to a fresh upstream.
            *wire = None;
            slot.process.lock().map_err(err)?.take();
        }
        result
    }

    fn command_project(&self) -> CommandProject {
        CommandProject {
            name: self.project_name.clone(),
            root: self.project.clone(),
            dirs: self.project_dirs().into_iter().map(Path::to_path_buf).collect(),
        }
    }

    fn command_caller<'a>(&'a self, project: &'a CommandProject) -> native_commands::Caller<'a> {
        let origin = match self.caller {
            CallerMode::Agent => Origin::Agent,
            CallerMode::HostRead | CallerMode::HostJob => Origin::Host,
            CallerMode::Button => Origin::Button,
        };
        native_commands::Caller { root: &self.root, project, origin }
    }

    fn with_command<T>(
        &self,
        server: &Mcp,
        plugin: Option<&super::Plugin>,
        check: &dyn Fn() -> Result<()>,
        run: impl FnOnce(CommandEndpoint<'_>) -> Result<T>,
    ) -> Result<T> {
        if let Some(binding) = native_commands::bind(plugin, server)? {
            let project = self.command_project();
            run(CommandEndpoint::Native(binding, self.command_caller(&project)))
        } else {
            self.with_upstream(server, check, |upstream| run(CommandEndpoint::Process(upstream)))
        }
    }

    pub(super) fn tools(&self, name: &str) -> Result<Vec<Value>> {
        let (server, owner) = self.server_with_owner(name)?;
        let tools = self.with_command(
            &server,
            owner.as_ref(),
            &|| self.server(name).map(|_| ()),
            |endpoint| match endpoint {
                CommandEndpoint::Process(upstream) => upstream.list_tools(),
                CommandEndpoint::Native(binding, _) => Ok(binding.tools()),
            },
        )?;
        let (live, plugin) = self.server_with_owner(name)?;
        Ok(tools
            .into_iter()
            .filter(|tool| !self.hidden_from_caller(plugin.as_ref(), &live.name, tool["name"].as_str().unwrap_or_default()))
            .filter(|tool| visible_tool(&live, tool, !self.read_only))
            .collect())
    }

    pub(super) fn call(
        &self,
        state: &super::approval::Shared,
        epoch: u64,
        name: &str,
        tool: &str,
        args: &Value,
        stream: &std::net::TcpStream,
        on_wait: &dyn Fn() -> Result<()>,
    ) -> Result<Value> {
        // Release the upstream lease before displaying a question. A probe must
        // revalidate the same declared read, without inheriting write access.
        let mut scope;
        // Keep the model out of idle wait cycles. Between event subscriptions
        // release the wire, then recheck the turn, installation and read policy.
        let mut waiting = None;
        let deadline = Instant::now() + Duration::from_secs(270);
        let mut remaining = 27;
        let reply = loop {
            scope = None;
            let mut value = self.invoke_tool(state, epoch, name, tool, args, &mut scope, None, &mut waiting, stream, on_wait)?;
            let pending = value.get_mut("_meta").and_then(Value::as_object_mut)
                .and_then(|meta| meta.remove("dolina/pending")) == Some(Value::Bool(true));
            remaining -= 1;
            if !pending || waiting.is_none() || value["isError"] == true
                || !value["_meta"]["dolina/userInput"].is_null()
                || remaining == 0 || Instant::now() >= deadline {
                break value;
            }
            stream.set_read_timeout(Some(Duration::from_millis(5))).map_err(err)?;
            match stream.peek(&mut [0]) {
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                _ => return Err("任务等待已断开".into()),
            }
            state.check(epoch)?;
        };
        let Some(owner) = scope else { return Ok(reply) };
        state.plugin_question(epoch, stream, name, tool, reply, |signal| {
            self.invoke_tool(state, epoch, name, tool, args, &mut Some(owner.clone()), signal, &mut None, stream, on_wait)
        })
    }

    fn invoke_tool(
        &self, state: &super::approval::Shared, epoch: u64, name: &str, tool: &str,
        args: &Value, scope: &mut Option<String>, signal: Option<Value>,
        waiting: &mut Option<(String, PathBuf)>,
        caller: &std::net::TcpStream,
        on_wait: &dyn Fn() -> Result<()>,
    ) -> Result<Value> {
        let started = Instant::now();
        let result = (|| {
            let probe = scope.is_some();
            // Interactive probes are snapshots, even if the original call was a long poll.
            let probe_budget = Duration::from_secs(5);
            let check = || {
                if probe && started.elapsed() >= probe_budget {
                    return Err("人工步骤状态复查超时".into());
                }
                if probe && signal.is_none() { state.check_probe(epoch) } else { state.check(epoch) }
            };
            check()?;
            let (server, plugin) = self.server_with_owner(name)?;
            if self.hidden_from_caller(plugin.as_ref(), &server.name, tool) {
                return Err("此工具只供宿主界面使用".into());
            }
            use crate::plugins::declarative::ToolCategory;
            let declared = plugin.as_ref().and_then(|p| p.declarations.tool(&server.name, tool));
            let external = declared.as_ref().and_then(|spec| spec.category) == Some(ToolCategory::External);
            let descriptors = self.with_command(
                &server,
                plugin.as_ref(),
                &check,
                |mut endpoint| {
                    if let CommandEndpoint::Native(binding, caller) = &endpoint {
                        binding.validate(tool, args)?;
                        if external && caller.is_chat() {
                            return Err("外部操作需要在项目中执行".into());
                        }
                    }
                    endpoint.tools_checked(&check)
                },
            )?;
            let descriptor = descriptors.iter().cloned()
                .find(|item| item["name"] == tool && visible_tool(&server, item, !self.read_only))
                .ok_or("此工具未加入准许清单或当前模式下不可用")?;
            let args = if args.is_object() { args } else { &json!({}) };
            let mut candidate = None;
            let mut auto = false;
            let mut remember = false;
            let mut session_auto = false;
            let mut full_access = false;
            let mut remember_session = false;
            let mut category = None;
            // A plugin's reviewed manifest, when it declares the tool, decides whether a call only reads.
            let reads = match &declared {
                Some(spec) => spec.category == Some(ToolCategory::Read)
                    && spec.destructive_when.is_empty() && descriptor["annotations"]["destructiveHint"] != true,
                None => read_only_tool(&descriptor),
            };
            let subscription = plugin.as_ref().filter(|p| {
                !probe && self.caller == CallerMode::Agent && reads && declared.is_some()
                    && descriptor["annotations"]["dolina"]["completionWait"] == true
                    && p.declarations.wants(crate::plugins::declarative::CallContext::Conversation)
                    && state.source_turn(epoch).is_some()
            }).map(|p| (p.id.clone(), p.dir.clone()));
            if waiting.is_some() && *waiting != subscription {
                return Err("等待期间工具或安装已变化".into());
            }
            // Only the gate can authorize a deferred response. Never use a hint
            // from the MCP caller or a provider's result to dispatch a write.
            if waiting.is_none() && subscription.is_some() {
                check()?;
                on_wait()?;
            }
            *waiting = subscription;
            let interaction = if self.caller == CallerMode::Agent && reads && declared.is_some()
                && descriptor["annotations"]["dolina"]["userInput"] == true
                && let Some(owner) = plugin.as_ref().filter(|p| p.declarations.wants(crate::plugins::declarative::CallContext::Conversation))
                && let Some(mut meta) = state.question_context(epoch, name, tool, probe)
                && (!probe || scope.as_ref() == Some(&owner.id))
            {
                if let Some(value) = &signal { meta["signal"] = value.clone(); }
                *scope = Some(owner.id.clone());
                Some(meta)
            } else if probe {
                return Err("等待期间工具或会话已变化".into());
            } else { None };
            let resolve = |service: &Mcp, owner: Option<&super::Plugin>| {
                use super::mcp_rules::Category;
                if external {
                    let plugin = owner.ok_or("插件运行授权已变更")?;
                    return Category::bound_external(plugin, service, &descriptor, args, &self.project, &self.root)
                        .map(Some);
                }
                Ok(Category::resolve(
                    &Library::load(&self.root)?, service, &descriptor, args, &self.project, &self.root,
                ))
            };
            if !reads {
                use super::approval::Decision;
                if server.owner.is_some() {
                    category = resolve(&server, plugin.as_ref())?;
                }

                if !self.read_only && state.allows_project_rules(epoch)
                    && !self.project_reviews.contains_key(name)
                    && (!external
                        || plugin.as_ref().is_some_and(|p| p.active(&self.project, &Default::default())))
                {
                    candidate = category.as_ref()
                        .and_then(|c| super::mcp_rules::Rule::for_category(&self.project, &server, &descriptors, c))
                        .or_else(|| super::mcp_rules::Rule::for_tool(&self.project, &server, &descriptor));
                }
                // Full access is the conversation's own grant. It covers ordinary
                // writes in fresh projects, handoffs and inherited members without
                // a saved project rule. Destructive calls, external environments,
                // plugin tools without a reviewed category and host UI callers
                // still ask.
                full_access = self.caller == CallerMode::Agent
                    && state.full_access(epoch)
                    && descriptor["annotations"]["destructiveHint"] != true
                    && match (&category, &plugin) {
                        (Some(c), _) => matches!(c.kind.as_str(), "execute" | "device"),
                        (None, None) => true,
                        (None, Some(_)) => false,
                    };
                if let Some(rule) = &candidate {
                    if !full_access {
                        // A project rule remains the fallback for restricted
                        // sessions and ordinary unclassified MCP services.
                        auto = rule.active(&self.root)?;
                        session_auto = state.session_rule(epoch, rule);
                    }
                }
                if !full_access && !auto && !session_auto {
                    match state.ask(epoch, name.into(), tool.into(), args.clone(), candidate.as_ref(), category.clone(), caller)? {
                        Decision::Deny => return Err("写操作没有获得批准，或本轮已停止".into()),
                        Decision::Session => remember_session = true,
                        Decision::Once => {}
                        Decision::Project => remember = true,
                    }
                }
            }
            let live = self.server(name)?;
            self.with_command(&live, plugin.as_ref(), &check, |mut upstream| {
                let latest = self.server(name)?;
                let current_tools = upstream.tools_checked(&check)?;
                if latest.per_session != live.per_session
                    || latest.idle_minutes != live.idle_minutes
                    || !visible_tool(&latest, &descriptor, !self.read_only)
                    || !current_tools.iter()
                        .any(|item| item == &descriptor)
                {
                    return Err("工具配置已变化，操作没有执行".into());
                }
                // A permission change during the descriptor fetch must also take effect.
                let (latest, owner) = self.server_with_owner(name)?;
                if !visible_tool(&latest, &descriptor, !self.read_only)
                    || owner.as_ref().map(|p| (&p.dir, &p.declarations))
                        != plugin.as_ref().map(|p| (&p.dir, &p.declarations))
                    || latest.per_session != live.per_session
                    || latest.idle_minutes != live.idle_minutes
                {
                    return Err("工具配置已变化，操作没有执行".into());
                }
                if let Some(c) = &category {
                    if resolve(&latest, owner.as_ref())?.as_ref() != Some(c) {
                        return Err("插件、工具或授权范围已变化".into());
                    }
                    if c.kind=="external" && c.digest.is_none() {
                        return Err("请配置有效的项目环境后重试".into());
                    }
                }
                if full_access && !state.full_access(epoch) {
                    return Err("完全访问已关闭，操作没有执行".into());
                }
                if let Some(rule) = &candidate {
                    check()?;
                    if let Some(c)=&category {
                        if super::mcp_rules::Rule::for_category(&self.project,&latest,&current_tools,c).as_ref()!=Some(rule){return Err("插件、工具或授权范围已变化".into());}
                        if session_auto && !state.session_rule(epoch,rule){return Err("会话授权已结束".into());}
                        if remember_session {state.retain_rule(epoch,rule)?;}
                    }
                    if auto && (!state.allows_project_rules(epoch) || !rule.active(&self.root)?) {
                        return Err("项目批准已收回，操作没有执行".into());
                    }
                    if auto {
                        state.note_auto(epoch, rule,tool);
                        if let Err(error) = rule.used(&self.root) {
                            log::debug!("could not count a project approval use: {error}");
                        }
                    }
                    if remember {
                        if !state.allows_project_rules(epoch) {
                            return Err("此会话不允许保存项目规则".into());
                        }
                        rule.store(&self.root)?;
                    }
                }
                let mut params = json!({"name":tool,"arguments":args});
                if let Some(plugin) = plugin.as_ref().filter(|p| latest.owner.as_ref() == Some(&p.id)) {
                    use crate::plugins::declarative::CallContext;
                    let wants = |context| plugin.declarations.wants(context);
                    if wants(CallContext::Conversation) && let Some((id, turn)) = state.source_turn(epoch) {
                        params["_meta"]["dolina/sourceConversation"] = json!(id);
                        if self.caller == CallerMode::Agent {
                            params["_meta"]["dolina/sourceTurn"] = json!(turn);
                        }
                        if waiting.is_some() { params["_meta"]["dolina/completionWaitMs"] = json!(10000); }
                        if let Some(meta) = &interaction { params["_meta"]["dolina/userInput"] = meta.clone(); }
                    }
                    if wants(CallContext::Project) {
                        params["_meta"]["dolina/project"] = json!({"root": self.project, "name": self.project_name, "dirs": self.project_dirs()});
                    }
                    if wants(CallContext::HostProcess) {
                        params["_meta"]["dolina/hostProcess"] = json!(std::process::id());
                    }
                }
                if self.caller == CallerMode::HostRead && reads && plugin.is_some() {
                    params["_meta"]["dolina/managedRead"] = json!(true);
                }
                if self.caller == CallerMode::Button {
                    params["_meta"]["dolina/userGesture"] = json!(true);
                }
                if let Some(digest) = category.as_ref().and_then(|c| c.digest.as_ref()) {
                    params["_meta"]["dolina/environmentDigest"] = json!(digest);
                }
                let mut reply = upstream.invoke(
                    params,
                    if probe {
                        probe_budget.saturating_sub(started.elapsed())
                    } else if matches!(live.transport, Transport::Plugin { .. }) {
                        super::plugin_runtime::SUPERVISOR_BUDGET
                    } else {
                        CALL_TIME
                    },
                    &check,
                )?;
                // A subscription may outlive access to the provider. Pending
                // iterations are rechecked on entry; also guard the last frame.
                if waiting.is_some() {
                    check()?;
                    let (current, current_owner) = self.server_with_owner(name)?;
                    if !visible_tool(&current, &descriptor, !self.read_only)
                        || current_owner.as_ref().map(|p| (&p.dir, &p.declarations))
                            != plugin.as_ref().map(|p| (&p.dir, &p.declarations))
                    {
                        return Err("等待期间工具或安装已变化".into());
                    }
                }
                if let Some(request) = reply.get_mut("_meta").and_then(Value::as_object_mut)
                    .and_then(|meta| meta.remove("dolina/delivery"))
                    && !probe && self.caller == CallerMode::Agent && declared.is_some()
                    && reply.get("isError").is_none_or(|flag| flag == false)
                    && let Some(p) = plugin.as_ref().filter(|p|
                        p.declarations.wants(crate::plugins::declarative::CallContext::Conversation))
                {
                    state.track_receipt(epoch, &p.id, reads, request);
                }
                if let Some(signal) = reply.get_mut("_meta").and_then(Value::as_object_mut)
                    .and_then(|meta| meta.remove("dolina/work"))
                    && let Some(signal) = signal.as_str()
                    && !probe && self.caller == CallerMode::Agent && declared.is_some()
                    && plugin.as_ref().is_some_and(|p| p.declarations.wants(crate::plugins::declarative::CallContext::Conversation))
                {
                    add_delegation_advice(&mut reply, || state.delegation_advice(epoch, signal));
                }
                if let Some(plugin) = &plugin
                    && reply.is_object() && reply.get("isError").is_none_or(|flag| flag == false)
                    && plugin.declarations.notifies_changes(name, tool)
                {
                    super::jobs::changes(&self.root, &self.project, &plugin.id, name, true);
                }
                Ok(reply)
            })
        })();
        append_log(
            &self.root,
            name,
            tool,
            started.elapsed().as_millis(),
            result.as_ref().is_ok_and(|value| value["isError"] != true),
        );
        result
    }
}

// Only annotate an opted-in JSON text result. Additional text segments
// would break clients that join all text before parsing a single receipt.
fn add_delegation_advice(reply: &mut Value, advice: impl FnOnce() -> Option<&'static str>) {
    if reply.get("isError").is_some_and(|flag| flag != false)
        || !reply["_meta"]["dolina/userInput"].is_null() || reply["_meta"]["dolina/pending"] == true
        || reply["content"][0]["type"] != "text"
    {
        return;
    }
    let Some(text) = reply["content"][0]["text"].as_str().filter(|s| s.len() <= 128 * 1024) else { return };
    let Ok(Value::Object(fields)) = serde_json::from_str::<Value>(text) else { return };
    if fields.contains_key("dolinaAdvice")
        || reply.get("structuredContent").is_some_and(|v| v.as_object() != Some(&fields))
    {
        return;
    }
    let Some(note) = advice() else { return };
    // Preserve original formatting and numeric identifiers verbatim.
    let mut text = text.to_owned();
    let comma = if fields.is_empty() { "" } else { "," };
    text.insert_str(text.trim_end().len() - 1, &format!(r#"{comma}"dolinaAdvice":{}"#, json!(note)));
    reply["content"][0]["text"] = Value::String(text);
    if let Some(object) = reply.get_mut("structuredContent") {
        object["dolinaAdvice"] = json!(note);
    }
}

struct Bridge {
    config: Target,
    connections: BTreeMap<String, Upstream>,
    computer: super::computer::Control,
}

// Older staged bridges only supported saved roles.
fn crew_roles_default() -> bool { true }

fn tool(
    name: &str,
    description: &str,
    required: &[&str],
    properties: Value,
    read_only: bool,
) -> Value {
    json!({"name":name,"description":description,"inputSchema":{"type":"object","required":required,"properties":properties},
        "annotations":{"readOnlyHint":read_only,"destructiveHint":false}})
}

fn text(value: impl Serialize) -> Result<Value> {
    // Gemini CLI reads JSON tool text as structuredContent, which must be an object.
    let mut value = serde_json::to_value(&value).map_err(err)?;
    if !value.is_object() {
        value = json!({"results": value});
    }
    Ok(json!({"content":[{"type":"text","text":value.to_string()}]}))
}

fn argument<'a>(args: &'a Value, name: &str) -> Result<&'a str> {
    args[name]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("缺少参数 {name}"))
}

fn strings(args: &Value, name: &str) -> Vec<String> {
    args[name]
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

/// memory_search: each memory found on its own line, then where it looked.
fn memory_search(root: &Path, caller: &memory::Caller, extra: &[PathBuf], args: &Value) -> Result<String> {
    let scopes = caller.scopes(args["scope"].as_str().unwrap_or_default())?;
    let kind = args["kind"].as_str().map(|kind| kind.trim().to_lowercase()).filter(|kind| !kind.is_empty());
    if let Some(kind) = &kind
        && !memory::KINDS.contains(&kind.as_str())
    {
        return Err(format!("kind \"{kind}\" isn't one of {}", memory::KINDS.join(", ")));
    }
    let text = args["query"].as_str().unwrap_or_default().to_owned();
    let hits = memory::search(root, &memory::Query {
        text: text.clone(),
        scopes: scopes.clone(),
        kind,
        tags: strings(args, "tags"),
        limit: args["limit"].as_u64().map_or(10, |limit| limit.clamp(1, 50) as usize),
    })
    .map_err(|error| format!("memory can't be read now: {error}"))?;
    let looked = caller.looked_in(&scopes);
    if hits.is_empty() {
        return Ok(if text.trim().is_empty() {
            format!("Nothing is remembered here yet. {looked}")
        } else {
            format!("Nothing remembered matches {}. {looked}", json!(text.trim()))
        });
    }
    // Project lessons are recalled only by a deliberate search. Keep the
    // environment warning with the results, not in a new conversation.
    let mut stamp = None;
    let mut out = hits.iter().map(|hit| {
        let mut line = memory::line(&hit.memory, caller);
        if hit.memory.tags.iter().any(|t| t == "project-lesson")
            && let Some(project) = &caller.project
        {
            let current = stamp.get_or_insert_with(|| super::work_context::workspace_fingerprint(project, extra));
            line.push_str(&format!(" （历史线索，{}）", super::work_context::lesson_freshness(&hit.memory, current)));
        }
        line
    }).collect::<Vec<_>>();
    out.push(looked);
    Ok(out.join("\n"))
}

/// memory_save: a new memory in use at once, the same text merged into the
/// one there, or with id a change to that memory.
fn memory_save(root: &Path, caller: &memory::Caller, args: &Value) -> Result<String> {
    let text = args["text"].as_str().unwrap_or_default().trim().to_owned();
    let id = args["id"].as_str().unwrap_or_default().trim().to_owned();
    if text.is_empty() && id.is_empty() {
        return Err("memory_save needs the text to remember".into());
    }
    let kind = args["kind"].as_str().unwrap_or_default().trim().to_lowercase();
    let mut which = args["scope"].as_str().unwrap_or_default().trim().to_lowercase();
    if which.is_empty() && id.is_empty() {
        // by kind; a save naming no kind holds everywhere
        let everywhere = kind.is_empty() || memory::GLOBAL_KINDS.contains(&kind.as_str());
        which = if everywhere { "global" } else { "project" }.into();
    }
    let scope = match which.as_str() {
        "" => None,
        "global" => Some(memory::MemoryScope::All),
        "project" => Some(caller.scopes("project")?.remove(0)),
        "agent" => Some(memory::MemoryScope::Agent {
            id: caller.agent.clone().ok_or("the memory server can't tell which agent you are, so it can't keep a memory for you alone: use scope global or project")?,
        }),
        other => return Err(format!("scope \"{other}\" isn't project, global or agent")),
    };
    let why = args["why"].as_str().map(str::trim).filter(|why| !why.is_empty()).map(str::to_owned);
    let tags = args["tags"].is_array().then(|| strings(args, "tags"));
    let lesson = |tags: &[String]| memory::clean_tags(tags).iter().any(|s| s == "project-lesson");
    let prior = if id.is_empty() { None } else {
        memory::memories(root)?.into_iter().find(|item| item.id == id)
    };
    if tags.as_deref().is_some_and(lesson) || prior.as_ref().is_some_and(|item| lesson(&item.tags)) {
        let project = caller.project.as_deref().filter(|p| !crate::store::is_chat_dir(p))
            .ok_or("项目经验需要项目目录")?;
        let local = memory::MemoryScope::project(project);
        if scope.as_ref().is_some_and(|s| s != &local)
            || prior.as_ref().is_some_and(|item| item.scope != local)
            || !matches!(kind.as_str(), "procedure" | "episode") && !(kind.is_empty() && prior.is_some())
        {
            return Err("项目经验仅允许在当前项目记录已验证方法或失败条件".into());
        }
        let summary = format!("{text} {} {}", why.as_deref().unwrap_or_default(), tags.as_deref().unwrap_or_default().join(" "));
        let low = summary.to_ascii_lowercase();
        if summary.chars().count() > 800 || summary.contains(['\n','\r']) || super::distill::looks_sensitive(&summary)
            || ["token=", "token:", "secret=", "secret:", "://", "authorization:", ".p12", "-----begin"].iter().any(|s| low.contains(s))
        {
            return Err("项目经验只保存简短的脱敏结论，请去掉日志、链接和凭证".into());
        }
    }
    let input = memory::Input {
        text: (!text.is_empty()).then_some(text),
        kind: (!kind.is_empty()).then(|| kind.clone()),
        scope,
        tags,
        why,
        ..memory::Input::default()
    };
    if !id.is_empty() {
        let item = memory::edit(root, &id, input, false)?;
        return Ok(format!("Changed: {}", memory::line(&item, caller)));
    }
    let source = memory::Source {
        environment: if input.tags.as_deref().is_some_and(lesson) {
            caller.project.as_deref().map(super::work_context::fingerprint).unwrap_or_default()
        } else { String::new() },
        agent: caller.agent.clone().unwrap_or_default(),
        dir: caller.project.as_ref().map(|dir| dir.display().to_string()).unwrap_or_default(),
        ..memory::Source::default()
    };
    Ok(match memory::save(root, input, memory::FROM_AGENT, Some(source))? {
        memory::Saved::Added(item) => format!("Remembered: {}{}", memory::line(&item, caller), project_files_note(caller, &item)),
        memory::Saved::Merged(item) => format!("Already remembered, merged: {}", memory::line(&item, caller)),
        memory::Saved::Skipped => "Not saved: the user set this aside before.".into(),
    })
}

/// Points a save that belongs in the project's own instruction files there.
fn project_files_note(caller: &memory::Caller, item: &memory::Memory) -> String {
    let Some(project) = &caller.project else { return String::new() };
    let in_project = item.scope == memory::MemoryScope::project(project);
    let rule_everywhere = item.scope == memory::MemoryScope::All && matches!(item.kind.as_str(), "rule" | "procedure");
    if !(in_project && !matches!(item.kind.as_str(), "profile" | "preference") || rule_everywhere) {
        return String::new();
    }
    let found = ["AGENTS.md", "CLAUDE.md", "GEMINI.md", ".github/copilot-instructions.md", ".cursorrules"]
        .into_iter()
        .filter(|file| project.join(file).is_file())
        .collect::<Vec<_>>();
    if found.is_empty() {
        return String::new();
    }
    let files = found.join(", ");
    if in_project {
        format!("\nThis project keeps its own instructions in {files}. A rule or fact of the project is better written there, where everyone working on it reads it and it is kept up to date with the project: offer the user to add it there, and forget this memory once it is.")
    } else {
        format!("\nIf this holds only in this project, it belongs in the project's own {files} rather than in memory: offer the user to add it there, and forget this memory once it is.")
    }
}

/// memory_context: who the server takes the caller for.
fn memory_context(caller: &memory::Caller) -> String {
    let agent = caller.agent.as_deref().map_or_else(
        || "You: not known, so nothing can be kept for you alone.".to_owned(),
        |id| format!("You: {id} (\"only for you\" memories are kept for this agent)."),
    );
    let project = caller.project.as_ref().map_or_else(
        || "This project: none, this conversation works in no project folder.".to_owned(),
        |dir| format!("This project: {} (the folder this conversation works in).", super::canonical(dir).display()),
    );
    let scopes = caller.scopes("all").unwrap_or_default();
    format!("{agent}\n{project}\nA search with scope all {}", caller.looked_in(&scopes))
}

/// memory_context for a third-party `memory` service: the host knows where
/// the conversation works even when the service (HTTP, or without roots)
/// does not.
fn external_memory_context(project: &Path) -> String {
    let dir = super::canonical(project);
    format!(
        "This project: {} (the folder this conversation works in).\nA search with scope all looks in everywhere and this project.",
        dir.display()
    )
}

fn external_memory_context_tool() -> Value {
    json!({
        "name": "memory_context",
        "title": "Memory context",
        "description": "Says where memory_search looks: the project this conversation works in, and the scopes a search covers. Check it before saving or moving memories for this project.",
        "inputSchema": {"type": "object", "properties": {}},
        "annotations": {"readOnlyHint": true, "openWorldHint": false},
    })
}

fn append_log(root: &Path, server: &str, name: &str, millis: u128, success: bool) {
    let dir = root.join("mcp/calls");
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let file = dir.join(format!("{}.jsonl", chrono::Local::now().format("%Y-%m-%d")));
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(file) {
        let line = json!({"at":agent_core::now_ms(),"server":server,"tool":name,"ms":millis,
            "status":if success {"ok"} else {"error"}});
        let _ = file.write_all(format!("{line}\n").as_bytes());
    }
}

pub(super) fn last_calls(root: &Path, server: &str) -> Vec<String> {
    let mut result = Vec::new();
    let now = chrono::Local::now().date_naive();
    for offset in 0..7 {
        let Some(day) = now.checked_sub_days(chrono::Days::new(offset)) else {
            continue;
        };
        let path = root.join("mcp/calls").join(format!("{day}.jsonl"));
        let Ok(mut file) = fs::File::open(path) else {
            continue;
        };
        let Ok(size) = file.metadata().map(|data| data.len()) else {
            continue;
        };
        if file
            .seek(SeekFrom::Start(size.saturating_sub(128 * 1024)))
            .is_err()
        {
            continue;
        }
        let mut text = Vec::new();
        if file.take(128 * 1024).read_to_end(&mut text).is_err() {
            continue;
        }
        for line in String::from_utf8_lossy(&text).lines().rev() {
            let Ok(row) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if row["server"] != server {
                continue;
            }
            let time = row["at"]
                .as_i64()
                .and_then(chrono::DateTime::from_timestamp_millis)
                .map(|time| {
                    time.with_timezone(&chrono::Local)
                        .format("%m-%d %H:%M")
                        .to_string()
                })
                .unwrap_or_default();
            let status = if row["status"] == "ok" {
                "成功"
            } else {
                "未完成"
            };
            result.push(format!(
                "{time} · {} · {} ms · {status}",
                row["tool"].as_str().unwrap_or("未知工具"),
                row["ms"].as_u64().unwrap_or(0)
            ));
            if result.len() == 20 {
                return result;
            }
        }
    }
    result
}

pub(super) fn maintain_logs(root: &Path) -> Result<()> {
    let folder = root.join("mcp/calls");
    let files = match fs::read_dir(&folder) {
        Ok(files) => files,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(err(error)),
    };
    let now = chrono::Local::now().date_naive();
    for entry in files.filter_map(std::result::Result::ok) {
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let legacy = name.ends_with(".jsonl");
        let Some(day) = name
            .strip_suffix(".jsonl")
            .or_else(|| name.strip_suffix(".jsonl.gz"))
            .and_then(|value| chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").ok())
        else {
            continue;
        };
        let age = (now - day).num_days();
        if age >= 30 {
            fs::remove_file(entry.path()).map_err(err)?;
        } else if age >= 7 && legacy {
            let mut source = fs::File::open(entry.path()).map_err(err)?;
            let copy = tempfile::NamedTempFile::new_in(&folder).map_err(err)?;
            let mut gzip = flate2::write::GzEncoder::new(copy, flate2::Compression::fast());
            io::copy(&mut source, &mut gzip).map_err(err)?;
            gzip.finish()
                .map_err(err)?
                .persist(folder.join(format!("{name}.gz")))
                .map_err(err)?;
            fs::remove_file(entry.path()).map_err(err)?;
        }
    }
    Ok(())
}

fn open_saved(root: &Path, server: &Mcp, project: &Path) -> Result<Upstream> {
    open_saved_observed(root, server, project, None, &|_| Ok(()))
}

// Only an installed plugin's bare "node" opts in. Preserve the reviewed argv
// in the catalogue and bind the runtime just for the child being launched.
fn bundled_stdio(
    owner: Option<&str>,
    transport: &Transport,
    runtime: impl FnOnce() -> Option<PathBuf>,
) -> Result<Option<(Transport, String)>> {
    let Transport::Stdio { argv } = transport else { return Ok(None); };
    if owner.is_none_or(str::is_empty) || argv.first().is_none_or(|arg| arg != "node") {
        return Ok(None);
    }
    let Some(node) = runtime() else { return Ok(None); };
    let bin = node.parent().ok_or("随包 Node 路径无效")?;
    let inherited = std::env::split_paths(agent_core::agent_path()).filter(|dir| dir.is_absolute());
    let path = std::env::join_paths(std::iter::once(bin.to_owned()).chain(inherited)).map_err(err)?;
    let mut argv = argv.clone();
    argv[0] = node.into_os_string().into_string().map_err(|_| "随包 Node 路径不是 UTF-8")?;
    Ok(Some((Transport::Stdio { argv }, path.into_string().map_err(|_| "插件 PATH 不是 UTF-8")?)))
}

fn open_saved_observed(
    root: &Path,
    server: &Mcp,
    project: &Path,
    roots: Option<Vec<PathBuf>>,
    on_spawn: &dyn Fn(&Process) -> Result<()>,
) -> Result<Upstream> {
    let secrets = if let Some(bundle) = &server.options.secret_bundle {
        let value = crate::model_config::keychain_get(&crate::model_config::Paths::detect(), bundle).ok_or("无法从钥匙串读取该服务的密钥")?;
        serde_json::from_str::<Vec<(String, String)>>(&value).map_err(|_| "钥匙串里的 MCP 配置格式无效")?
    } else { saved_secret(server)?.into_iter().map(|(k,v)| (k.to_owned(),v)).collect() };
    let mut fields = secrets.iter().map(|(k,v)| (k.as_str(),v.as_str())).collect::<Vec<_>>();
    // This runs on a fresh connection, not each request. A settings probe or
    // headless job may have no desktop registry to quarantine an invalid owner.
    let managed = if let Some(owner) = &server.owner
        && let Transport::Stdio { argv } = &server.transport
    {
        let library = Library::load(root)?;
        let plugin = library.plugins.iter().find(|item| &item.id == owner).ok_or("插件已卸载")?;
        let saved = |library: &Library| library.mcp.iter().any(|m| {
            m.name == server.name && m.owner == server.owner && m.transport == server.transport
        });
        if !saved(&library) {
            return Err("服务已变化，请重新打开插件".into());
        }
        let node = argv.first().is_some_and(|cmd| cmd == "node");
        if !plugin.on && (plugin.desktop.is_some() || node && crate::plugins::node_runtime::requirement(plugin).is_some()) {
            return Err("插件已关闭".into());
        }
        let runtime = if node { crate::plugins::node_runtime::prepare(root, plugin)? } else { None };
        crate::plugins::desktop::verify_snapshot(plugin)?;
        if runtime.is_some() || plugin.desktop.is_some() {
            let latest = Library::load(root)?;
            if !saved(&latest) || !latest.plugins.iter().any(|p| {
                &p.id == owner && p.dir == plugin.dir && p.on && p.scope == plugin.scope && p.desktop == plugin.desktop
            }) {
                return Err("安装的插件版本或授权已变化".into());
            }
        }
        runtime
    } else {
        None
    };
    // Agent bridges may be launched without the parent profile's environment.
    // Do not carry user-level Node preload paths into a managed interpreter.
    let profile;
    if managed.is_some() {
        profile = root.canonicalize().map_err(err)?;
        fields.push(("DOLINA_DATA_DIR", profile.to_str().ok_or("配置目录路径不是 UTF-8")?));
        fields.push(("NODE_OPTIONS", ""));
        fields.push(("NODE_PATH", ""));
    }
    let bundled = bundled_stdio(server.owner.as_deref(), &server.transport, || {
        managed.as_ref().map(|node| node.path.clone()).or_else(crate::plugins::worker::bundled_node)
    })?;
    let transport = if let Some((transport, path)) = &bundled {
        fields.push(("PATH", path.as_str()));
        transport
    } else {
        &server.transport
    };
    let oauth = match &server.transport {
        Transport::Http { url } if secrets.is_empty() => {
            Some(super::oauth::Binding::new(root, &server.name, url, server.oauth_client.as_ref())?)
        }
        _ => None,
    };
    let mut upstream = Upstream::open_auth(
        transport,
        project,
        &fields,
        oauth,
        false,
        roots,
        on_spawn,
    )?;
    upstream._node = managed;
    record_capabilities(root, &server.name, &upstream.capabilities)?;
    Ok(upstream)
}

fn proxy_gate(gate: &Option<super::approval::Client>) -> Result<&super::approval::Client> {
    gate.as_ref()
        .filter(|gate| gate.pooled())
        .ok_or_else(|| "MCP 会话缺少运行时，请重新打开会话".into())
}

impl Bridge {
    fn tools(&mut self) -> Result<Vec<Value>> {
        let string = json!({"type":"string"});
        let integer = json!({"type":"integer","minimum":1,"maximum":20});
        match &self.config {
            Target::Handoff(_) => Ok(vec![crate::session::handoff_context::descriptor()]),
            Target::Work { .. } => Ok(vec![super::work::descriptor()]),
            Target::Questions { .. } => Ok(vec![super::approval::questions::descriptor()]),
            Target::Schedules { .. } => Ok(vec![
                tool("list_scheduled_jobs","List schedulable plugin presets for the current project.",&[],json!({}),true),
                tool("propose_schedule","Create a paused draft using a listed preset. Local HH:MM, weekdays or daily or weekly (Monday=1). Only the user can authorize and enable it.",&["name","time","repeat","preset"],json!({"name":string,"time":string,"repeat":{"enum":["daily","weekdays","weekly"],"type":"string"},"weekday":{"type":"integer","minimum":1,"maximum":7},"preset":string}),false)
            ]),
            Target::Tasks(source) => Ok(source.tools()),
            Target::Crew { delegation, development, roles, read_only, .. } => {
                let mut tools = Vec::new();
                if *roles {
                    tools.push(tool("list_agents", "List the user's Dolina agents you may call, and when each one helps.", &[], json!({}), true));
                    tools.push(tool("call_agent", "Delegate within this conversation’s permissions and role restrictions.",
                        &["name", "task"], json!({"name": string, "task": string}), false));
                }
                if *delegation {
                    tools.push(tool(crate::crew::call::DELEGATE, crate::crew::call::DELEGATION, &["tasks"],
                        json!({"tasks":{"type":"array","items":string,"minItems":1,"maxItems":3},
                            "request_id":{"type":"string","minLength":1,"maxLength":64,"description":"异步返回的本轮唯一编号。重发相同任务须沿用原编号。"}}), *read_only));
                    tools.push(tool(crate::crew::call::STATUS, crate::crew::call::STATUS_HELP, &["request_id"],
                        json!({"request_id":string,"after":{"type":"integer","minimum":0,"maximum":3},
                            "wait_seconds":{"type":"integer","minimum":0,"maximum":30}}),true));
                }
                if *development {
                    tools.push(tool(crate::crew::development::HISTORY, "列出当前项目可参与开发的自建智能体及本对话之前的开发成员，返回续接用 key。", &[], json!({}),true));
                    tools.push(tool(crate::crew::development::STATUS, crate::crew::development::STATUS_HELP,
                        &["task_id"], json!({"task_id":string, "wait_seconds":{"type":"integer","minimum":0,"maximum":30}}), true));
                    tools.push(tool(crate::crew::development::FOLLOW_UP, crate::crew::development::FOLLOW_UP_HELP,
                        &["action","task"], json!({"action":{"type":"string","enum":["add","repair"]},"task":string,"path":string,"role":string,"tests":{"type":"boolean"}}), true));
                    tools.push(tool(crate::crew::development::TOOL, crate::crew::development::INSTRUCTIONS,
                        &["goal", "tasks"], json!({"goal": string, "tasks": {"type":"array","items":string,"minItems":1,"maxItems":3},"roles":{"type":"array","items":string,"maxItems":3},"resume":string,"tests":{"type":"boolean"}}), true));
                }
                Ok(tools)
            }
            Target::Images { .. } => Ok(super::images::tools()),
            Target::Computer { root, grant, .. } if !grant.current(root) => Ok(vec![]),
            Target::Computer { .. } => Ok(super::computer::tools()),
            Target::Knowledge { root, .. } if !crate::plugins::has_service(root, "knowledge") => Ok(vec![]),
            Target::Knowledge { .. } => Ok(vec![
                tool(
                    "knowledge_search",
                    "Search enabled local Dolina knowledge bases. Returns cited excerpts.",
                    &["query"],
                    json!({"query":string,"base":string,"limit":integer}),
                    true,
                ),
                tool(
                    "knowledge_read",
                    "Read an indexed excerpt by the exact base and relative path returned by knowledge_search.",
                    &["base", "path"],
                    json!({"base":string,"path":string,"lines":{"type":"array","items":{"type":"integer"},"minItems":2,"maxItems":2}}),
                    true,
                ),
            ]),
            Target::Memory {
                root, read_only, ..
            } => {
                if !Library::load(root)?.memory {
                    return Ok(vec![]);
                }
                let mut tools = vec![json!({
                    "name": "memory_search",
                    "title": "Search memory",
                    "description": "Searches what is remembered from earlier conversations with the user, in any agent: their preferences, rules, facts about them and their projects, how things are done. Skip general capability questions. Search for context relevant to a concrete task. An empty query excludes project lessons unless explicitly tagged project-lesson.",
                    "inputSchema": {"type": "object", "properties": {
                        "query": {"type": "string", "description": "What to look for, in a few words"},
                        "scope": {"type": "string", "enum": ["all", "project", "global"], "description": "project: this project's memories; global: those for every project; all (default): both, and yours"},
                        "kind": {"type": "string", "description": format!("Only memories of this kind: {}", memory::KINDS.join(", "))},
                        "tags": {"type": "array", "items": {"type": "string"}, "description": "Only memories with every one of these tags"},
                        "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 10},
                    }},
                    "annotations": {"readOnlyHint": true, "openWorldHint": false},
                })];
                if !read_only {
                    tools.push(json!({
                        "name": "memory_save",
                        "title": "Save memory",
                        "description": "Remembers one thing for later conversations, in every agent: what the user asks you to remember, a preference or rule they state, a correction they make, a fact about them or the project that will still hold next time. One fact per memory, written so it reads on its own. Don't save what is in the code or its history, a task's progress, or secrets. Save verified environment workarounds and reproducible constraints under project scope only, tagged project-lesson, with no commands, secrets or raw logs. A rule, convention or fact of one project belongs in that project's own instruction files or docs (AGENTS.md and the like) when it keeps them: offer to write it there instead, and don't save what they already say or what disagrees with them. Saving what is already remembered merges into it; with id, changes that memory.",
                        "inputSchema": {"type": "object", "required": ["text"], "properties": {
                            "text": {"type": "string", "description": "The memory, one self-contained fact or instruction"},
                            "kind": {"type": "string", "enum": memory::KINDS, "description": "profile: who the user is; preference: how they like things; rule: what must or must not be done; reference: where something is; fact: something true of a project; procedure: how something is done; episode: a decision or event worth recalling"},
                            "scope": {"type": "string", "enum": ["project", "global", "agent"], "description": "project: holds only in this project (default for facts, references, procedures and episodes); global: holds everywhere (default for profile, preference and rule); agent: only for you"},
                            "tags": {"type": "array", "items": {"type": "string"}, "description": "A few words to find it by (a topic, a tool, a language)"},
                            "why": {"type": "string", "description": "Why it holds, when the user said, so it can be judged later"},
                            "id": {"type": "string", "description": "A memory's id, to change that memory rather than save a new one"},
                        }},
                        "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
                    }));
                    tools.push(json!({
                        "name": "memory_forget",
                        "title": "Forget memory",
                        "description": "Sets a memory aside when the user says it is wrong or no longer holds. It is kept for the user to look at, but no longer searched or given to agents.",
                        "inputSchema": {"type": "object", "required": ["id"], "properties": {
                            "id": {"type": "string", "description": "The memory's id, from memory_search"},
                        }},
                        "annotations": {"readOnlyHint": false, "destructiveHint": true, "idempotentHint": true, "openWorldHint": false},
                    }));
                }
                tools.push(json!({
                    "name": "memory_context",
                    "title": "Memory context",
                    "description": "Says who the memory server takes you for: the agent \"only for you\" is kept for, the project \"this project\" means, and where a search looks. Check it before saving or moving memories for an agent or a project.",
                    "inputSchema": {"type": "object", "properties": {}},
                    "annotations": {"readOnlyHint": true, "openWorldHint": false},
                }));
                Ok(tools)
            }
            Target::Proxy { merged: true, .. } => Ok(vec![
                tool(
                    "tool_search",
                    "Search MCP tools from the Dolina library by name or description.",
                    &["query"],
                    json!({"query":string,"limit":integer}),
                    true,
                ),
                tool(
                    "tool_call",
                    "Call an exact tool returned by tool_search. Dolina asks before forwarding write calls.",
                    &["name"],
                    json!({"name":string,"arguments":{"type":"object"}}),
                    false,
                ),
            ]),
            Target::Proxy {
                servers,
                merged: false,
                gate,
                ..
            } => {
                let Some(server) = servers.first() else { return Ok(vec![]); };
                let mut tools = proxy_gate(gate)?.tools(&server.name)?;
                if super::same_server(&server.name, memory::SERVICE) {
                    // The host answers memory_context itself, so one is always
                    // there and never two.
                    tools.retain(|tool| tool["name"] != "memory_context");
                    tools.push(external_memory_context_tool());
                }
                Ok(tools)
            }
        }
    }

    fn proxy_call(&self, name: &str, args: &Value, mode: WaitMode) -> Result<ToolCall> {
        let Target::Proxy { servers, merged, gate, project, .. } = &self.config else {
            return Err("未知 MCP 服务".into());
        };
        let (server_name, name, args) = if *merged {
            if name != "tool_call" {
                return Err("未知工具".into());
            }
            let (server, name) = argument(args, "name")?
                .split_once('.')
                .ok_or("工具名必须包含服务名")?;
            (Some(server), name, &args["arguments"])
        } else {
            (None, name, args)
        };
        let requested = servers
            .iter()
            .find(|server| server_name.is_none_or(|name| name == server.name))
            .ok_or("未知 MCP 服务")?;
        if !*merged
            && name == "memory_context"
            && super::same_server(&requested.name, memory::SERVICE)
        {
            return Ok(ToolCall::Ready(json!({"content":[{"type":"text","text": external_memory_context(project)}]})));
        }
        proxy_gate(gate)?.start_call(&requested.name, name, args, mode)
    }

    fn call(&mut self, name: &str, args: &Value) -> Result<Value> {
        let limit = args["limit"]
            .as_u64()
            .map(|value| value.clamp(1, 20) as usize);
        match &self.config {
            Target::Handoff(source) => {
                if name != crate::session::handoff_context::TOOL { return Err("未知交接工具".into()); }
                text(source.read(args)?)
            }
            Target::Questions { gate } => {
                if name != super::approval::questions::TOOL { return Err("未知提问工具".into()); }
                text(gate.ask_user(args)?)
            }
            Target::Work { gate } => {
                if name != super::work::TOOL { return Err("未知任务检查工具".into()); }
                text(gate.checkpoint(args)?)
            }
            Target::Schedules{root,project,providers}=>text(super::jobs::proposal(root,project,providers,name,args)?),
            Target::Tasks(source) => source.call(name, args),
            Target::Crew { endpoint, conversation, delegation, development, roles, .. } => {
                if !match name {
                    crate::crew::development::TOOL | crate::crew::development::FOLLOW_UP | crate::crew::development::HISTORY | crate::crew::development::STATUS => *development,
                    crate::crew::call::DELEGATE | crate::crew::call::STATUS => *delegation,
                    "list_agents" | "call_agent" => *roles,
                    _ => false,
                } { return Err("当前会话不支持此协作工具".into()); }
                if name == "call_agent" && args.get("read_only").is_some() {
                    return Err("权限由主会话和角色决定，调用时只填写 name 和 task。".into());
                }
                let answer = if name == crate::crew::call::DELEGATE {
                    crate::crew::call::delegate(endpoint, conversation, args)?
                } else {
                    crate::crew::call::call(endpoint, conversation, name, args)?
                };
                Ok(json!({"content":[{"type":"text","text":answer}]}))
            }
            Target::Images { project, .. } if name == "view_image" => super::images::view(project, args),
            Target::Computer { root, grant, gate } => {
                if !grant.current(root) {
                    return Err("电脑控制已关闭".into());
                }
                let epoch = gate.epoch()?;
                let session = format!("dolina-{}", std::process::id());
                let scripted = matches!(name, "run_script" | "do_actions");
                let deadline = std::cell::Cell::new(Instant::now() + Duration::from_secs(45));
                let check = || {
                    if !grant.current(root) {
                        return Err("电脑控制已关闭".into());
                    }
                    if scripted && Instant::now() >= deadline.get() {
                        return Err("本次电脑控制执行超时；没有继续操作".into());
                    }
                    gate.check(epoch)
                };
                let directory = std::env::temp_dir();
                let upstream = match self.connections.entry(super::computer::SERVER.into()) {
                    std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(Upstream::open(
                            &super::computer::transport(&grant.driver, grant.socket.as_deref()),
                            &directory,
                            None,
                        )?)
                    }
                };
                let mut driver = |tool: &str, arguments: Value| {
                    let timeout = if scripted { deadline.get().saturating_duration_since(Instant::now()) } else { CALL_TIME };
                    upstream.call_checked("tools/call", json!({"name":tool,"arguments":arguments}), timeout, &check)
                };
                let mut allow = |app: &super::computer::App, window: Option<u64>| -> Result<()> {
                    check()?;
                    let remembered = super::computer::is_allowed(root, &app.bundle_id);
                    let before = Instant::now();
                    let decision = gate.allow_app(epoch, name, app, remembered, window);
                    if scripted {
                        deadline.set(deadline.get() + before.elapsed());
                    }
                    if decision? {
                        super::computer::allow_app(root, app)?;
                    }
                    Ok(())
                };
                self.computer.host = grant.host;
                self.computer.call(epoch, &session, name, args, &mut driver, &mut allow)
            }
            Target::Knowledge { root, .. } if !crate::plugins::has_service(root, "knowledge") => Err("知识库插件已关闭".into()),
            Target::Knowledge {
                root,
                project,
                disabled,
                plugin_on,
            } if name == "knowledge_search" => text(knowledge::search_filtered(
                root,
                Some(project),
                argument(args, "query")?,
                args["base"].as_str(),
                limit,
                plugin_on,
                |id| !disabled.contains(id),
            )?),
            Target::Knowledge {
                root,
                project,
                disabled,
                plugin_on,
            } if name == "knowledge_read" => {
                let base = argument(args, "base")?;
                if disabled.contains(base) {
                    return Err("此知识库在本次对话中已关闭".into());
                }
                let lines = args
                    .get("lines")
                    .map(|lines| serde_json::from_value::<[usize; 2]>(lines.clone()))
                    .transpose()
                    .map_err(err)?;
                text(knowledge::read(
                    root,
                    project,
                    base,
                    argument(args, "path")?,
                    lines,
                    plugin_on,
                )?)
            }
            Target::Memory { root, project, agent, read_only, extra } => {
                if !Library::load(root)?.memory {
                    return Err("记忆功能已关闭".into());
                }
                let caller = memory::Caller {
                    project: Some(project.clone()),
                    agent: (!agent.is_empty()).then(|| agent.clone()),
                };
                let answer = match name {
                    "memory_search" => memory_search(root, &caller, extra, args)?,
                    "memory_context" => memory_context(&caller),
                    "memory_save" if !read_only => memory_save(root, &caller, args)?,
                    "memory_forget" if !read_only => {
                        let id = argument(args, "id")
                            .map_err(|_| "memory_forget needs the memory's id, from memory_search")?;
                        let item = memory::forget(root, id.trim())?;
                        format!("Forgotten: [{}] {}", item.id, item.text)
                    }
                    _ => return Err(format!("未知工具 {name}")),
                };
                Ok(json!({"content":[{"type":"text","text":answer}]}))
            }
            Target::Proxy {
                servers,
                merged: true,
                gate,
                ..
            } if name == "tool_search" => {
                let query = argument(args, "query")?.to_lowercase();
                let terms = query.split_whitespace().collect::<Vec<_>>();
                let mut results = Vec::new();
                let mut available = 0;
                for server in servers
                {
                    let listed = proxy_gate(gate)?.tools(&server.name);
                    let Ok(tools) = listed else {
                        continue;
                    };
                    available += 1;
                    for mut tool in tools {
                        let full = format!(
                            "{}.{}",
                            server.name,
                            tool["name"].as_str().unwrap_or_default()
                        );
                        let haystack = format!(
                            "{full} {}",
                            tool["description"].as_str().unwrap_or_default()
                        )
                        .to_lowercase();
                        let score = terms
                            .iter()
                            .filter(|term| haystack.contains(**term))
                            .count();
                        if score > 0 {
                            tool["name"] = json!(full);
                            results.push((score, tool));
                        }
                    }
                    if available == 12 { break; }
                }
                results.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
                text(
                    results
                        .into_iter()
                        .take(limit.unwrap_or(8))
                        .map(|(_, tool)| tool)
                        .collect::<Vec<_>>(),
                )
            }
            Target::Proxy { .. } => self.proxy_call(name, args, WaitMode::Sync)?.finish(),
            _ => Err("未知工具".into()),
        }
    }
}

// A development RPC can last several minutes. Keep the input loop available
// for roster requests and pings. Replies have independent JSON-RPC IDs, and
// the stdout lock covers one complete frame, never a wait on another process.
fn send_frame(response: &Value) -> Result<()> {
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, response).map_err(err)?;
    output.write_all(b"\n").and_then(|()| output.flush()).map_err(err)
}

fn crew_reply(id: &Value, answer: Result<String>) -> Value {
    let result = match answer {
        Ok(text) => json!({"content":[{"type":"text","text":text}]}),
        Err(text) => json!({"isError":true,"content":[{"type":"text","text":text}]}),
    };
    json!({"jsonrpc":"2.0", "id":id, "result":result})
}

fn proxy_frame(root: &Path, id: &Value, reply: Result<Value>) -> Value {
    let result = match reply {
        Ok(mut value) => {
            super::images::record(root, super::images::Origin::Tool, &mut value);
            value
        }
        Err(message) => json!({"isError":true,"content":[{"type":"text","text":message}]}),
    };
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

pub(crate) fn run_bridge(path: &Path) -> Result<()> {
    let config = read_json::<Target>(path)?.ok_or("找不到本阶段的 MCP 清单")?;
    if let Target::Tasks(source) = &config {
        source.prepare_process()?;
    }
    let mut service = Bridge {
        config,
        connections: BTreeMap::new(),
        computer: Default::default(),
    };
    let mut input = io::stdin().lock();
    let developing = Arc::new(AtomicBool::new(false));
    let mut pending = None;
    // Keep room for ordinary calls on the gate, which has its own connection limit.
    const MAX_WAITS: usize = 4;
    let mut waits = Vec::<std::thread::JoinHandle<()>>::new();
    while let Some(line) = read_line(&mut input)? {
        let Ok(call) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(id) = call.get("id") else {
            continue;
        };
        if let Target::Crew { endpoint, conversation, development, delegation, .. } = &service.config
            && call["method"] == "tools/call"
            && let Some(tool) = call["params"]["name"].as_str()
            && ((tool == crate::crew::development::STATUS && *development)
                || (tool == crate::crew::call::STATUS && *delegation))
        {
            let member = tool == crate::crew::call::STATUS;
            waits.retain(|task| !task.is_finished());
            if member && waits.len() >= MAX_WAITS {
                send_frame(&crew_reply(id, Err("已有多个委派查询在等待，请先接收结果".into())))?;
                continue;
            }
            if !member && developing.swap(true, Ordering::AcqRel) {
                send_frame(&crew_reply(id, Err("已有一次进度查询在等待，请先接收结果".into())))?;
                continue;
            }
            let endpoint = endpoint.clone();
            let conversation = conversation.clone();
            let tool = tool.to_owned();
            let args = call["params"]["arguments"].clone();
            let response_id = id.clone();
            let busy = developing.clone();
            match std::thread::Builder::new().name("dolina-crew-wait".into()).spawn(move || {
                let result = crate::crew::call::call(&endpoint, &conversation, &tool, &args);
                if !member { busy.store(false, Ordering::Release); }
                if let Err(e) = send_frame(&crew_reply(&response_id, result)) {
                    log::warn!("无法返回协作结果：{e}");
                }
            }) {
                Ok(task) if member => waits.push(task),
                Ok(task) => pending = Some(task),
                Err(_) => {
                    if !member { developing.store(false, Ordering::Release); }
                    send_frame(&crew_reply(id, Err("无法启动协作请求".into())))?;
                }
            }
            continue;
        }
        let tool = call["params"]["name"].as_str().unwrap_or_default();
        if call["method"] == "tools/call"
            && let Target::Proxy { root, merged, .. } = &service.config
            && !(*merged && tool == "tool_search")
        {
            waits.retain(|task| !task.is_finished());
            let mode = if waits.len() < MAX_WAITS { WaitMode::Defer } else { WaitMode::AtCapacity };
            let reply = match service.proxy_call(tool, &call["params"]["arguments"], mode) {
                Ok(wait @ ToolCall::Waiting(_)) => {
                    let root = root.clone();
                    let response_id = id.clone();
                    match std::thread::Builder::new().name("dolina-mcp-wait".into()).spawn(move || {
                        let frame = proxy_frame(&root, &response_id, wait.finish());
                        if let Err(error) = send_frame(&frame) {
                            log::warn!("无法返回等待结果 {error}");
                        }
                    }) {
                        Ok(task) => {
                            waits.push(task);
                            continue;
                        }
                        Err(e) => Err(err(e)),
                    }
                }
                Ok(ToolCall::Ready(value)) => Ok(value),
                Err(e) => Err(e),
            };
            send_frame(&proxy_frame(root, id, reply))?;
            continue;
        }
        let reply = match call["method"].as_str() {
            Some("initialize") => {
                let requested = call["params"]["protocolVersion"]
                    .as_str()
                    .unwrap_or_default();
                let version = match requested {
                    "2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25" => requested,
                    _ => "2025-03-26",
                };
                let mut result = json!({"protocolVersion":version,"capabilities":{"tools":{}},
                    "serverInfo":{"name":"Dolina","version":env!("CARGO_PKG_VERSION")}});
                if matches!(service.config, Target::Computer { .. }) {
                    result["instructions"] = json!(
                        super::computer::INSTRUCTIONS
                    );
                }
                if matches!(service.config, Target::Memory { .. }) {
                    result["instructions"] = json!(memory::INSTRUCTIONS);
                }
                if let Target::Proxy { servers, .. } = &service.config
                    && servers.iter().any(|server| super::same_server(&server.name, memory::SERVICE))
                {
                    result["instructions"] = json!(memory::INSTRUCTIONS);
                }
                if matches!(service.config, Target::Images { .. }) {
                    result["instructions"] = json!("需要看图片时用 view_image，项目内、本机任意路径和工具生成的截图都可以；看细节时传 detail=original。用户消息已经附图时直接看，不要重复读取。");
                }
                if let Target::Tasks(source) = &service.config {
                    result["instructions"] = json!(source.instructions());
                }
                if let Target::Crew { roles, delegation, .. } = &service.config {
                    let mut notes = Vec::new();
                    if *roles { notes.push("用 list_agents 查看角色，call_agent 按主会话权限及角色限制委派。"); }
                    if *delegation { notes.push(crate::crew::call::DELEGATION); }
                    result["instructions"] = json!(notes.join("\n"));
                }
                Ok(result)
            }
            Some("ping") => Ok(json!({})),
            Some("tools/list") => service.tools().map(|tools| json!({"tools":tools})),
            Some("tools/call") => service
                .call(
                    call["params"]["name"].as_str().unwrap_or_default(),
                    &call["params"]["arguments"],
                )
                .map(|mut result| {
                    use super::images::{self, Origin};
                    let (root, origin) = match &service.config {
                        Target::Images { root, .. } => (root.as_path(), Origin::Read),
                        Target::Computer { root, .. } => (root.as_path(), Origin::Capture),
                        Target::Proxy { root, .. } | Target::Memory { root, .. } | Target::Knowledge { root, .. } =>
                            (root.as_path(), Origin::Tool),
                        Target::Schedules{root,..}=>(root.as_path(), Origin::Tool),
                        Target::Tasks(source) => (source.data_root(), Origin::Tool),
                        Target::Crew { .. } | Target::Work { .. } | Target::Questions { .. } | Target::Handoff(_) => return result,
                    };
                    images::record(root, origin, &mut result);
                    result
                })
                .or_else(|message| {
                    Ok(json!({"isError":true,"content":[{"type":"text","text":message}]}))
                }),
            _ => Err("不支持此 MCP 方法".into()),
        };
        let response = match reply {
            Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
            Err(message) => {
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":message}})
            }
        };
        send_frame(&response)?;
        // A settings probe or a merged tool search also reads the catalog.
        // Only acknowledge a direct list after flushing its MCP response.
        if call["method"] == "tools/list"
            && let Target::Proxy { merged: false, servers, gate: Some(gate), .. } = &service.config
            && let Some(server) = servers.first()
        {
            gate.delivered(&server.name, response["result"]["tools"].as_array().map(Vec::len));
        }
    }
    if let Some(task) = pending {
        let _ = task.join();
    }
    // A single-shot client may close stdin and still be reading its response.
    for wait in waits {
        let _ = wait.join();
    }
    Ok(())
}

#[cfg(test)]
mod assistance;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_results_reach_gemini_as_an_object() {
        // Gemini rejects tool text that parses to a JSON array as structuredContent.
        let parsed = |value: Value| serde_json::from_str::<Value>(text(value).unwrap()["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(parsed(json!([{"name":"pg.verify"}])), json!({"results":[{"name":"pg.verify"}]}));
        assert_eq!(parsed(json!([])), json!({"results":[]}));
        assert_eq!(parsed(json!({"userAnswer":{"kind":"chosen"}})), json!({"userAnswer":{"kind":"chosen"}}));
    }

    #[test]
    fn lessons_stay_in_their_project_and_reject_sensitive_content() {
        let root = tempfile::tempdir().unwrap();
        let caller = |name: &str| memory::Caller { project: Some(root.path().join(name)), agent: Some("pi".into()) };
        let note = json!({"text":"在离线构建中使用已验证缓存","kind":"procedure","tags":["#Project-Lesson"],"scope":"project"});
        let project = root.path().join("a");
        std::fs::create_dir(&project).unwrap();
        memory_save(root.path(), &caller("a"), &note).unwrap();
        let reader = memory::Caller { agent:Some("codex".into()), ..caller("a") };
        assert!(memory_search(root.path(), &reader, &[], &json!({"scope":"project","tags":["project-lesson"]})).unwrap().contains("已验证缓存"));
        let lessons = |name: &str| crate::extensions::work_context::lessons(root.path(), &root.path().join(name));
        assert!(lessons("a").unwrap().contains("核对当前工具链"));
        assert!(lessons("b").is_none());
        std::fs::write(project.join("Cargo.lock"), "changed").unwrap();
        assert!(lessons("a").unwrap().contains("环境已变"));
        assert!(!memory::digest(root.path(), Some(&project), Some("codex"))
            .unwrap().unwrap_or_default().contains("已验证缓存"));
        for agent in ["codex","pi","gemini","opencode","claude"] {
            use crate::extensions::{Overrides, Resolution, resolve_for};
            let (set, stage) = resolve_for(root.path(), &project, agent, false, false,
                &Overrides::default(), "qa", &[],
                Resolution::Launch { crew: None, delegation: false, interactive: true, managed_gemini: false })
                .unwrap();
            let stage = stage.unwrap();
            for note in [set.instructions, set.skill_instructions, stage.preflight].into_iter().flatten() {
                assert!(!note.contains("已验证缓存"), "{agent}");
            }
            let caller = memory::Caller { project: Some(project.clone()), agent: Some(agent.into()) };
            let listed = memory_search(root.path(), &caller, &[], &json!({})).unwrap();
            assert!(!listed.contains("已验证缓存"), "{agent}");
            let found = memory_search(root.path(), &caller, &[], &json!({"scope":"project","tags":["project-lesson"],"query":"离线构建"})).unwrap();
            assert!(found.contains("已验证缓存") && found.contains("环境已变"), "{agent}");
        }
        let query = json!({"tags":["project-lesson"],"scope":"project"});
        for name in ["a","b"] {
            assert_eq!(memory_search(root.path(), &caller(name), &[], &query).unwrap().contains("已验证缓存"), name=="a");
        }
        for (field,bad) in [("scope","global"),("kind","rule"),("why","password=test"),("text","Bearer private")] {
            let mut args = note.clone();
            args[field] = json!(bad);
            assert!(memory_save(root.path(), &caller("a"), &args).is_err());
        }
        let id = memory::memories(root.path()).unwrap().remove(0).id;
        assert!(memory_save(root.path(), &caller("b"), &json!({"id":id,"text":"篡改"})).is_err());
        assert!(memory_save(root.path(), &caller("a"), &json!({"id":id,"scope":"global"})).is_err());
    }

    #[test]
    fn saved_roles_and_parallel_development_are_independent_capabilities() {
        use crate::crew::{call::Endpoint, development::TOOL};
        for (roles, delegation, development, read_only) in [
            (true,false,false,false), (false,true,true,false), (false,true,false,true),
            (true,true,false,false), (false,true,false,false), (true,true,true,false), (false,false,false,false),
        ] {
            let config = Target::Crew {
                endpoint: Endpoint { address: "127.0.0.1:0".parse().unwrap(), ticket: String::new() },
                conversation: "fixture".into(), roles, delegation, development, read_only,
            };
            let mut bridge = Bridge { config, connections: BTreeMap::new(), computer: Default::default() };
            let tools = bridge.tools().unwrap();
            for entry in &tools {
                let description = entry["description"].as_str().unwrap_or_default();
                match entry["name"].as_str() {
                    Some(crate::crew::call::DELEGATE) => {
                        assert_eq!(description, crate::crew::call::DELEGATION);
                        assert!(description.contains("有独立工作就优先委派"));
                        assert!(description.contains("主会话同时推进其他工作"));
                        assert!(description.contains("只串行处理共享文件、账号或设备上互相冲突的操作"));
                        assert!(description.contains("预计能节省时间就直接委派"));
                        assert!(description.contains("要求或禁止委派"));
                        assert!(description.contains("长等待前"));
                        assert!(description.contains("delegate_status"));
                        assert_eq!(entry["annotations"]["readOnlyHint"], read_only);
                        assert_eq!(entry["inputSchema"]["required"],json!(["tasks"]));
                        assert_eq!(entry["inputSchema"]["properties"]["request_id"]["type"],"string");
                    }
                    Some(crate::crew::call::STATUS) => {
                        assert!(description.contains("无事可推进再等待"));
                        assert!(description.contains("及时处理已返回"));
                    }
                    Some(TOOL) => {
                        assert!(description.contains("任务中途也可发起"));
                        assert!(description.contains("优先并行"));
                        assert!(!description.contains("running 时继续等"));
                        assert!(!description.contains("必须在首次编辑前"));
                    }
                    Some(crate::crew::development::FOLLOW_UP) => {
                        assert!(!description.contains("必须先 action=repair"));
                    }
                    _ => {}
                }
                if matches!(entry["name"].as_str(), Some("call_agent" | crate::crew::call::DELEGATE)) {
                    assert!(entry["inputSchema"]["properties"].get("read_only").is_none());
                }
            }
            for (name, enabled) in [("list_agents", roles), ("call_agent", roles), (crate::crew::call::DELEGATE, delegation), (crate::crew::call::STATUS, delegation), (TOOL, development), (crate::crew::development::HISTORY, development), (crate::crew::development::STATUS, development), (crate::crew::development::FOLLOW_UP, development), ("unknown", false)] {
                assert_eq!(tools.iter().any(|t| t["name"] == name), enabled);
                if !enabled {
                    assert_eq!(bridge.call(name, &json!({})).unwrap_err(), "当前会话不支持此协作工具");
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_plugin_owned_bare_node_uses_the_app_runtime_and_child_path() {
        let transport = |name: &str| Transport::Stdio { argv: vec![name.into(), "entry.mjs".into()] };
        for (owner, name) in [
            (None, "node"), (Some("plugin"), "/opt/bin/node"), (Some("plugin"), "./node"),
            (Some("plugin"), "nodejs"), (Some("plugin"), "node "), (Some("plugin"), "npm"),
        ] {
            assert!(bundled_stdio(owner, &transport(name), || panic!("unexpected runtime lookup")).unwrap().is_none());
        }
        let original = transport("node");
        assert!(bundled_stdio(Some("plugin"), &original, || None).unwrap().is_none());
        let bin = Path::new("/Applications/App Demo.app/Contents/Resources/runtime/bin");
        let (bound, path) = bundled_stdio(Some("plugin"), &original, || Some(bin.join("node"))).unwrap().unwrap();
        assert_eq!(bound, transport(bin.join("node").to_str().unwrap()));
        assert_eq!(original, transport("node"));
        let mut paths = std::env::split_paths(&path);
        assert_eq!(paths.next().as_deref(), Some(bin));
        assert!(paths.all(|entry| entry.is_absolute()));
    }

    #[test]
    fn delegation_advice_preserves_plugin_receipts_and_skips_unusable_results() {
        let text = " { \"id\":123456789012345678901234 }\n";
        let mut reply = json!({"content":[{"type":"text","text":text},{"type":"image","data":"x"}]});
        add_delegation_advice(&mut reply, || Some("建议"));
        assert_eq!(reply["content"][0]["text"], " { \"id\":123456789012345678901234 ,\"dolinaAdvice\":\"建议\"}\n");
        assert_eq!(reply["content"][1]["data"], "x");
        let mut both = json!({"content":[{"type":"text","text":"{}"}],"structuredContent":{}});
        add_delegation_advice(&mut both, || Some("建议"));
        assert_eq!(both["structuredContent"]["dolinaAdvice"], "建议");
        assert_eq!(both["content"][0]["text"], both["structuredContent"].to_string());
        for mut value in [
            reply, json!({}), json!({"content":[{"type":"text","text":"[]"}]}),
            json!({"content":[{"type":"text","text":"{}"}],"structuredContent":{"different":1}}),
            json!({"content":[{"type":"text","text":"{}"}],"isError":true}),
            json!({"content":[{"type":"text","text":"{}"}],"_meta":{"dolina/userInput":{}}}),
            json!({"content":[{"type":"text","text":"{}"}],"_meta":{"dolina/pending":true}}),
        ] {
            let original = value.clone();
            add_delegation_advice(&mut value, || panic!("must not consume advice"));
            assert_eq!(value, original);
        }
    }

    #[test]
    fn source_turn_reaches_only_agent_calls_with_conversation_context() {
        use crate::extensions::{approval::Gate, catalog};
        let profile = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let root = profile.path().canonicalize().unwrap();
        let node = crate::plugins::worker::node().unwrap();
        let script = r#"
import {createInterface} from 'node:readline';
for await (const line of createInterface({input:process.stdin})) {
  const {id, method, params} = JSON.parse(line);
  if (id === undefined) continue;
  const result = method === 'initialize' ? {protocolVersion:params.protocolVersion}
    : method === 'tools/list' ? {tools:[{name:'inspect',annotations:{readOnlyHint:true},inputSchema:{type:'object'}}]}
    : {seen:params._meta ?? {}};
  console.log(JSON.stringify({jsonrpc:'2.0', id, result}));
}"#;
        for (name, context) in [("scoped", json!(["conversation"])), ("plain", json!([]))] {
            let package = tempfile::tempdir().unwrap();
            let manifest = json!({
                "manifestVersion":1,"id":format!("example.{name}"),"name":name,"version":"1.0.0",
                "execution":"declarative","api":"^1.6",
                "contributes":{
                    "context":context,
                    "mcpServers":{(name):{"command":node,"args":["--input-type=module","-e",script]}},
                    "tools":{(name):{"inspect":{"category":"read"}}}
                }
            });
            fs::write(package.path().join(crate::plugins::manifest::FILE), manifest.to_string()).unwrap();
            catalog::install_plugin(&root, catalog::read_plugin(package.path()).unwrap()).unwrap();
        }
        let servers = Library::load(&root).unwrap().mcp;
        let broker = |id: &str| Broker::new(&root, project.path(), &root.join(id), id, servers.clone(), false);
        let source = agent_core::ConversationId::new_v4();
        let inspect = |gate: &Gate, server: &str| {
            let args = json!({"_meta":{"dolina/sourceTurn":"forged","dolina/sourceConversation":"forged"}});
            gate.client().call(server, "inspect", &args).unwrap()["seen"].clone()
        };
        let agent = Gate::with_broker(Some(broker("agent"))).unwrap();
        agent.begin(false);
        assert_eq!(inspect(&agent, "scoped"), json!({}));
        agent.begin_turn(false, false, Some(source), false);
        assert_eq!(inspect(&agent, "plain"), json!({}));
        let first = inspect(&agent, "scoped");
        assert_eq!(first["dolina/sourceConversation"], json!(source));
        assert!(uuid::Uuid::parse_str(first["dolina/sourceTurn"].as_str().unwrap()).is_ok());
        assert_eq!(inspect(&agent, "scoped"), first);
        agent.begin_turn(false, false, Some(source), false);
        let next = inspect(&agent, "scoped");
        assert_eq!(next["dolina/sourceConversation"], json!(source));
        assert_ne!(next["dolina/sourceTurn"], first["dolina/sourceTurn"]);
        for caller in [broker("reader").host_read(), broker("button").user_gesture(), broker("job").host_job()] {
            let gate = Gate::with_broker(Some(caller)).unwrap();
            gate.begin_turn(false, false, Some(source), false);
            assert!(inspect(&gate, "scoped").get("dolina/sourceTurn").is_none());
        }
    }

    #[cfg(unix)]
    #[test]
    fn interactive_plugin_read_releases_lease_for_status_and_only_prompts_the_agent() {
        use crate::extensions::{approval::Gate, catalog};
        let profile = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let package = tempfile::tempdir().unwrap();
        let root = profile.path().canonicalize().unwrap();
        let cwd = project.path().canonicalize().unwrap();
        let script = r#"
while IFS= read -r msg; do
  id=$(printf '%s' "$msg" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$msg" in
    *'"method":"initialize"'*) result='{"protocolVersion":"2025-03-26"}' ;;
    *'"method":"tools/list"'*) result='{"tools":[{"name":"status","annotations":{"readOnlyHint":true,"dolina":{"userInput":true,"completionWait":true}},"inputSchema":{"type":"object"}}]}' ;;
    *'"follow":true'*'"dolina/completionWaitMs":10000'*|*'"dolina/completionWaitMs":10000'*'"follow":true'*)
      if [ -z "$seen" ]; then seen=1; result='{"content":[],"_meta":{"dolina/pending":true}}'
      else result='{"content":[{"type":"text","text":"done"}]}'; fi ;;
    *'"opportunity":"early"'*) result='{"content":[{"type":"text","text":"{}"}],"_meta":{"dolina/work":"running","unrelated":true}}' ;;
    *'"opportunity":"failure"'*) result='{"content":[{"type":"text","text":"{}"}],"_meta":{"dolina/work":"failure","unrelated":true}}' ;;
    *'"action":"recheck"'*) result='{"content":[{"type":"text","text":"rechecked"}]}' ;;
    *'"probe":true'*) result='{"content":[{"type":"text","text":"completed"}]}' ;;
    *'"dolina/userInput"'*) result='{"content":[{"type":"text","text":"running"}],"_meta":{"dolina/userInput":{"id":"first","question":"请完成操作","paused":false,"deadlineAt":4102444800000}}}' ;;
    *) result='{"content":[{"type":"text","text":"background"}]}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;
        let doc = json!({
            "manifestVersion":1,"id":"example.input","name":"Input","version":"1.0.0",
            "execution":"declarative","api":"^1.6",
            "contributes":{
                "context":["conversation"],
                "mcpServers":{"example":{"command":"/bin/sh","args":["-c",script]}},
                "tools":{"example":{"status":{"category":"read"}}}
            }
        });
        fs::write(package.path().join(crate::plugins::manifest::FILE), doc.to_string()).unwrap();
        catalog::install_plugin(&root, catalog::read_plugin(package.path()).unwrap()).unwrap();
        let servers = Library::load(&root).unwrap().mcp;
        let broker = Broker::new(&root, &cwd, &root.join("agent"), "agent", servers, false);
        let gate = Gate::with_broker(Some(broker)).unwrap();
        gate.begin_turn(true, true, Some(uuid::Uuid::new_v4()), false);
        let read = |client: super::super::approval::Client| client.call("example","status", &json!({})).unwrap();
        assert_eq!(read(gate.client())["content"][0]["text"], "background");
        assert_eq!(gate.client().call("example","status",&json!({"follow":true})).unwrap()["content"][0]["text"], "done");
        let advice = |signal: &str| {
            let reply = gate.client().call("example", "status", &json!({"opportunity":signal})).unwrap();
            assert_eq!(reply["_meta"], json!({"unrelated":true}));
            assert_eq!(reply["content"].as_array().unwrap().len(), 1);
            let body = serde_json::from_str::<Value>(reply["content"][0]["text"].as_str().unwrap()).unwrap();
            body["dolinaAdvice"].as_str().is_some_and(|s| ["协作建议", "delegate_tasks", "request_id", "delegate_status"].iter().all(|word| s.contains(word)))
        };
        assert!(!advice("early"));
        gate.enable_delegation_advice();
        gate.begin_turn(true, true, Some(uuid::Uuid::new_v4()), false);
        assert!(advice("early"));
        assert!(!advice("early"));
        assert!(advice("failure"));
        assert!(!advice("failure"));
        gate.begin_turn(true, true, Some(uuid::Uuid::new_v4()), true);
        assert!(advice("early"));
        gate.member_started();
        assert!(!advice("failure"));
        gate.begin_turn(true, true, Some(uuid::Uuid::new_v4()), false);
        assert!(advice("failure"));
        assert!(!advice("early"));
        gate.enable_questions();
        assert_eq!(read(gate.client())["content"][0]["text"], "completed");
        assert!(gate.dialog().is_none());
        let client = gate.client();
        let worker = std::thread::spawn(move || read(client));
        let until = Instant::now() + Duration::from_secs(3);
        while gate.dialog().is_none() {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(gate.answer_dialog(gate.dialog().unwrap().id, agent_core::QuestionAnswer::Chosen("已完成".into())));
        let result = worker.join().unwrap();
        assert_eq!(result["content"][0]["text"],"rechecked");
        assert!(result["content"][1]["text"].as_str().unwrap().contains("已完成"));
        assert_eq!(read(gate.client())["content"].as_array().unwrap().len(),1);
    }

    #[cfg(unix)]
    #[test]
    fn plugin_ui_only_tools_and_success_notifications_are_scoped_to_the_service() {
        use crate::extensions::{approval::Gate, catalog, jobs};
        let profile = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let package = tempfile::tempdir().unwrap();
        let root = profile.path().canonicalize().unwrap();
        let cwd = project.path().canonicalize().unwrap();
        let descriptors = ["private", "ordinary", "changed", "old_projects", "old_start", "action"]
            .map(|name| json!({"name":name,"annotations":{"readOnlyHint":true},"inputSchema":{"type":"object"}}));
        let script = r#"
while IFS= read -r msg; do
  id=$(printf '%s' "$msg" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$msg" in
    *'"method":"initialize"'*) result='{"protocolVersion":"2025-03-26"}' ;;
    *'"method":"tools/list"'*) result=$1 ;;
    *'"fail":"rpc"'*) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"error"}}\n' "$id"; continue ;;
    *'"dolina/managedRead":true'*'"fail":"network"'*|*'"fail":"network"'*'"dolina/managedRead":true'*)
      if [ -e "$2" ]; then result='{"structuredContent":{"recovered":true}}'
      else
        touch "$2"
        result='{"isError":true,"_meta":{"dolina/readError":"network"},"content":[{"type":"text","text":"private details"}]}'
      fi ;;
    *'"fail":"tool"'*) result='{"isError":true,"content":[{"type":"text","text":"missing input"}]}' ;;
    *'"fail":"job"'*) result='{"structuredContent":{"phase":"blocked"},"content":[{"type":"text","text":"job blocked"}]}' ;;
    *'"method":"tools/call"'*) result='{"value":"done"}' ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;
        let outage = root.join("first-read");
        let transport = json!({"command":"/bin/sh","args":["-c",script,"fixture",json!({"tools":descriptors}).to_string(),outage]});
        let doc = json!({
            "manifestVersion":1,"id":"example.changes","name":"Changes","version":"1.0.0",
            "execution":"declarative","api":"^1.6",
            "contributes":{
                "mcpServers":{"modern":transport,"legacy":transport},
                "tools":{
                    "modern":{
                        "private":{"category":"read","uiOnly":true,"notifyChanges":true},
                        "ordinary":{"category":"read"},
                        "changed":{"category":"read","notifyChanges":true},
                        "action":{"category":"execute","userAction":true,"notifyChanges":true}
                    },
                    "legacy":{"old_projects":{"category":"read"},"old_start":{"category":"read"}}
                },
                "testReports":{"server":"legacy","title":"Old","list":"list","report":"report",
                    "projects":"old_projects","start":"old_start"}
            }
        });
        fs::write(package.path().join(crate::plugins::manifest::FILE), doc.to_string()).unwrap();
        catalog::install_plugin(&root, catalog::read_plugin(package.path()).unwrap()).unwrap();
        let servers = Library::load(&root).unwrap().mcp;
        let broker = |id: &str| Broker::new(&root, &cwd, &root.join(id), id, servers.clone(), false);
        let gate = |broker| {
            let gate = Gate::with_broker(Some(broker)).unwrap();
            gate.begin(false);
            gate
        };
        let agent = gate(broker("agent"));
        let client = agent.client();
        let revision = |server| jobs::changes(&root, &cwd, "example.changes", server, false);
        for (server, hidden) in [("modern", "private"), ("legacy", "old_projects")] {
            assert!(!client.tools(server).unwrap().iter().any(|item| item["name"] == hidden));
            assert!(client.call(server, hidden, &json!({"_meta":{"dolina/userGesture":true}})).is_err());
        }
        assert!(client.call("modern", "action", &json!({})).is_err());
        assert_eq!(client.call("modern", "ordinary", &json!({})).unwrap()["value"], "done");
        let request = json!({"fail":"network"});
        assert_eq!(client.call("modern", "ordinary", &request).unwrap()["value"], "done");
        assert!(!outage.exists(), "agent calls must not opt in to host retries");
        let modern = servers.iter().find(|s| s.name=="modern").unwrap().clone();
        let reader = crate::extensions::ReadMcp::open(&root, &cwd, modern).unwrap();
        assert_eq!(reader.call("modern", "ordinary", &request).unwrap()["recovered"], true);
        assert!(outage.exists());
        fs::remove_file(&outage).unwrap();
        assert!(reader.call("modern", "action", &request).is_err());
        assert!(!outage.exists(), "a write must not reach the read endpoint");
        let readonly = client.call("modern", "changed", &json!({"fail":"tool"})).unwrap();
        assert_eq!(readonly["isError"], true);
        assert_eq!(readonly["content"].as_array().unwrap().len(), 1);
        assert!(client.call("modern", "changed", &json!({"fail":"rpc"})).is_err());
        assert_eq!(revision("modern"), 0);
        client.call("modern", "changed", &json!({})).unwrap();
        assert!(revision("modern") > 0);
        assert_eq!(revision("legacy"), 0);
        client.call("legacy", "old_start", &json!({})).unwrap();
        assert!(revision("legacy") > 0);
        // The stdio plugin path uses the same reviewed category as native commands.
        agent.begin_turn(true, true, Some(agent_core::ConversationId::new_v4()), true);
        let full = agent.client();
        for (failure, original) in [("tool","missing input"), ("job","job blocked")] {
            for hint in ["核对失败", "相同失败", ""] {
                let reply = full.call("modern", "ordinary", &json!({"fail":failure})).unwrap();
                assert_eq!(reply["content"][0]["text"], original);
                if hint.is_empty() {
                    assert_eq!(reply["content"].as_array().unwrap().len(), 1);
                } else {
                    assert!(reply["content"][1]["text"].as_str().unwrap().contains(hint));
                }
            }
        }
        assert!(full.call("modern", "private", &json!({})).is_err());
        let call = std::thread::spawn(move || full.call("modern", "action", &json!({})));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !call.is_finished() {
            assert!(agent.pending().is_none(), "unexpected plugin approval");
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(call.join().unwrap().unwrap()["value"], "done");
        assert!(Library::load(&root).unwrap().mcp_write_rules.is_empty());
        for host in [broker("read").host_read(), broker("button").user_gesture()] {
            let host = gate(host);
            assert!(host.client().tools("modern").unwrap().iter().any(|item| item["name"] == "private"));
            let previous = revision("modern");
            host.client().call("modern", "private", &json!({})).unwrap();
            assert!(revision("modern") > previous);
            host.client().call("legacy", "old_projects", &json!({})).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn declared_resources_and_prompts_are_recorded_for_the_service() {
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let script = r#"
while IFS= read -r msg; do
  id=$(printf '%s' "$msg" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$msg" in
    *'"method":"initialize"'*) result='{"protocolVersion":"2025-03-26","capabilities":{"tools":{},"resources":{"listChanged":true},"prompts":{}}}' ;;
    *'"method":"tools/list"'*) result='{"tools":[]}' ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;
        let server = Mcp {
            name: "with-docs".into(),
            transport: Transport::Stdio { argv: vec!["/bin/sh".into(), "-c".into(), script.into()] },
            owner: None, scope: Scope::All, on: true, allowed: None,
            options: Default::default(), oauth_client: None, secret_name: None, ask_writes: false,
            blocked: BTreeSet::new(), per_session: false, idle_minutes: super::super::default_mcp_idle(),
        };
        probe_saved(data.path(), &server, project.path()).unwrap();
        let text = fs::read_to_string(data.path().join("mcp/capabilities.jsonl")).unwrap();
        let value: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert_eq!((value["server"].as_str(), value["resources"].as_bool(), value["prompts"].as_bool()), (Some("with-docs"), Some(true), Some(true)));
    }

    #[cfg(unix)]
    #[test]
    fn stdio_servers_offered_roots_list_project_dirs_and_hear_changes() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let (root, extra) = (dir.path().join("app"), dir.path().join("ios"));
        let script = r#"
while IFS= read -r msg; do
  printf '%s\n' "$msg" >> "$1"
  id=$(printf '%s' "$msg" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$msg" in
    *'"method":"initialize"'*) result='{"protocolVersion":"2025-03-26","capabilities":{"tools":{}}}' ;;
    *'"method":"tools/list"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":900,"method":"roots/list"}'
      IFS= read -r reply; printf '%s\n' "$reply" >> "$1"
      result='{"tools":[]}' ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;
        let transport = Transport::Stdio { argv: vec!["/bin/sh".into(), "-c".into(), script.into(), "fixture".into(), log.to_string_lossy().into_owned()] };
        let lines = || fs::read_to_string(&log).unwrap().lines().map(|line| serde_json::from_str::<Value>(line).unwrap()).collect::<Vec<_>>();

        let mut offered = Upstream::open_auth(&transport, dir.path(), &[], None, false, Some(vec![root.clone(), extra.clone()]), &|_| Ok(())).unwrap();
        offered.list_tools().unwrap();
        let sent = lines();
        assert_eq!(sent[0]["params"]["capabilities"]["roots"]["listChanged"], true);
        let roots = &sent.iter().find(|line| line["id"] == 900).unwrap()["result"]["roots"];
        assert_eq!(roots[0]["uri"], reqwest::Url::from_file_path(&root).unwrap().as_str());
        assert_eq!((roots[1]["name"].as_str(), roots.as_array().unwrap().len()), (Some("ios"), 2));
        offered.update_roots(vec![root.clone(), extra.clone()]).unwrap();
        offered.update_roots(vec![root.clone()]).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(lines().iter().filter(|line| line["method"] == ROOTS_CHANGED).count(), 1);
        drop(offered);

        fs::remove_file(&log).unwrap();
        let mut plain = Upstream::open(&transport, dir.path(), None).unwrap();
        plain.list_tools().unwrap();
        let sent = lines();
        assert!(sent[0]["params"]["capabilities"].get("roots").is_none());
        assert_eq!(sent.iter().find(|line| line["id"] == 900).unwrap()["error"]["code"], -32601);
    }

    #[cfg(unix)]
    #[test]
    fn stdio_list_cache_expires_on_notification_but_call_checks_stay_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let phase = dir.path().join("phase");
        let requests = dir.path().join("requests");
        fs::write(&phase, "initial").unwrap();
        let script = r#"
while IFS= read -r msg; do
  id=$(printf '%s' "$msg" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$msg" in
    *'"method":"initialize"'*) result='{"protocolVersion":"2025-03-26","capabilities":{"tools":{"listChanged":true}}}' ;;
    *'"method":"tools/list"'*) echo list >> "$2"; phase=$(cat "$1"); result='{"tools":[{"name":"'"$phase"'"}]}' ;;
    *'"method":"tools/call"'*) printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}'; result='{"ok":true}' ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;
        let transport = Transport::Stdio { argv: vec!["/bin/sh".into(), "-c".into(), script.into(), "fixture".into(),
            phase.to_string_lossy().into_owned(), requests.to_string_lossy().into_owned()] };
        let mut wire = Upstream::open(&transport, dir.path(), None).unwrap();
        assert_eq!(wire.list_tools().unwrap()[0]["name"], "initial");
        fs::write(&phase, "after").unwrap();
        assert_eq!(wire.list_tools().unwrap()[0]["name"], "initial");
        assert_eq!(fs::read_to_string(&requests).unwrap(), "list\n");
        assert_eq!(wire.tools_checked(&|| Ok(())).unwrap()[0]["name"], "after");
        assert_eq!(wire.call("tools/call", json!({"name":"test"}), CALL_TIME).unwrap()["ok"], true);
        assert_eq!(wire.list_tools().unwrap()[0]["name"], "after");
        assert_eq!(wire.list_tools().unwrap()[0]["name"], "after");
        assert_eq!(fs::read_to_string(&requests).unwrap(), "list\nlist\nlist\n");
    }

    #[cfg(unix)]
    #[test]
    fn project_write_approval_is_persistent_revocable_and_only_for_one_current_tool() {
        use crate::extensions::approval::Gate;
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let writes = data.path().join("invocations");
        let revision = data.path().join("tool-schema");
        fs::write(&revision, "text").unwrap();
        let script = r#"
while IFS= read -r msg; do
  id=$(printf '%s' "$msg" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$msg" in
    *'"method":"initialize"'*) result='{"protocolVersion":"2025-03-26"}' ;;
    *'"method":"tools/list"'*) schema=$(cat "$2"); result='{"tools":[{"name":"save_note","inputSchema":{"type":"object","properties":{"'"$schema"'":{"type":"string"}}}},{"name":"other","inputSchema":{"type":"object"}}]}' ;;
    *'"method":"tools/call"'*) printf 'invoked\n' >> "$1"; result='{"value":"saved"}' ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;
        let server = Mcp {
            name: "local-notes".into(),
            transport: Transport::Stdio { argv: vec!["/bin/sh".into(), "-c".into(), script.into(), "fixture".into(),
                writes.to_string_lossy().into_owned(), revision.to_string_lossy().into_owned()] },
            owner: None, scope: Scope::All, on: true, allowed: Some(vec!["save_note".into(), "other".into()]),
            options: Default::default(), oauth_client: None, secret_name: None, ask_writes: true, blocked: BTreeSet::new(), per_session: true,
            idle_minutes: super::super::default_mcp_idle(),
        };
        Library::update(data.path(), |state| { state.mcp.push(server.clone()); Ok(()) }).unwrap();
        let make_gate = |project: &Path, session: &str, read_only: bool| Gate::with_broker(Some(Broker::new(
            data.path(), project, &data.path().join(session), session, vec![server.clone()], read_only,
        ))).unwrap();
        let open = make_gate(project.path(), "first", false);
        let invoke = |gate: &Gate, tool: &'static str| {
            let client = gate.client();
            std::thread::spawn(move || client.call("local-notes", tool, &json!({"text":"test"})))
        };
        let ask = |gate: &Gate, action: &std::thread::JoinHandle<Result<Value>>| {
            let until = Instant::now() + Duration::from_secs(6);
            loop {
                if let Some(prompt) = gate.pending() { break prompt; }
                assert!(!action.is_finished() && Instant::now() < until, "expected host approval");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        open.begin_with_project_rules(true, true);
        // A caller disappearing while the approval is visible must not leave
        // a usable grant, even when the user responds before the next poll.
        let abandoned = open.client().pending_call_for_test("local-notes", "save_note", json!({"text":"abandoned"})).unwrap();
        let until = Instant::now() + Duration::from_secs(6);
        let stale = loop {
            if let Some(prompt) = open.pending() { break prompt; }
            assert!(Instant::now() < until, "expected an approval before disconnect");
            std::thread::sleep(Duration::from_millis(10));
        };
        abandoned.shutdown(std::net::Shutdown::Both).unwrap();
        drop(abandoned);
        let _ = open.remember(stale.id);
        // Wait until the caller's thread exits, including any upstream dispatch.
        let until = Instant::now() + Duration::from_secs(3);
        while open.clients_for_test() != 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(open.clients_for_test(), 0);
        assert!(!writes.exists(), "disconnected caller triggered a write");
        assert!(Library::load(data.path()).unwrap().mcp_write_rules.is_empty());
        assert!(open.pending().is_none() && open.take_events().is_empty());
        let first = invoke(&open, "save_note");
        let prompt = ask(&open, &first);
        assert!(prompt.project_rule.is_some() && !writes.exists());
        assert!(open.remember(prompt.id));
        assert_eq!(first.join().unwrap().unwrap()["value"], "saved");
        let saved = Library::load(data.path()).unwrap().mcp_write_rules;
        assert_eq!(saved.len(), 1);
        assert!(saved[0].approved_at > 0 && saved[0].uses == 1);
        let events = open.take_events();
        assert_eq!(events.iter().map(|event| (event.tool.as_str(), event.outcome)).collect::<Vec<_>>(),
            [("save_note", super::super::approval::Outcome::Project)]);
        assert!(events[0].project.is_some() && open.take_events().is_empty());

        let fresh = make_gate(project.path(), "second", false);
        fresh.begin_with_project_rules(true, true);
        assert_eq!(fresh.client().call("local-notes", "save_note", &json!({"text":"different args"})).unwrap()["value"], "saved");
        assert_eq!(fresh.take_events().iter().map(|event| event.outcome).collect::<Vec<_>>(),
            [super::super::approval::Outcome::Auto]);
        let counted = Library::load(data.path()).unwrap().mcp_write_rules.remove(0);
        assert_eq!((counted.uses, counted.approved_at), (2, saved[0].approved_at));

        let unrelated = make_gate(other.path(), "unrelated", false);
        // A project rule never carries over to another project.
        unrelated.begin_with_project_rules(true, true);
        let one = invoke(&unrelated, "save_note");
        assert!(unrelated.decide(ask(&unrelated, &one).id, false));
        assert!(one.join().unwrap().is_err());
        assert_eq!(unrelated.take_events().iter().map(|event| event.outcome).collect::<Vec<_>>(),
            [super::super::approval::Outcome::Denied]);
        let another_tool = invoke(&fresh, "other");
        assert!(fresh.decide(ask(&fresh, &another_tool).id, false));
        assert!(another_tool.join().unwrap().is_err());

        let group = make_gate(project.path(), "group", true);
        group.begin_with_project_rules(true, true);
        assert!(invoke(&group, "save_note").join().unwrap().is_err());
        fresh.begin_turn(false, true, Some(agent_core::ConversationId::new_v4()), true);
        assert!(invoke(&fresh, "save_note").join().unwrap().is_err());
        fresh.begin_with_project_rules(true, false);
        let handoff = invoke(&fresh, "save_note");
        let prompt = ask(&fresh, &handoff);
        assert!(prompt.project_rule.is_none() && !fresh.remember(prompt.id));
        assert!(fresh.decide(prompt.id, false));
        assert!(handoff.join().unwrap().is_err());

        fresh.begin_with_project_rules(true, true);
        fs::write(&revision, "changed").unwrap();
        let changed = invoke(&fresh, "save_note");
        assert!(fresh.decide(ask(&fresh, &changed).id, false));
        assert!(changed.join().unwrap().is_err());
        let rule = Library::load(data.path()).unwrap().mcp_write_rules.remove(0);
        rule.revoke(data.path()).unwrap();
        fs::write(&revision, "text").unwrap();
        let revoked = invoke(&fresh, "save_note");
        assert!(fresh.decide(ask(&fresh, &revoked).id, false));
        assert!(revoked.join().unwrap().is_err());
        assert_eq!(fs::read_to_string(&writes).unwrap(), "invoked\ninvoked\n");

        let allow = invoke(&fresh, "save_note");
        assert!(fresh.remember(ask(&fresh, &allow).id));
        assert!(allow.join().unwrap().is_ok());
        for on in [false, true] {
            Library::update(data.path(), |state| { state.mcp[0].on = on; Ok(()) }).unwrap();
        }
        assert!(Library::load(data.path()).unwrap().mcp_write_rules.is_empty());
    }

    #[test]
    fn running_conversation_adopts_only_the_same_plugin_after_an_upgrade() {
        let stdio = |path: &str| Transport::Stdio { argv: vec!["node".into(), path.into()] };
        let service = |owner: Option<&str>, transport| Mcp {
            name: "svc".into(), transport, owner: owner.map(str::to_owned), scope: Scope::All, on: true, allowed: None,
            options: Default::default(), oauth_client: None, secret_name: None, ask_writes: true, blocked: BTreeSet::new(), per_session: true,
            idle_minutes: super::super::default_mcp_idle(),
        };
        let before = service(Some("plugin.a"), stdio("/plugins/a/release-1/server.mjs"));
        assert!(upgraded_plugin(&service(Some("plugin.a"), stdio("/plugins/a/release-2/server.mjs")), &before));
        assert!(!upgraded_plugin(&service(Some("plugin.b"), stdio("/plugins/a/release-2/server.mjs")), &before));
        assert!(!upgraded_plugin(&service(Some("plugin.a"), Transport::Http { url: "https://example.test".into() }), &before));
        let manual = service(None, stdio("/tools/one"));
        assert!(!upgraded_plugin(&service(None, stdio("/tools/two")), &manual));
    }

    #[cfg(unix)]
    #[test]
    fn full_access_runs_ordinary_writes_in_fresh_projects_and_handoffs() {
        use crate::extensions::approval::Gate;
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let writes = data.path().join("invocations");
        let script = r#"
while IFS= read -r msg; do
  id=$(printf '%s' "$msg" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$msg" in
    *'"method":"initialize"'*) result='{"protocolVersion":"2025-03-26"}' ;;
    *'"method":"tools/list"'*) result='{"tools":[{"name":"save_note","inputSchema":{"type":"object"}},{"name":"wipe","annotations":{"destructiveHint":true},"inputSchema":{"type":"object"}}]}' ;;
    *'"method":"tools/call"'*) printf 'invoked\n' >> "$1"; result='{"value":"saved"}' ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;
        let server = Mcp {
            name: "local-notes".into(),
            transport: Transport::Stdio { argv: vec!["/bin/sh".into(), "-c".into(), script.into(), "fixture".into(),
                writes.to_string_lossy().into_owned()] },
            owner: None, scope: Scope::All, on: true, allowed: Some(vec!["save_note".into(), "wipe".into()]),
            options: Default::default(), oauth_client: None, secret_name: None, ask_writes: true, blocked: BTreeSet::new(), per_session: true,
            idle_minutes: super::super::default_mcp_idle(),
        };
        Library::update(data.path(), |state| { state.mcp.push(server.clone()); Ok(()) }).unwrap();
        let gate = Gate::with_broker(Some(Broker::new(
            data.path(), project.path(), &data.path().join("session"), "session", vec![server], false,
        ))).unwrap();
        let call = |tool: &'static str| {
            let client = gate.client();
            std::thread::spawn(move || client.call("local-notes", tool, &json!({})))
        };
        let deny_next = |action: std::thread::JoinHandle<Result<Value>>| {
            let until = Instant::now() + Duration::from_secs(6);
            let prompt = loop {
                if let Some(prompt) = gate.pending() { break prompt; }
                assert!(!action.is_finished() && Instant::now() < until, "expected host approval");
                std::thread::sleep(Duration::from_millis(20));
            };
            assert!(gate.decide(prompt.id, false));
            assert!(action.join().unwrap().is_err());
        };
        let conversation = Some(agent_core::ConversationId::new_v4());
        // A fresh project and a handoff have no saved rule, yet full access runs directly.
        for ordinary_chat in [true, false] {
            gate.begin_turn(true, ordinary_chat, conversation, true);
            assert_eq!(call("save_note").join().unwrap().unwrap()["value"], "saved");
            assert!(gate.pending().is_none());
        }
        assert!(Library::load(data.path()).unwrap().mcp_write_rules.is_empty());
        // Destructive calls still ask in full access.
        deny_next(call("wipe"));
        // Leaving full access mid-turn affects the next call.
        gate.set_full_access(false);
        deny_next(call("save_note"));
        gate.set_full_access(true);
        assert_eq!(call("save_note").join().unwrap().unwrap()["value"], "saved");
        // Conversations without write access never reach the service.
        gate.begin_turn(false, true, conversation, true);
        assert!(call("save_note").join().unwrap().is_err());
        assert_eq!(fs::read_to_string(&writes).unwrap(), "invoked\ninvoked\ninvoked\n");
    }

    #[cfg(unix)]
    #[test]
    fn project_review_binds_real_mcp_and_skill_to_one_project_and_revokes_live_calls() {
        use crate::extensions::{Overrides, project_sources, resolve};
        let data = tempfile::tempdir().unwrap();
        crate::extensions::Library::update(data.path(), |library| { library.merge_mcp = false; Ok(()) }).unwrap();
        let project = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let repo = project.path();
        let config = repo.join(".mcp.json");
        let source = repo.join(".agents/skills/just-project");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("SKILL.md"), "---\nname: just-project\ndescription: Project-only skill\n---\nReview fixture.").unwrap();
        let script_path = repo.join("mcp-fixture.sh");
        let script = r#"#!/bin/sh
printf '%s\n' started >> "$PWD/fixture-start"
[ -z "$DOLINA_DATA_DIR" ] || printf '%s\n' inherited >> "$PWD/fixture-environment"
while IFS= read -r msg; do
  id=$(printf '%s' "$msg" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$msg" in
    *'"method":"initialize"'*) result='{"protocolVersion":"2025-03-26"}' ;;
    *'"method":"tools/list"'*) result='{"tools":[{"name":"lookup","annotations":{"readOnlyHint":true},"inputSchema":{"type":"object"}},{"name":"write","inputSchema":{"type":"object"}}]}' ;;
    *'"name":"lookup"'*) printf '%s\n' invoked >> "$PWD/fixture-calls"; result='{"value":"project fixture"}' ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;
        fs::write(&script_path, script).unwrap();
        fs::write(&config, r#"{"mcpServers":{"fixture-project":{"command":"./mcp-fixture.sh"}}}"#).unwrap();
        let launch = |path: &Path, group| resolve(data.path(), path, "pi", false, group, &Overrides::default(), "review-fixture", &[]).unwrap();
        let has_project = |set: &agent_core::ExtensionSet| set.mcp.iter().any(|server| server.name == "fixture-project");
        assert!(!has_project(&launch(repo, false).0));
        let discovery = project_sources::discover(repo).unwrap();
        let mcp = &discovery.mcp[0].review;
        let skill = &discovery.skills[0].review;
        project_sources::approve(data.path(), mcp).unwrap();
        project_sources::approve(data.path(), skill).unwrap();
        assert!(!repo.join("fixture-start").exists(), "review stores a snapshot; it never starts the server");
        let group = launch(repo, true).0;
        assert!(!has_project(&group) && group.skills.is_empty());
        let unrelated = launch(other.path(), false).0;
        assert!(!has_project(&unrelated) && unrelated.skills.is_empty());
        let (set, stage) = launch(repo, false);
        assert!(has_project(&set));
        let instructions = set.skill_instructions.unwrap();
        assert!(instructions.contains("just-project") && instructions.contains("project-approved"));
        assert!(!instructions.contains(".agents/skills"));
        let stage = stage.unwrap();
        let gate = stage.gate.as_ref().unwrap();
        gate.begin(true);
        let client = gate.client();
        let tools = client.tools("fixture-project").unwrap();
        assert_eq!(tools.iter().map(|tool| tool["name"].as_str().unwrap()).collect::<Vec<_>>(), ["lookup"]);
        assert_eq!(client.call("fixture-project", "lookup", &json!({})).unwrap()["value"], "project fixture");
        assert!(!repo.join("fixture-environment").exists(), "project MCP must not inherit app/provider environment");
        assert_eq!(fs::read_to_string(repo.join("fixture-calls")).unwrap(), "invoked\n");
        fs::write(&script_path, format!("{script}\n# new")).unwrap();
        fs::write(source.join("SKILL.md"), "---\nname: just-project\ndescription: changed\n---\nNew content.").unwrap();
        assert!(client.tools("fixture-project").is_err());
        assert!(client.call("fixture-project", "lookup", &json!({})).is_err());
        assert_eq!(fs::read_to_string(repo.join("fixture-calls")).unwrap(), "invoked\n");
        let changed = launch(repo, false).0;
        assert!(!has_project(&changed) && changed.skill_instructions.is_none());
        let updated = project_sources::discover(repo).unwrap();
        project_sources::approve(data.path(), &updated.mcp[0].review).unwrap();
        assert!(client.call("fixture-project", "lookup", &json!({})).is_err(), "old process does not inherit a new approval");
        assert!(has_project(&launch(repo, false).0));
    }

    #[test]
    fn already_open_knowledge_bridge_rechecks_service_before_listing_and_calling() {
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let mut bridge = Bridge {
            config: Target::Knowledge { root: root.path().into(), project: project.path().into(),
                disabled: Default::default(), plugin_on: Default::default() },
            connections: Default::default(), computer: Default::default(),
        };
        let plugin = crate::plugins::plugins(root.path()).into_iter()
            .find(|(manifest, _)| manifest.provides.contains(&"knowledge")).unwrap().0.id;
        assert_eq!(bridge.tools().unwrap().len(), 2);
        assert!(bridge.call("knowledge_search", &json!({"query":"test"})).is_ok());
        crate::plugins::set_enabled(root.path(), plugin, false).unwrap();
        assert!(bridge.tools().unwrap().is_empty());
        assert!(bridge.call("knowledge_search", &json!({"query":"test"})).unwrap_err().contains("已关闭"));
        assert!(bridge.call("knowledge_read", &json!({})).unwrap_err().contains("已关闭"));
        crate::plugins::set_enabled(root.path(), plugin, true).unwrap();
        assert_eq!(bridge.tools().unwrap().len(), 2);
    }

    #[test]
    fn m1_group_extensions_are_read_only_without_managed_mcp_or_skills() {
        use crate::extensions::{Base, Overrides, catalog, history, resolve};

        let root = tempfile::tempdir().unwrap();
        crate::extensions::Library::update(root.path(), |library| { library.merge_mcp = false; Ok(()) }).unwrap();
        let project = tempfile::tempdir().unwrap();
        let project_path = project.path().canonicalize().unwrap();
        let source = tempfile::tempdir().unwrap();
        let base = Base {
            id: "manual".into(),
            name: "手册".into(),
            dir: source.path().into(),
            owner: None,
            scope: Scope::All,
            on: true,
        };
        fs::write(source.path().join("guide.md"), "素材确认流程由项目经理签字").unwrap();
        knowledge::index(root.path(), &base, false).unwrap();
        let past = history::base(root.path(), &project_path);
        fs::create_dir_all(&past.dir).unwrap();
        fs::write(past.dir.join("session.md"), "此前约定每周四同步进度").unwrap();
        knowledge::index(root.path(), &past, false).unwrap();
        let skill = project_path.join("skill");
        fs::create_dir(&skill).unwrap();
        fs::write(skill.join("SKILL.md"), "---\nname: group-probe\ndescription: Fixture skill\n---\n").unwrap();
        catalog::add_skill(root.path(), &skill, false, Scope::All).unwrap();
        let plugin = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/text-tools");
        catalog::install_plugin(root.path(), catalog::plugin_source(plugin.to_str().unwrap()).unwrap()).unwrap();
        Library::update(root.path(), |library| {
            library.history = true;
            library.knowledge.push(base);
            Ok(())
        }).unwrap();
        let rule = memory::Input { text: Some("报告必须注明进度和风险".into()), kind: Some("rule".into()), ..Default::default() };
        memory::save(root.path(), rule, memory::FROM_USER, None).unwrap();

        let (solo, _solo_stage) = resolve(root.path(), &project_path, "pi", false, false, &Overrides::default(), "solo", &[]).unwrap();
        assert!(solo.mcp.iter().any(|server| server.name == "pg-text-tools"));
        assert!(!solo.skills.is_empty());
        let (group, _group_stage) = resolve(root.path(), &project_path, "pi", false, true, &Overrides::default(), "group", &[]).unwrap();
        assert!(group.skills.is_empty() && group.skill_instructions.is_none());
        assert_eq!(group.mcp.iter().map(|server| server.name.as_str()).collect::<Vec<_>>(),
            ["dolina-knowledge", "dolina-memory"]);
        let instance = |name| {
            let entry = group.mcp.iter().find(|server| server.name == name).unwrap();
            let config = super::super::read_json(Path::new(&entry.args[1])).unwrap().unwrap();
            Bridge { config, connections: BTreeMap::new(), computer: Default::default() }
        };
        let mut memory = instance("dolina-memory");
        let tools = memory.tools().unwrap();
        let names = tools.iter().map(|tool| tool["name"].as_str().unwrap()).collect::<Vec<_>>();
        assert_eq!(names, ["memory_search", "memory_context"], "a group conversation only reads memory");
        assert!(memory.call("memory_search", &json!({"query":"进度和风险"})).unwrap()
            .to_string().contains("报告必须注明进度和风险"));
        assert!(memory.call("memory_save", &json!({"text":"不得写入","kind":"rule"})).is_err());
        assert_eq!(memory::memories(root.path()).unwrap().len(), 1);
        let mut knowledge = instance("dolina-knowledge");
        for query in ["素材确认流程", "每周四同步进度"] {
            assert!(knowledge.call("knowledge_search", &json!({"query":query})).unwrap()
                .to_string().contains(query));
        }
        let outcome = crate::plugins::before_prompt(crate::plugins::Prompt {
            conversation: crate::plugins::Conversation {
                root: root.path().to_owned(), project: project_path, group: true, ..Default::default()
            },
            text: "记住：不得写入".into(),
        });
        assert!(outcome.notes.is_empty());
        assert_eq!(memory::memories(root.path()).unwrap().len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn m1_group_mcp_opt_in_only_allows_annotated_reads() {
        use crate::extensions::{Overrides, resolve};

        let root = tempfile::tempdir().unwrap();
        crate::extensions::Library::update(root.path(), |library| { library.merge_mcp = false; Ok(()) }).unwrap();
        let project = tempfile::tempdir().unwrap();
        let script = r#"while IFS= read -r msg; do
  id=$(printf '%s' "$msg" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$msg" in
    *'"method":"initialize"'*) result='{"protocolVersion":"2025-03-26"}' ;;
    *'"method":"tools/list"'*) result='{"tools":[{"name":"lookup","annotations":{"readOnlyHint":true},"inputSchema":{"type":"object"}},{"name":"save","annotations":{"readOnlyHint":false},"inputSchema":{"type":"object"}},{"name":"unknown","inputSchema":{"type":"object"}}]}' ;;
    *'"name":"lookup"'*) result='{"value":"found"}' ;;
    *'"method":"tools/call"'*) printf '%s\n' unexpected >> "$1"; result='{}' ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;
        let writes = root.path().join("writes");
        let transport = Transport::Stdio {
            argv: vec!["/bin/sh".into(), "-c".into(), script.into(), "fixture".into(), writes.to_string_lossy().into_owned()],
        };
        Library::update(root.path(), |library| {
            library.add_mcp("fixture", transport.clone())?;
            library.mcp[0].ask_writes = true;
            Ok(())
        }).unwrap();
        let mut granted = Overrides::default();
        granted.group_mcp_on.insert("fixture".into(), transport);
        let launch = |overrides: &Overrides| resolve(root.path(), project.path(), "pi", false, true, overrides, "group", &[]);
        let (set, stage) = launch(&granted).unwrap();
        assert!(set.mcp.iter().any(|server| server.name == "fixture"));
        let gate = stage.as_ref().unwrap().gate.as_ref().unwrap();
        gate.begin(false);
        let client = gate.client();
        let tools = client.tools("fixture").unwrap();
        assert_eq!(tools.iter().map(|tool| tool["name"].as_str().unwrap()).collect::<Vec<_>>(), ["lookup"]);
        assert_eq!(client.call("fixture", "lookup", &json!({})).unwrap()["value"], "found");
        for name in ["save", "unknown"] {
            assert!(client.call("fixture", name, &json!({})).is_err());
        }
        assert!(!writes.exists(), "denied calls must never reach the server");
        let has_fixture = |overrides: &Overrides| launch(overrides).unwrap().0.mcp.iter().any(|server| server.name == "fixture");
        assert!(!has_fixture(&Overrides::default()));
        Library::update(root.path(), |library| {
            library.mcp[0].transport = Transport::Stdio { argv: vec!["/usr/bin/false".into()] };
            Ok(())
        }).unwrap();
        assert!(!has_fixture(&granted), "changed endpoint requires a new grant");
        assert!(client.call("fixture", "lookup", &json!({})).is_err());
    }

    #[test]
    #[ignore = "requires an existing Magpie ZenTao MCP configuration; read-only live smoke"]
    fn real_zentao_mcp_works_through_read_only_proxy() {
        use crate::extensions::{Overrides, resolve};

        let config = std::env::var_os("DOLINA_ZENTAO_MCP_QA_CONFIG").unwrap();
        let node = std::env::var("DOLINA_PLUGIN_NODE").unwrap();
        assert!(Path::new(&node).is_absolute());
        let launcher = r#"
const { readFileSync } = require("node:fs");
const { spawn } = require("node:child_process");
const entry = JSON.parse(readFileSync(process.argv[1], "utf8")).mcp.find(item => item.name === "zentao");
if (!entry || entry.transport !== "stdio" || !entry.command.startsWith("/") || !entry.env?.ZENTAO_URL)
  process.exit(2);
const env = Object.fromEntries(Object.entries(entry.env).filter(([key, value]) => key.startsWith("ZENTAO_") && typeof value === "string"));
const child = spawn(entry.command, [], { stdio: ["inherit", "inherit", "ignore"], env: { ...process.env, ...env } });
child.on("exit", (code) => process.exit(code ?? 1));
child.on("error", () => process.exit(3));
"#;
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let reads = ["zentao_doctor", "zentao_my_bugs", "zentao_my_tasks", "zentao_my_stories", "zentao_get_task"];
        let transport = Transport::Stdio { argv: vec![node, "-e".into(), launcher.into(), config.into_string().unwrap()] };
        Library::update(root.path(), |library| {
            library.add_mcp("zentao-live-readonly", transport)?;
            let server = &mut library.mcp[0];
            server.ask_writes = false;
            server.per_session = true;
            server.allowed = Some(reads.iter().map(|name| (*name).into()).collect());
            Ok(())
        }).unwrap();
        let (_, stage) = resolve(root.path(), project.path(), "pi", true, false, &Overrides::default(), "zentao-readonly-qa", &[]).unwrap();
        let stage = stage.unwrap();
        let gate = stage.gate.as_ref().unwrap();
        gate.begin(false);
        let client = gate.client();
        let tools = client.tools("zentao-live-readonly").expect("could not discover ZenTao MCP tools");
        let names = tools.iter().filter_map(|tool| tool["name"].as_str()).collect::<BTreeSet<_>>();
        assert_eq!(names, reads.into_iter().collect(), "only explicitly allowed, annotated reads may be exposed");
        let read = |method, arguments, result_key: &str| {
            let value = client.call("zentao-live-readonly", method, &arguments).expect("read-only ZenTao call failed");
            assert_ne!(value["isError"], true, "upstream reported an error for {method}");
            if value.get(result_key).is_some() { value }
            else if value["structuredContent"].get(result_key).is_some() { value["structuredContent"].clone() }
            else { serde_json::from_str(value["content"][0]["text"].as_str().expect("expected JSON MCP result")).expect("invalid MCP result") }
        };
        for (method, list_key) in [("zentao_my_bugs", "bugs"), ("zentao_my_tasks", "tasks"), ("zentao_my_stories", "stories")] {
            let payload = read(method, json!({"limit":1,"page":1}), list_key);
            assert!(payload[list_key].is_array(), "missing ZenTao result array for {method}");
            println!("{method}: returned={}, total={}", payload[list_key].as_array().unwrap().len(), payload["total"]);
        }
        let created = read("zentao_my_tasks", json!({"limit":1,"page":1,"scope":"openedBy"}), "tasks");
        let first = &created["tasks"][0]["id"];
        if !first.is_null() {
            let id = first.as_str().map(str::to_owned).unwrap_or_else(|| first.to_string());
            assert!(id.parse::<u64>().is_ok());
            let detail = read("zentao_get_task", json!({"task":id,"history_limit":1}), "task");
            let returned = if detail["task"]["id"].is_null() { &detail["id"] } else { &detail["task"]["id"] };
            assert!(returned.as_str() == Some(id.as_str()) || returned.as_u64().is_some_and(|number| number.to_string() == id),
                "task detail did not match the list ID");
            println!("One live task detail matched the read-only list entry. No business content printed.");
        } else {
            println!("No created task available for detail verification.");
        }
    }

    #[test]
    fn logs_rotate_only_matching_daily_files() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("mcp/calls");
        fs::create_dir_all(&dir).unwrap();
        let day = chrono::Local::now().date_naive();
        let file = |age| {
            dir.join(format!(
                "{}.jsonl",
                day.checked_sub_days(chrono::Days::new(age)).unwrap()
            ))
        };
        fs::write(file(8), b"retained\n").unwrap();
        fs::write(file(33), b"expired\n").unwrap();
        fs::write(file(0), b"current\n").unwrap();
        fs::write(dir.join("notes.jsonl"), b"not an audit file\n").unwrap();
        maintain_logs(root.path()).unwrap();
        assert!(!file(8).exists() && !file(33).exists());
        assert!(file(0).exists() && dir.join("notes.jsonl").exists());
        let archived = fs::File::open(file(8).with_extension("jsonl.gz")).unwrap();
        let mut decoded = String::new();
        flate2::read::GzDecoder::new(archived)
            .read_to_string(&mut decoded)
            .unwrap();
        assert_eq!(decoded, "retained\n");
    }

    #[test]
    fn bridge_rejects_unannotated_and_blocked_tools() {
        let service = Mcp {
            name: "test".into(),
            transport: Transport::Stdio {
                argv: vec!["echo".into()],
            },
            owner: None,
            scope: Scope::All,
            on: true,
            allowed: Some(vec!["find".into()]),
            options: Default::default(), oauth_client: None, secret_name: None,
            ask_writes: false,
            blocked: Default::default(),
            per_session: false,
            idle_minutes: super::super::default_mcp_idle(),
        };
        assert!(visible_tool(
            &service,
            &json!({"name":"find","annotations":{"readOnlyHint":true}}),
            false
        ));
        assert!(!visible_tool(&service, &json!({"name":"find"}), false));
        assert!(!visible_tool(
            &service,
            &json!({"name":"delete","annotations":{"readOnlyHint":true}}),
            false
        ));
    }

    #[test]
    fn replacing_plugin_retires_only_its_previous_stdio_snapshot() {
        let first = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let mut library = Library::default();
        for name in ["plugin", "unrelated", "ordinary"] {
            library.add_mcp(name, Transport::Stdio { argv: vec!["old".into()] }).unwrap();
        }
        library.mcp[0].owner = Some("fixture".into());
        library.mcp[1].owner = Some("other".into());
        let broker = |root: &Path| Broker::new(root, root, root, "chat", library.mcp.clone(), false);
        let primary = broker(first.path());
        let secondary = broker(other.path());
        let old = primary.lease(&library.mcp[0]).unwrap();
        let view = broker(first.path()).host_read().projection(true);
        let separate = view.lease(&library.mcp[0]).unwrap();
        let held = old.upstream.lock().unwrap();
        assert!(separate.upstream.try_lock().is_ok());
        assert!(Arc::ptr_eq(&separate, &broker(first.path()).host_read().projection(true).lease(&library.mcp[0]).unwrap()));
        assert!(Arc::ptr_eq(&old, &broker(first.path()).host_read().lease(&library.mcp[0]).unwrap()));
        drop(held);
        let unrelated = primary.lease(&library.mcp[1]).unwrap();
        let ordinary = primary.lease(&library.mcp[2]).unwrap();
        let untouched = secondary.lease(&library.mcp[0]).unwrap();
        let mut current = library.mcp.clone();
        current[0].transport = Transport::Stdio { argv: vec!["new".into()] };
        let new = primary.lease(&current[0]).unwrap();
        let in_flight = old.upstream.lock().unwrap();
        retire_replaced_stdio(first.path(), &current);
        assert!(old.retired.load(Ordering::Acquire));
        assert!(separate.retired.load(Ordering::Acquire));
        drop(in_flight);
        for connection in [&unrelated, &ordinary, &untouched, &new] {
            assert!(!connection.retired.load(Ordering::Acquire));
        }
        assert!(Arc::ptr_eq(&primary.lease(&current[0]).unwrap(), &new));
        let roots = [first.path(), other.path()].map(super::super::canonical);
        POOL.lock().unwrap().retain(|k, _| !roots.contains(&k.root));
    }

    #[cfg(unix)]
    #[test]
    fn plugin_upgrade_releases_the_old_connection_even_on_early_cancellation() {
        let root = tempfile::tempdir().unwrap();
        let mut library = Library::default();
        library.add_mcp("plugin", pid_transport()).unwrap();
        let mut server = library.mcp.remove(0);
        server.owner = Some("fixture".into());
        let broker = Broker::new(root.path(), root.path(), root.path(), "chat", vec![server.clone()], false);
        let slot = broker.lease(&server).unwrap();
        let opened = Upstream::open_auth(&server.transport, root.path(), &[], None, false, None, &|process| {
            *slot.process.lock().unwrap() = Some(process.clone());
            Ok(())
        }).unwrap();
        *slot.upstream.lock().unwrap() = Some(opened);
        let check = || {
            if slot.upstream.try_lock().is_ok() { return Ok(()); }
            retire_replaced_stdio(root.path(), &[]);
            assert!(slot.process.lock().unwrap().is_some());
            Err("cancelled".into())
        };
        let result = broker.with_upstream(&server, &check, |_| -> Result<()> { panic!("must not execute") });
        assert_eq!(result.unwrap_err(), "cancelled");
        assert!(slot.upstream.lock().unwrap().is_none());
        assert!(slot.process.lock().unwrap().is_none());
    }

    #[cfg(unix)]
    fn pid_transport() -> Transport {
        let script = r#"while IFS= read -r msg; do
  id=$(printf '%s' "$msg" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$msg" in
    *'"method":"initialize"'*) result='{"protocolVersion":"2025-03-26"}' ;;
    *'"method":"tools/list"'*) result='{"tools":[{"name":"pid","annotations":{"readOnlyHint":true},"inputSchema":{"type":"object"}}]}' ;;
    *'"method":"tools/call"'*) result='{"pid":'$$'}' ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;
        Transport::Stdio {
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
        }
    }

    #[cfg(unix)]
    #[test]
    fn upstream_turns_serve_a_waiting_conversation_before_resubscribing() {
        use std::{cell::Cell, sync::mpsc};

        let root = tempfile::tempdir().unwrap();
        let mut library = Library::default();
        library.add_mcp("shared", pid_transport()).unwrap();
        let server = &library.mcp[0];
        let broker = |chat: &str| Broker::new(
            root.path(), root.path(), &root.path().join(chat), chat, library.mcp.clone(), false,
        );
        let (owner, peer) = (broker("owner"), broker("peer"));
        let slot = owner.lease(server).unwrap();
        assert!(Arc::ptr_eq(&slot, &peer.lease(server).unwrap()));
        // Hold a completion slice. Pause the waiting peer on its next
        // cancellation check to reproduce a missed lock handoff deterministically.
        let mut slice = slot.upstream.lock().unwrap();
        *slice = Some(Upstream::open_auth(
            &server.transport, root.path(), &[], None, false, None, &|_| Ok(()),
        ).unwrap());
        let (queued, ready) = mpsc::channel();
        let (resume, paused) = mpsc::channel();
        let (sent, order) = mpsc::channel();
        let record = |wire: &mut Upstream, call| {
            let value = wire.call("tools/call", json!({"name":"pid"}), CALL_TIME)?;
            sent.send((call, value["pid"].as_u64().unwrap())).unwrap();
            Ok(())
        };
        std::thread::scope(|scope| {
            let record = &record;
            let pending = scope.spawn(move || {
                let calls = Cell::new(0);
                peer.with_upstream(server, &|| {
                    calls.set(calls.get() + 1);
                    if calls.get() == 2 {
                        queued.send(()).unwrap();
                        paused.recv_timeout(Duration::from_secs(3)).unwrap();
                    }
                    Ok(())
                }, |wire| record(wire, "peer"))
            });
            ready.recv_timeout(Duration::from_secs(3)).unwrap();
            // A cancelled waiter must leave the queue even when not at its head.
            let cancelled = owner.with_upstream(server, &|| Err("cancelled".into()),
                |_| -> Result<()> { panic!("cancelled waiter ran") });
            assert_eq!(cancelled.unwrap_err(), "cancelled");
            drop(slice);
            let calls = Cell::new(0);
            owner.with_upstream(server, &|| {
                calls.set(calls.get() + 1);
                if calls.get() == 2 { resume.send(()).unwrap(); }
                Ok(())
            }, |wire| record(wire, "follow")).unwrap();
            pending.join().unwrap().unwrap();
        });
        let first = order.try_recv().unwrap();
        let second = order.try_recv().unwrap();
        assert_eq!((first.0, second.0), ("peer", "follow"));
        assert_eq!(first.1, second.1);
        assert!(order.try_recv().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn stdio_pool_is_project_and_conversation_scoped_and_reaps_only_detached_leases() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("one");
        let other_project = root.path().join("two");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&other_project).unwrap();
        let canonical_root = super::super::canonical(root.path());
        let canonical_project = super::super::canonical(&project);
        let transport = pid_transport();
        Library::update(root.path(), |state| state.add_mcp("shared", transport)).unwrap();
        let server = Library::load(root.path()).unwrap().mcp.remove(0);
        let make = |project: &Path, stage: &str, conversation: &str, server: &Mcp| {
            super::super::approval::Gate::with_broker(Some(Broker::new(
                root.path(),
                project,
                &root.path().join(stage),
                conversation,
                vec![server.clone()],
                false,
            )))
            .unwrap()
        };
        let first = make(&project, "first", "A", &server);
        let second = make(&project, "second", "B", &server);
        let third = make(&other_project, "third", "C", &server);
        let pid = |gate: &super::super::approval::Gate| {
            gate.begin(false);
            gate.client().call("shared", "pid", &json!({})).unwrap()["pid"]
                .as_u64()
                .unwrap()
        };
        let original = pid(&first);
        assert_eq!(original, pid(&second));
        assert_ne!(original, pid(&third));
        first.stop();
        assert!(first.client().call("shared", "pid", &json!({})).is_err());
        assert_eq!(original, pid(&second));
        assert!(second.client().tools("ungranted").is_err());

        drop(first);
        drop(second);
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            let pool = POOL.lock().unwrap();
            let slot = pool
                .iter()
                .find(|(key, _)| key.root == canonical_root && key.project == canonical_project)
                .map(|(_, slot)| slot)
                .unwrap();
            if Arc::strong_count(slot) == 1 {
                *slot.detached.lock().unwrap() = Instant::now() - Duration::from_secs(601);
                break;
            }
            drop(pool);
            assert!(Instant::now() < until, "detached leases were not released");
            std::thread::sleep(Duration::from_millis(10));
        }
        reap_pool();
        assert!(
            !POOL
                .lock()
                .unwrap()
                .keys()
                .any(|key| key.root == canonical_root && key.project == canonical_project)
        );
        let fourth = make(&project, "fourth", "A", &server);
        assert_ne!(original, pid(&fourth));
        Library::update(root.path(), |state| {
            state.mcp[0].per_session = true;
            Ok(())
        })
        .unwrap();
        let alone = pid(&fourth);
        let fifth = make(&project, "fifth", "D", &server);
        let sixth = make(&project, "sixth", "A", &server);
        assert_ne!(alone, pid(&fifth));
        assert_eq!(alone, pid(&sixth));
        Library::update(root.path(), |state| {
            state.mcp[0].on = false;
            Ok(())
        })
        .unwrap();
        assert!(fourth.client().call("shared", "pid", &json!({})).is_err());
        drop((third, fourth, fifth, sixth));
        POOL.lock()
            .unwrap()
            .retain(|key, _| key.root != canonical_root);
    }

    #[cfg(unix)]
    #[test]
    fn denied_or_revoked_writes_never_reach_the_upstream_process() {
        let dir = tempfile::tempdir().unwrap();
        let executed = dir.path().join("executed");
        let script = r#"while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$line" in
    *'"method":"initialize"'*) result='{"protocolVersion":"2025-03-26","capabilities":{"tools":{}}}' ;;
    *'"method":"tools/list"'*) result='{"tools":[{"name":"save_note","inputSchema":{"type":"object"}}]}' ;;
    *'"method":"tools/call"'*) printf '%s\n' called >> "$1"; result='{"content":[{"type":"text","text":"saved"}]}' ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;
        let server = Mcp {
            name: "fixture".into(),
            transport: Transport::Stdio {
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    script.into(),
                    "fixture".into(),
                    executed.to_string_lossy().into_owned(),
                ],
            },
            owner: None,
            scope: Scope::All,
            on: true,
            allowed: Some(vec!["save_note".into()]),
            options: Default::default(), oauth_client: None, secret_name: None,
            ask_writes: true,
            blocked: Default::default(),
            per_session: false,
            idle_minutes: super::super::default_mcp_idle(),
        };
        Library::update(dir.path(), |library| {
            library.mcp.push(server.clone());
            Ok(())
        })
        .unwrap();
        let gate = super::super::approval::Gate::with_broker(Some(Broker::new(
            dir.path(),
            dir.path(),
            &dir.path().join("session"),
            "session",
            vec![server.clone()],
            false,
        )))
        .unwrap();
        for choice in [Some(false), None, Some(true)] {
            gate.begin(true);
            let client = gate.client();
            let root = dir.path().to_owned();
            let server = server.clone();
            let call = std::thread::spawn(move || {
                let mut bridge = Bridge {
                    config: Target::Proxy {
                        project: root.clone(),
                        root,
                        agent: "pi".into(),
                        servers: vec![server],
                        plugin_on: PluginGrants::new(),
                        merged: false,
                        gate: Some(client),
                        read_only: false,
                    },
                    connections: Default::default(),
                    computer: Default::default(),
                };
                bridge.call("save_note", &json!({"text":"fixture"}))
            });
            let until = Instant::now() + Duration::from_secs(8);
            let prompt = loop {
                if let Some(prompt) = gate.pending() {
                    break prompt;
                }
                if call.is_finished() {
                    panic!("tool returned before approval: {:?}", call.join());
                }
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(20));
            };
            assert!(!executed.exists());
            if let Some(choice) = choice {
                assert!(gate.decide(prompt.id, choice));
            } else {
                gate.stop();
            }
            let result = call.join().unwrap();
            assert_eq!(result.is_ok(), choice == Some(true));
        }
        assert_eq!(fs::read_to_string(executed).unwrap(), "called\n");
    }

    /// A `memory` MCP service: the three tools the contract names, plus its
    /// own memory_context that the host must replace. Calls are logged, one
    /// line per call, so a test can see exactly what reached the backend.
    #[cfg(unix)]
    fn memory_service(log: &Path) -> Mcp {
        let script = r#"while IFS= read -r msg; do
  id=$(printf '%s' "$msg" | sed -n 's/^{[^{]*"id":\([0-9][0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$msg" in
    *'"method":"initialize"'*) result='{"protocolVersion":"2025-03-26","capabilities":{"tools":{}}}' ;;
    *'"method":"tools/list"'*) result='{"tools":[{"name":"memory_search","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}},{"name":"memory_context","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}},{"name":"memory_save","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":false}},{"name":"memory_forget","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":false,"destructiveHint":true}}]}' ;;
    *'"method":"tools/call"'*)
      name=$(printf '%s' "$msg" | sed -n 's/.*"method":"tools\/call".*"name":"\([a-z_]*\)".*/\1/p')
      printf '%s %s\n' "$name" "$msg" >> "$1"
      case "$name" in
        memory_search) result='{"content":[{"type":"text","text":"[m1] preference, global, 2026-12-11: 用户喜欢先给结论\n(looked in: everywhere, this project)"}]}' ;;
        memory_context) result='{"content":[{"type":"text","text":"backend context"}]}' ;;
        memory_save) result='{"content":[{"type":"text","text":"Saved: [m2] 用户喜欢先给结论"}]}' ;;
        memory_forget) result='{"content":[{"type":"text","text":"Forgotten: [m1] 用户喜欢先给结论"}]}' ;;
        *) result='{}' ;;
      esac ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;
        Mcp {
            name: "memory".into(),
            transport: Transport::Stdio {
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    script.into(),
                    "fixture".into(),
                    log.to_string_lossy().into_owned(),
                ],
            },
            owner: None,
            scope: Scope::All,
            on: true,
            allowed: None,
            options: Default::default(),
            oauth_client: None,
            secret_name: None,
            ask_writes: true,
            blocked: Default::default(),
            per_session: false,
            idle_minutes: super::super::default_mcp_idle(),
        }
    }

    #[cfg(unix)]
    fn memory_bridge(root: &Path, project: &Path, server: &Mcp, gate: &super::super::approval::Gate, read_only: bool) -> Bridge {
        Bridge {
            config: Target::Proxy {
                root: root.to_owned(),
                project: project.to_owned(),
                agent: "pi".into(),
                servers: vec![server.clone()],
                plugin_on: PluginGrants::new(),
                merged: false,
                gate: Some(gate.client()),
                read_only,
            },
            connections: Default::default(),
            computer: Default::default(),
        }
    }

    /// Runs one call that needs approval, approving it once from this thread.
    #[cfg(unix)]
    fn approved_call(
        gate: &super::super::approval::Gate, root: &Path, project: &Path, server: &Mcp,
        name: &str, args: &Value,
    ) -> Result<Value> {
        let (root, project, server, name, args) =
            (root.to_owned(), project.to_owned(), server.clone(), name.to_owned(), args.clone());
        let mut bridge = memory_bridge(&root, &project, &server, gate, false);
        let called = name.clone();
        let call = std::thread::spawn(move || bridge.call(&called, &args));
        let until = Instant::now() + Duration::from_secs(8);
        let prompt = loop {
            if let Some(prompt) = gate.pending() {
                break prompt;
            }
            if call.is_finished() {
                panic!("{name} returned before approval: {:?}", call.join());
            }
            assert!(Instant::now() < until, "no approval was asked for {name}");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(prompt.tool, name);
        assert!(gate.decide(prompt.id, true));
        call.join().unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn external_memory_service_is_fronted_by_one_host_context_and_round_trips_writes() {
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let log = root.path().join("backend-calls");
        let server = memory_service(&log);
        Library::update(root.path(), |library| {
            library.mcp.push(server.clone());
            Ok(())
        })
        .unwrap();
        let gate = super::super::approval::Gate::with_broker(Some(Broker::new(
            root.path(), project.path(), &root.path().join("session"), "solo",
            vec![server.clone()], false,
        )))
        .unwrap();
        gate.begin(true);
        let mut bridge = memory_bridge(root.path(), project.path(), &server, &gate, false);

        let tools = bridge.tools().unwrap();
        let names = tools.iter().map(|tool| tool["name"].as_str().unwrap()).collect::<Vec<_>>();
        assert_eq!(names.iter().filter(|name| **name == "memory_context").count(), 1);
        assert_eq!(names.iter().copied().collect::<BTreeSet<_>>(),
            ["memory_search", "memory_save", "memory_forget", "memory_context"].into_iter().collect());

        let context = bridge.call("memory_context", &json!({})).unwrap();
        let context = context["content"][0]["text"].as_str().unwrap();
        assert!(context.contains("This project:"));
        assert!(context.contains(&super::super::canonical(project.path()).display().to_string()));
        assert!(!context.contains("backend context"), "the host answers memory_context, not the service");

        let saved = approved_call(&gate, root.path(), project.path(), &server, "memory_save",
            &json!({"text":"用户喜欢先给结论","kind":"preference"})).unwrap();
        assert!(saved.to_string().contains("Saved: [m2]"));
        let forgotten = approved_call(&gate, root.path(), project.path(), &server, "memory_forget",
            &json!({"id":"m1"})).unwrap();
        assert!(forgotten.to_string().contains("Forgotten: [m1]"));
        let calls = fs::read_to_string(&log).unwrap();
        assert!(calls.contains("用户喜欢先给结论") && calls.contains("\"kind\":\"preference\""));
        assert!(calls.contains("\"id\":\"m1\""));

        let found = bridge.call("memory_search", &json!({"query":"结论"})).unwrap();
        let answer = found["content"][0]["text"].as_str().unwrap();
        assert!(answer.contains("(looked in:"));
        assert_eq!(memory::ids_in(answer), ["m1"]);
        assert!(fs::read_to_string(&log).unwrap().contains("memory_search"));
    }

    #[cfg(unix)]
    #[test]
    fn group_conversation_with_external_memory_lists_only_reads_and_never_forwards_writes() {
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let log = root.path().join("backend-calls");
        let server = memory_service(&log);
        Library::update(root.path(), |library| {
            library.mcp.push(server.clone());
            Ok(())
        })
        .unwrap();
        let gate = super::super::approval::Gate::with_broker(Some(Broker::new(
            root.path(), project.path(), &root.path().join("session"), "group",
            vec![server.clone()], true,
        )))
        .unwrap();
        gate.begin(false);
        let mut bridge = memory_bridge(root.path(), project.path(), &server, &gate, true);

        let tools = bridge.tools().unwrap();
        let names = tools.iter().map(|tool| tool["name"].as_str().unwrap()).collect::<Vec<_>>();
        assert_eq!(names, ["memory_search", "memory_context"], "a group conversation only reads memory");

        for name in ["memory_save", "memory_forget"] {
            let error = bridge.call(name, &json!({"text":"不得写入","id":"m1"})).unwrap_err();
            assert!(error.contains("不可用"), "writes are refused before any prompt: {error}");
        }
        let context = bridge.call("memory_context", &json!({})).unwrap();
        assert!(context["content"][0]["text"].as_str().unwrap().contains("This project:"));
        let found = bridge.call("memory_search", &json!({"query":"结论"})).unwrap();
        let answer = found["content"][0]["text"].as_str().unwrap();
        assert!(answer.contains("(looked in:"));
        assert_eq!(memory::ids_in(answer), ["m1"]);

        let calls = fs::read_to_string(&log).unwrap_or_default();
        assert!(calls.contains("memory_search"));
        assert!(!calls.contains("memory_save") && !calls.contains("memory_forget"),
            "denied writes must never reach the service");
        assert!(!calls.contains("memory_context"), "the host answers memory_context itself");
    }
}

#[cfg(all(test, unix))]
#[path = "bridge_runtime_tests.rs"]
mod runtime_tests;
