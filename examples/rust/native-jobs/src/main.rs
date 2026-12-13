//! Independent MCP entry point for desktop builds without the linked provider.
use native_jobs::{COMMANDS, Queue, digest};
use peregrine_plugin_sdk::commands::*;
use serde_json::{Value, json};
use std::{
    env,
    io::{self, BufRead, Read, Write},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime},
};

fn context(params: &Value, plan: bool) -> Result<Context, String> {
    let meta = &params["_meta"];
    let p = if plan {
        &params["project"]
    } else {
        &meta["peregrine/project"]
    };
    let project = Project {
        root: p["root"].as_str().ok_or("缺少项目")?.into(),
        dirs: serde_json::from_value(p["dirs"].clone()).map_err(|_| "缺少目录")?,
        name: p["name"].as_str().unwrap_or_default().to_owned(),
    };
    // Never accept a storage path from arguments or a project directory.
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or("缺少 HOME")?;
    let storage = home
        .join(".peregrine-native-jobs")
        .join(digest(project.root.as_os_str().as_encoded_bytes()));
    let (origin, request_id) = if plan {
        if params["job"] != "check" {
            return Err("未知任务".into());
        }
        if params.get("requestId").is_none() {
            (Origin::Host, String::new())
        } else {
            let id = params["plan"].as_u64().ok_or("缺少计划")?;
            let title = params["planTitle"].as_str().map(str::to_owned);
            (
                Origin::Plan { id, title },
                params["requestId"]
                    .as_str()
                    .ok_or("请求标识无效")?
                    .to_owned(),
            )
        }
    } else {
        // tools/call carries no durable request ID. Each call is a new intent.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let tick = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(|_| "时钟无效")?
            .as_nanos();
        let id = format!(
            "tool-{}-{tick}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        (
            if meta["peregrine/userGesture"] == true {
                Origin::Button
            } else {
                Origin::Agent
            },
            id,
        )
    };
    Ok(Context {
        origin,
        request_id,
        project: Some(project),
        storage,
        conversation: None,
        environment_digest: None,
        cancelled: Default::default(),
        deadline: Instant::now() + Duration::from_secs(8),
    })
}

fn job(method: &str, p: &Value) -> Result<Value, String> {
    let cx = context(p, true)?;
    if method == "jobs.describe" {
        return Ok(Queue.describe(&cx)?.into_value());
    }
    if !matches!(cx.origin, Origin::Plan { .. }) {
        return Err("缺少计划请求标识".into());
    }
    let cursor = Cursor {
        cursor: p
            .get("cursor")
            .map_or(Ok(0), |v| v.as_u64().ok_or("游标无效"))?,
        handle: serde_json::from_value(p["handle"].clone()).map_err(|_| "任务标识无效")?,
    };
    Ok(match method {
        "jobs.start" if cursor == Cursor::default() => Queue.start(
            &cx,
            Start {
                input: p["input"].clone(),
                scope: p["scope"].as_str().map(str::to_owned),
            },
        )?,
        "jobs.lookup" => Queue.lookup(&cx, cursor)?,
        "jobs.status" => Queue.status(&cx, cursor)?,
        "jobs.cancel" => Queue.cancel(&cx, cursor)?,
        "jobs.result" => Queue.result(&cx, cursor)?,
        _ => return Err("任务方法或参数无效".into()),
    }
    .into_value())
}

fn call(method: &str, params: &Value) -> Result<Value, String> {
    match method {
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": COMMANDS.map(|cmd| json!({
            "name":cmd.name, "description":cmd.description,
            "inputSchema":serde_json::from_str::<Value>(cmd.input).expect("static schema"),
            "annotations":{"readOnlyHint":cmd.category == Category::Read}
        }))})),
        "tools/call" => {
            let cmd = COMMANDS
                .iter()
                .find(|c| params["name"] == c.name)
                .ok_or("未知工具")?;
            let cx = context(params, false)?;
            let input = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let data = match cmd.handler {
                Handler::Call(call) => call(&cx, input)?,
                Handler::Job(provider) => provider
                    .start(&cx, Start { input, scope: None })?
                    .into_value(),
            };
            Ok(
                json!({"content":[{"type":"text","text":data.to_string()}],"structuredContent":data}),
            )
        }
        name if name.starts_with("jobs.") => job(name, params),
        _ => Err("未知方法".into()),
    }
}

fn main() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    let mut ready = false;
    loop {
        let mut line = Vec::new();
        match input.by_ref().take(65_537).read_until(b'\n', &mut line)? {
            0 => return Ok(()),
            65_537 => return Err(io::Error::other("请求过大")),
            _ => {}
        }
        let frame: Value = serde_json::from_slice(&line)?;
        let Some(id) = frame.get("id") else { continue };
        let params = &frame["params"];
        let result = match frame["method"].as_str() {
            Some("initialize") if !ready => {
                ready = true;
                Ok(
                    json!({"protocolVersion":params["protocolVersion"],"capabilities":{"tools":{}},
                    "serverInfo":{"name":"queue-check","version":env!("CARGO_PKG_VERSION")}}),
                )
            }
            Some(method) if ready => call(method, params),
            _ => Err("请先初始化服务".into()),
        };
        let reply = match result {
            Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
            Err(message) => {
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":message}})
            }
        };
        writeln!(out, "{reply}")?;
        out.flush()?;
    }
}
