//! Import a reviewed, independent copy. Native files are never written.
use super::{
    Library, Mcp, Result, Scope, Transport, bridge, catalog::OwnedEntry, same_server,
    validate_server_name,
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs, path::Path};

#[derive(Clone)]
pub(super) struct Audience {
    pub agents: Option<BTreeSet<String>>,
    pub scope: Scope,
    pub manual: bool,
}

impl Audience {
    pub fn accepts(&self, origin: Option<&str>) -> bool {
        self.agents
            .as_ref()
            .is_none_or(|ids| ids.iter().any(|id| Some(id.as_str()) != origin))
    }

    fn apply(&self, m: &mut Mcp) -> Result<()> {
        if !self.accepts(m.options.imported_from.as_deref()) {
            return Err("请选择接收服务的 Agent".into());
        }
        m.options.agents = self.agents.clone();
        if let (Some(ids), Some(origin)) = (&mut m.options.agents, &m.options.imported_from) {
            ids.remove(origin);
        }
        m.scope = self.scope.clone();
        m.options.manual = self.manual;
        Ok(())
    }
    pub fn cwd<'a>(&'a self, fallback: &'a Path) -> &'a Path {
        match &self.scope {
            Scope::Project { root } => root,
            Scope::All => fallback,
        }
    }
}

const CONFIG: &str = "配置含授权、工具限制或其他专用选项，请用「手动添加」单独配置";
const CHANGED: &str = "来源配置已变化，请重新扫描";
const CONFLICT: &str = "已有同名服务，请检查配置";
const BAD: &str = "无法安全读取配置，请手动添加";

fn codex_entry(text: &str, name: &str) -> Result<Value> {
    let doc = text.parse::<toml_edit::DocumentMut>().map_err(|_| BAD)?;
    let table = doc
        .get("mcp_servers")
        .and_then(|t| t.get(name))
        .and_then(|v| v.as_table_like())
        .ok_or(CHANGED)?;
    let mut entry = json!({});
    for (key, item) in table.iter() {
        entry[key] = match key {
            "command" | "url" => json!(item.as_str().ok_or(BAD)?),
            "args" => json!(
                item.as_array()
                    .ok_or(BAD)?
                    .iter()
                    .map(|v| v.as_str().ok_or(BAD))
                    .collect::<std::result::Result<Vec<_>, _>>()?
            ),
            "enabled" => json!(item.as_bool().ok_or(BAD)?),
            _ => return Err(CONFIG.into()),
        };
    }
    Ok(entry)
}

fn transport(entry: &Value) -> Result<Transport> {
    let map = entry.as_object().ok_or(BAD)?;
    if map.keys().any(|k| {
        !matches!(
            k.as_str(),
            "enabled" | "disabled" | "type" | "url" | "httpUrl" | "command" | "args"
        )
    }) {
        return Err(CONFIG.into());
    }
    if map.get("enabled").is_some_and(|v| v != true)
        || map.get("disabled").is_some_and(|v| v != false)
    {
        return Err("来源已禁用，请先在原 Agent 中确认".into());
    }
    let kind = match map.get("type") {
        Some(v) => v.as_str().ok_or(BAD)?,
        None => "",
    };
    if let Some(url) = map.get("url").or_else(|| map.get("httpUrl")) {
        if map.contains_key("command")
            || map.contains_key("args")
            || (map.contains_key("url") && map.contains_key("httpUrl"))
            || !matches!(kind, "" | "http" | "streamable-http" | "remote")
        {
            return Err(CONFIG.into());
        }
        let url = url.as_str().ok_or(BAD)?;
        if url.contains(['{', '}']) || !matches!(url.split_once("://"), Some(("http" | "https", _)))
        {
            return Err(BAD.into());
        }
        return Transport::parse(url).map_err(|_| BAD.into());
    }
    if !matches!(kind, "" | "stdio" | "local") {
        return Err(CONFIG.into());
    }
    let mut argv = Vec::new();
    match &entry["command"] {
        Value::String(cmd) => {
            argv.push(cmd.clone());
            if let Some(args) = map.get("args") {
                for arg in args.as_array().ok_or(BAD)? {
                    argv.push(arg.as_str().ok_or(BAD)?.to_owned());
                }
            }
        }
        Value::Array(parts) if !map.contains_key("args") => {
            for arg in parts {
                argv.push(arg.as_str().ok_or(BAD)?.to_owned());
            }
        }
        _ => return Err(BAD.into()),
    }
    if !portable_command(&argv) {
        return Err(CONFIG.into());
    }
    Ok(Transport::Stdio { argv })
}

// The import preview and library both contain the argv. Never guess which of
// arbitrary positional arguments are credentials. The only supported operand
// is an absolute script; the project directory changes between conversations.
fn portable_command(argv: &[String]) -> bool {
    let Some((program, args)) = argv.split_first() else { return false };
    let path = Path::new(program);
    let Some(bin) = path.file_name().and_then(|s| s.to_str()) else { return false };
    if (!path.is_absolute() && (!super::valid_id(program) || program.starts_with('-')))
        || argv.iter().any(|v| v.contains(['$', '{', '}', '=', '\\']) || v.chars().any(char::is_control))
    {
        return false;
    }
    let bin = bin.to_ascii_lowercase();
    let bin = bin.strip_suffix(".exe").unwrap_or(&bin);
    let extensions: &[&str] = match bin {
        "node" | "nodejs" => &["js", "mjs", "cjs"],
        "python" | "python3" => &["py"],
        "sh" | "bash" | "zsh" | "fish" | "env" | "osascript" | "pwsh" | "cmd" => return false,
        _ => return args.is_empty() || matches!(args, [arg] if arg == "--stdio"),
    };
    matches!(args, [script] if Path::new(script).is_absolute()
        && Path::new(script).extension().and_then(|e| e.to_str()).is_some_and(|e| extensions.contains(&e)))
}

