//! 主 Agent 自动调用: the `dolina-crew` MCP server lets the agent of a
//! conversation hand a scoped subtask to one of the user's agents.
//!
//! The bridge process forwards each call over a local socket to the window,
//! which runs the member and answers with its reply. Only the window knows the
//! ticket, and a call names the conversation it came from.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Role;

pub const SERVER: &str = "dolina-crew";
pub const DELEGATE: &str = "delegate_tasks";
pub const REPORTING: &str = concat!(
    "主对话会展示你的一句话汇报。需要用工具时，在首次调用工具的同一条回复中，先输出一行公开文字「进展：正在核对的具体事项」，再立即调用工具。不要只调用工具或停下等待。\n",
    "之后仅在关键发现或阶段变化时更新一次，写「进展：已查明什么，正在核实什么」。每次尽量在 40 字内，不写敏感信息或思考过程。不要把进展写入工具参数、文件或最终答复。\n"
);

/// Some engines join consecutive public updates and the final reply. Only
/// consume standalone leading updates, never lines inside the result or edits.
pub fn split_progress(text: &str) -> (Option<&str>, &str) {
    let mut rest = text.trim();
    let mut latest = None;
    while let Some(line) = rest.strip_prefix("进展：").or_else(|| rest.strip_prefix("进展:")) {
        let (update, body) = line.split_once('\n').unwrap_or((line, ""));
        if !update.trim().is_empty() {
            latest = Some(update.trim());
        }
        rest = body.trim_start();
    }
    (latest, rest)
}

pub const DELEGATION: &str = concat!(
    "用户明确要求或禁止委派时照办。其余情况由主智能体随时判断，计入分工、等待和整合成本后，预计能节省时间就直接委派，否则自己做。任务变化时可重新判断。无需另问用户。",
    "普通任务和插件任务用 dolina-crew 的 delegate_tasks 在当前项目分工，无需预设角色或 Git。",
    "把 1–3 项任务和必要上下文写成 tasks 字符串数组，一次并发派出，结果按原顺序返回。",
    "沿用主会话的模型、权限和插件范围，审批回到主会话。把用户的操作限制写进每项分工。",
    "主会话协调共享文件、账号和设备的修改，避免并发冲突。"
);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tasks {
    tasks: Vec<String>,
}

/// One MCP request can occupy the bridge until all members answer. Dispatch
/// over separate connections so the first member never blocks its siblings.
pub fn delegate(endpoint: &Endpoint, conversation: &str, args: &Value) -> Result<String, String> {
    let Tasks { tasks } = Tasks::deserialize(args).map_err(|e| format!("委派参数无效：{e}"))?;
    if !(1..=3).contains(&tasks.len()) || tasks.iter().any(|task| task.trim().is_empty()) {
        return Err("请在 tasks 中提供 1–3 项非空任务。".into());
    }
    // Private correlation only. Neither the model nor a role chooses a batch.
    let batch = uuid::Uuid::new_v4();
    std::thread::scope(|scope| {
        let calls = tasks.iter().enumerate().map(|(i, task)| {
            let args = serde_json::json!({"index":i+1, "task":task, "batch":batch, "count":tasks.len()});
            std::thread::Builder::new().spawn_scoped(scope, move || call(endpoint, conversation, DELEGATE, &args))
        }).collect::<Vec<_>>();
        let results = calls.into_iter().enumerate().map(|(i, handle)| {
            let reply = handle.map_err(|e| e.to_string())
                .and_then(|h| h.join().map_err(|_| "委派线程已中断".to_owned()))
                .and_then(|result| result);
            match reply {
                Ok(text) => serde_json::json!({"index":i+1, "result":text}),
                Err(error) => serde_json::json!({"index":i+1, "error":error}),
            }
        }).collect::<Vec<_>>();
        let failed = results.iter().all(|r| r.get("error").is_some());
        // Gemini CLI interprets JSON tool text as structuredContent, which must be an object.
        let text = serde_json::json!({"results":results}).to_string();
        if failed { Err(text) } else { Ok(text) }
    })
}

/// How long one call may run; MCP clients give up after 660 seconds.
pub const LIMIT: Duration = Duration::from_secs(590);
fn limit(tool: &str) -> Duration {
    match tool {
        super::development::TOOL | super::development::FOLLOW_UP => Duration::from_secs(30),
        super::development::STATUS => Duration::from_secs(40),
        _ => LIMIT,
    }
}

const MESSAGE_MAX: u64 = 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub address: SocketAddr,
    pub ticket: String,
}

/// A call waiting for the window.
pub struct Request {
    /// The calling session's id, as the bridge was told.
    pub conversation: String,
    pub tool: String,
    pub args: Value,
    pub reply: mpsc::Sender<Result<String, String>>,
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    ticket: String,
    conversation: String,
    tool: String,
    args: Value,
}

#[derive(Serialize, Deserialize)]
struct Reply {
    result: Result<String, String>,
}

static SERVICE: OnceLock<(Endpoint, async_channel::Receiver<Request>)> = OnceLock::new();

