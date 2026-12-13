//! Native Rust provider for a packaged, read-only Peregrine sidebar page.
use crate::ui::{Node, Tree};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{self, BufRead, Read, Write};
use std::path::PathBuf;

#[derive(Deserialize)]
pub struct Project {
    pub name: String,
    pub root: PathBuf,
    pub dirs: Vec<PathBuf>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub instance_id: String,
    pub view: String,
    pub project: Option<Project>,
    pub action: Option<String>,
    pub event_id: Option<String>,
    #[serde(default)]
    pub revision: u64,
    protocol: u8,
}

fn page(
    params: Value,
    event: bool,
    render: &mut impl FnMut(&Request) -> Result<Node, String>,
) -> Result<Value, String> {
    let req: Request = serde_json::from_value(params).map_err(|e| e.to_string())?;
    if req.protocol != 2
        || req.instance_id.is_empty()
        || event != req.action.is_some()
        || event != req.event_id.is_some()
        || event != (req.revision > 0)
    {
        return Err("页面协议或事件无效".into());
    }
    let revision = req.revision.checked_add(1).ok_or("页面版本溢出")?;
    let root = serde_json::to_value(render(&req)?).map_err(|e| e.to_string())?;
    Tree::decode(&root)?;
    Ok(
        json!({"instanceId":req.instance_id,"update":{"kind":"snapshot","revision":revision,"root":root}}),
    )
}

pub fn serve(
    name: &str,
    version: &str,
    mut render: impl FnMut(&Request) -> Result<Node, String>,
) -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    let mut ready = false;
    loop {
        let mut line = Vec::new();
        let count = input
            .by_ref()
            .take(crate::MAX_FRAME as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if count == 0 {
            break;
        }
        if count > crate::MAX_FRAME {
            return Err(io::Error::other("消息过大"));
        }
        let mut frame: Value = serde_json::from_slice(&line)?;
        let Some(id) = frame.get("id").cloned() else {
            continue;
        };
        let params = frame["params"].take();
        let result = match frame["method"].as_str().unwrap_or_default() {
            "initialize" => {
                ready = true;
                Ok(
                    json!({"protocolVersion":params["protocolVersion"],"capabilities":{"tools":{}},"serverInfo":{"name":name,"version":version}}),
                )
            }
            "ping" => Ok(json!({})),
            "tools/list" if ready => Ok(json!({"tools":[]})),
            "peregrine/ui/open" if ready => page(params, false, &mut render),
            "peregrine/ui/event" if ready => page(params, true, &mut render),
            _ => Err("不支持的方法".into()),
        };
        let reply = match result {
            Ok(data) => json!({"jsonrpc":"2.0","id":id,"result":data}),
            Err(error) => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":error}}),
        };
        writeln!(out, "{reply}")?;
        out.flush()?;
    }
    Ok(())
}