// Old imports may have an unrestricted tool list or a non-portable command.
// Do not mutate the user's file on read, or run an ambiguous command to refresh it.
pub(super) fn safe_source(m: &Mcp) -> bool {
    m.options.imported_from.is_none() || match &m.transport {
        Transport::Stdio { argv } => portable_command(argv),
        Transport::Http { .. } => true,
        Transport::Plugin { .. } => false,
    }
}

pub(super) struct Inspected {
    candidate: Candidate,
    pub tools: Vec<bridge::ToolSummary>,
}

#[derive(Clone)]
pub(super) struct Candidate {
    pub source: OwnedEntry,
    pub endpoint: Result<Transport>,
}

impl Candidate {
    pub fn read(source: OwnedEntry) -> Self {
        let endpoint = Self::load(&source);
        Self { source, endpoint }
    }

    fn load(source: &OwnedEntry) -> Result<Transport> {
        validate_server_name(&source.name)?;
        let text = fs::read_to_string(&source.path).map_err(|_| CHANGED)?;
        let entry = match source.agent {
            Some("codex") => codex_entry(&text, &source.name)?,
            Some(agent) => {
                let cfg: Value = serde_json::from_str(&text).map_err(|_| BAD)?;
                let servers = if agent == "opencode" {
                    cfg["mcp"].get("servers").unwrap_or(&cfg["mcp"])
                } else {
                    &cfg["mcpServers"]
                };
                servers.get(&source.name).cloned().ok_or(CHANGED)?
            }
            None => return Err(BAD.into()),
        };
        transport(&entry)
    }

    fn checked(&self) -> Result<Transport> {
        let endpoint = self.endpoint.clone()?;
        if endpoint != Self::load(&self.source)? {
            return Err(CHANGED.into());
        }
        Ok(endpoint)
    }

    pub fn probe(self, cwd: &Path) -> Result<Inspected> {
        let transport = self.checked()?;
        let tools = bridge::probe(&transport, cwd, None)
            .map_err(|_| "无法读取工具，请检查服务连接或手动配置授权")?;
        Ok(Inspected { candidate: self, tools })
    }
}

pub(super) fn import(root: &Path, items: &[Inspected], audience: &Audience) -> Result<Vec<Mcp>> {
    import_replacing(root, items, audience, None)
}

/// Shares the agent's service. `replace` is Dolina's same-name service the agent's version takes over from.
pub(super) fn import_replacing(root: &Path, items: &[Inspected], audience: &Audience, replace: Option<&Mcp>) -> Result<Vec<Mcp>> {
    if items.is_empty() {
        return Err("未选择服务".into());
    }
    Library::update(root, |library| {
        if let Some(old) = replace {
            let index = library.mcp.iter().position(|m| m == old).ok_or("服务已变化，请重新打开设置")?;
            let old = library.mcp.remove(index);
            library.mcp_write_rules.retain(|rule| rule.server != old.name);
        }
        let start = library.mcp.len();
        for Inspected { candidate: item, tools } in items {
            let endpoint = item.checked()?;
            if library
                .mcp
                .iter()
                .any(|m| same_server(&m.name, &item.source.name))
            {
                return Err(CONFLICT.into());
            }
            library.add_mcp(&item.source.name, endpoint)?;
            let m = library.mcp.last_mut().ok_or(BAD)?;
            m.options.imported_from = Some(item.source.agent.ok_or(BAD)?.to_owned());
            // Same snapshot semantics as a manually added server: changes to the
            // catalog require an explicit refresh. The agent could write with it,
            // so the other agents can too, each write still asked in the conversation.
            m.allowed = Some(tools.iter().map(|t| t.name.clone()).collect());
            m.ask_writes = true;
            audience.apply(m)?;
        }
        Ok(library.mcp[start..].to_vec())
    })
}

/// Removes a service from Dolina. The agents' own configs are not touched.
pub(super) fn remove(root: &Path, expected: &Mcp) -> Result<()> {
    if expected.owner.is_some() {
        return Err("插件带来的服务请在插件页管理".into());
    }
    Library::update(root, |library| {
        let index = library.mcp.iter().position(|m| m == expected).ok_or("服务已变化，请重新打开设置")?;
        let old = library.mcp.remove(index);
        library.mcp_write_rules.retain(|rule| rule.server != old.name);
        Ok(())
    })
}

pub(super) fn change(root: &Path, expected: &Mcp, audience: Option<&Audience>) -> Result<()> {
    if expected.options.imported_from.is_none() || expected.owner.is_some() {
        return Err(BAD.into());
    }
    Library::update(root, |library| {
        let idx = library
            .mcp
            .iter()
            .position(|m| m == expected)
            .ok_or("服务已变化，请重新打开设置")?;
        if let Some(audience) = audience {
            audience.apply(&mut library.mcp[idx])?;
        } else {
            library.mcp.remove(idx);
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests;