/// Where bridges reach this window, once [`serve`] has started.
pub fn endpoint() -> Option<Endpoint> { SERVICE.get().map(|(endpoint, _)| endpoint.clone()) }

/// Starts listening, once per process, and returns the calls as they come.
pub fn serve() -> std::io::Result<async_channel::Receiver<Request>> {
    if let Some((_, requests)) = SERVICE.get() { return Ok(requests.clone()); }
    let _ = SERVICE.set(listen()?);
    Ok(SERVICE.get().expect("set above").1.clone())
}

fn listen() -> std::io::Result<(Endpoint, async_channel::Receiver<Request>)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).map_err(std::io::Error::other)?;
    let endpoint = Endpoint { address: listener.local_addr()?, ticket: bytes.iter().map(|byte| format!("{byte:02x}")).collect() };
    let (sender, requests) = async_channel::unbounded();
    let ticket = endpoint.ticket.clone();
    std::thread::Builder::new().name("dolina-crew-calls".into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            let sender = sender.clone();
            let ticket = ticket.clone();
            let _ = std::thread::Builder::new().name("dolina-crew-call".into()).spawn(move || {
                if let Err(error) = answer(stream, &ticket, &sender) { log::debug!("crew call rejected: {error}"); }
            });
        }
    })?;
    Ok((endpoint, requests))
}

fn answer(stream: TcpStream, ticket: &str, sender: &async_channel::Sender<Request>) -> Result<(), String> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).map_err(|error| error.to_string())?;
    let mut line = String::new();
    BufReader::new(&stream).take(MESSAGE_MAX).read_line(&mut line).map_err(|error| error.to_string())?;
    let envelope: Envelope = serde_json::from_str(&line).map_err(|error| error.to_string())?;
    if envelope.ticket != ticket { return Err("wrong ticket".into()); }
    let (reply, answered) = mpsc::channel();
    let request = Request { conversation: envelope.conversation, tool: envelope.tool, args: envelope.args, reply };
    let timeout = limit(&request.tool);
    let result = match sender.send_blocking(request) {
        Ok(()) => answered.recv_timeout(timeout).unwrap_or_else(|_| Err("智能体调用超时，已停止等待。".into())),
        Err(_) => Err("Dolina 窗口已关闭".into()),
    };
    let mut frame = serde_json::to_vec(&Reply { result }).map_err(|error| error.to_string())?;
    frame.push(b'\n');
    (&stream).write_all(&frame).map_err(|error| error.to_string())
}

/// The bridge side: sends one call and waits for the window's answer.
pub fn call(endpoint: &Endpoint, conversation: &str, tool: &str, args: &Value) -> Result<String, String> {
    let stream = TcpStream::connect_timeout(&endpoint.address, Duration::from_secs(3)).map_err(|_| "Dolina 窗口没有响应".to_owned())?;
    stream.set_read_timeout(Some(limit(tool) + Duration::from_secs(15))).map_err(|error| error.to_string())?;
    let envelope = Envelope { ticket: endpoint.ticket.clone(), conversation: conversation.to_owned(), tool: tool.to_owned(), args: args.clone() };
    let mut frame = serde_json::to_vec(&envelope).map_err(|error| error.to_string())?;
    frame.push(b'\n');
    (&stream).write_all(&frame).map_err(|error| error.to_string())?;
    let mut line = String::new();
    BufReader::new(&stream).take(4 * MESSAGE_MAX).read_line(&mut line).map_err(|_| "没有收到智能体的回答".to_owned())?;
    serde_json::from_str::<Reply>(&line).map_err(|error| error.to_string())?.result
}

/// The roles a conversation in `project` may call, newest first.
pub fn callable<'a>(roles: impl IntoIterator<Item = &'a Role>, project: &std::path::Path) -> Vec<&'a Role> {
    roles.into_iter().filter(|role| role.auto && (role.scope == super::Scope::Personal || role.project.as_deref().is_none_or(|saved| saved == project)))
        .collect()
}

pub fn developer(role: &Role) -> bool {
    role.auto && !role.temp && role.access!=super::Access::Input && role.tools!=super::Tools::None
        && crate::agents::AgentKind::from_id(&role.engine).is_some_and(super::development::supported)
}

/// The agent list as the main agent reads it.
pub fn roster(roles: &[&Role]) -> String {
    roles.iter().map(|role| format!("- {}（{}）：{}", role.name, role.access.label(), role.desc.trim())).collect::<Vec<_>>().join("\n")
}

/// What the main agent is told about the server.
pub fn instructions(roles: &[&Role]) -> String {
    format!("## Dolina 智能体\n用户配置了可以帮你完成子任务的智能体。任务里遇到它们擅长的部分时，用 {SERVER} 的 call_agent 工具把子任务交给它，\
        task 里写清楚要检查什么和所需的上下文。遵守角色范围，审批回到主会话。回答会作为工具结果返回。改完后可以再调用同一位复查。\n{}", roster(roles))
}

/// What the timeline shows under a call: 名称 · vN · 引擎 · 模型.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    pub name: String,
    pub task: String,
    pub source: String,
}

static SHOWN: Mutex<VecDeque<Shown>> = Mutex::new(VecDeque::new());

/// Remembers where a call ran, for its step in the timeline.
pub fn remember(shown: Shown) {
    if let Ok(mut list) = SHOWN.lock() {
        list.retain(|other| other.name != shown.name || other.task != shown.task);
        list.push_back(shown);
        while list.len() > 64 { list.pop_front(); }
    }
}

pub fn recall(name: &str, task: &str) -> Option<String> {
    SHOWN.lock().ok()?.iter().rev().find(|shown| shown.name == name && shown.task == task).map(|shown| shown.source.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_reaches_the_window_and_returns_its_answer() {
        let (endpoint, requests) = listen().unwrap();
        let window = std::thread::spawn(move || {
            let request = requests.recv_blocking().unwrap();
            assert_eq!((request.conversation.as_str(), request.tool.as_str()), ("EntityId(7)", "call_agent"));
            let task = request.args["task"].as_str().unwrap().to_owned();
            request.reply.send(Ok(format!("查过了：{task}"))).unwrap();
        });
        let args = serde_json::json!({"name": "UI 验收员", "task": "对照原型"});
        assert_eq!(call(&endpoint, "EntityId(7)", "call_agent", &args), Ok("查过了：对照原型".into()));
        window.join().unwrap();
        let forged = Endpoint { ticket: "nope".into(), ..endpoint };
        assert!(call(&forged, "EntityId(7)", "call_agent", &args).is_err());
    }

    #[test]
    fn temporary_delegation_is_parallel_ordered_and_keeps_partial_results() {
        use serde_json::json;
        let (endpoint, requests) = listen().unwrap();
        let batch = std::thread::spawn(move || {
            delegate(&endpoint, "room", &json!({"tasks":["one","two"]}))
        });
        // Neither member may need the other's response in order to start.
        let until = std::time::Instant::now() + Duration::from_secs(5);
        let mut pending = vec![];
        while pending.len() < 2 && std::time::Instant::now() < until {
            if let Ok(request) = requests.try_recv() { pending.push(request); }
            else { std::thread::sleep(Duration::from_millis(5)); }
        }
        assert_eq!(pending.len(), 2);
        assert!(pending[0].args["batch"].is_string());
        assert_eq!(pending[0].args["batch"], pending[1].args["batch"]);
        assert_eq!(pending[0].args["count"], 2);
        pending.sort_by_key(|r| r.args["index"].as_u64());
        for r in pending.iter().rev() {
            assert_eq!(r.tool, DELEGATE);
            assert_eq!(r.conversation, "room");
            assert!(r.args.get("read_only").is_none());
            r.reply.send(if r.args["task"] == "one" { Ok("done".into()) } else { Err("busy".into()) }).unwrap();
        }
        let value: Value = serde_json::from_str(&batch.join().unwrap().unwrap()).unwrap();
        assert_eq!(value, json!({"results":[{"index":1,"result":"done"},{"index":2,"error":"busy"}]}));
    }

    #[test]
    fn invalid_delegation_starts_no_members() {
        use serde_json::json;
        let endpoint = Endpoint { address: "127.0.0.1:0".parse().unwrap(), ticket: "test".into() };
        for args in [
            json!({"tasks":[]}), json!({"tasks":["one"," "]}), json!({"tasks":["a","b","c","d"]}),
            json!({"tasks":["one"],"read_only":true}), json!({"tasks":["one"],"name":"missing"}),
        ] {
            let error = delegate(&endpoint, "room", &args).unwrap_err();
            assert!(error.starts_with("委派参数无效") || error.starts_with("请在 tasks 中"));
        }
    }

    #[test]
    fn every_builtin_can_develop_without_relaxing_role_limits() {
        use crate::crew::{Access, Tools};
        for agent in crate::agents::AgentKind::BUILTIN {
            let mut role = Role {
                engine: agent.descriptor().id.into(),
                access: Access::Inherit,
                tools: Tools::Search,
                auto: true,
                ..Default::default()
            };
            assert!(developer(&role), "{}", role.engine);
            role.access = Access::Snapshot;
            assert!(developer(&role));
            role.tools = Tools::None;
            assert!(!developer(&role));
            role.tools = Tools::Read;
            role.access = Access::Input;
            assert!(!developer(&role));
            role.access = Access::Inherit;
            role.auto = false;
            assert!(!developer(&role));
        }
    }

    #[test]
    fn only_auto_roles_in_scope_are_callable() {
        let project = std::path::Path::new("/p");
        let mut a = Role { name: "甲".into(), desc: "看 UI".into(), auto: true, ..Default::default() };
        let mut b = Role { name: "乙".into(), auto: false, ..Default::default() };
        let c = Role { name: "丙".into(), auto: true, scope: super::super::Scope::Project, project: Some("/q".into()), ..Default::default() };
        a.task = "x".into();
        b.task = "y".into();
        let roles = [a, b, c];
        let found = callable(&roles, project);
        assert_eq!(found.iter().map(|role| role.name.as_str()).collect::<Vec<_>>(), ["甲"]);
        assert!(instructions(&found).contains("- 甲（指定输入）：看 UI"));
    }
}
