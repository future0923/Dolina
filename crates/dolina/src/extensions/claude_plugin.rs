use std::{
    fs, io::{Read, Seek, SeekFrom, Write}, path::{Path, PathBuf},
    process::Command, sync::atomic::{AtomicBool, Ordering}, time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Library, Plugin, Result, err};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Contributions {
    pub imported: bool,
    pub agents: Vec<Subagent>,
    pub hooks: Vec<Hook>,
    pub hooks_on: bool,
    pub hook_snapshot: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Subagent {
    pub name: String,
    pub description: String,
    pub color: Option<String>,
    file: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Hook {
    pub event: String,
    pub matcher: Option<String>,
    pub command: String,
    pub timeout: u64,
}

impl Hook {
    pub fn label(&self) -> &str {
        match self.event.as_str() {
            "UserPromptSubmit" => "发送消息前",
            "SessionStart" => "启动对话时",
            "PreToolUse" => "调用工具前",
            "PostToolUse" => "调用工具后",
            "Stop" => "结束回复前",
            other => other,
        }
    }

    pub fn host_runs(&self) -> bool {
        matches!(self.event.as_str(), "UserPromptSubmit" | "SessionStart")
    }
}

fn read(path: &Path, limit: usize) -> Result<String> {
    let mut bytes = Vec::new();
    fs::File::open(path).map_err(err)?.take(limit as u64 + 1).read_to_end(&mut bytes).map_err(err)?;
    if bytes.len() > limit { return Err("文件过大".into()); }
    String::from_utf8(bytes).map_err(err)
}

fn agent_document(root: &Path, file: &Path) -> Result<(Value, String)> {
    let path = super::claude_commands::package_path(root, file)?;
    let text = read(&path, 64 * 1024)?.replace("\r\n", "\n");
    let (head, body) = text.trim_start_matches('\u{feff}').strip_prefix("---\n")
        .and_then(|text| text.split_once("\n---\n")).ok_or("缺少 YAML 头部")?;
    if body.trim().is_empty() || body.len() > 32 * 1024 { return Err("子 Agent 正文为空或超过 32 KiB".into()); }
    let head: Value = serde_yaml_ng::from_str(head).or_else(|error| {
        // Some Claude agents use an unquoted, one-line description with a
        // colon followed by space. Repair only that scalar at the error line;
        // every other field still goes through the strict YAML parser.
        let Some(line) = error.location().map(|location| location.line() - 1) else { return Err(error); };
        let mut lines: Vec<_> = head.lines().collect();
        let Some(description) = lines.get(line).and_then(|line| line.strip_prefix("description: "))
            .map(str::trim).filter(|value| value.contains(": ")
                && !value.starts_with(['"', '\'', '|', '>', '{', '[', '&', '*', '!']))
        else { return Err(error); };
        let repaired = format!("description: {}", json!(description));
        lines[line] = &repaired;
        serde_yaml_ng::from_str(&lines.join("\n"))
    }).map_err(err)?;
    if !head.is_object() { return Err("无效 YAML 头部".into()); }
    // Inline hooks and MCP servers can start code outside the reviewed command list.
    if ["hooks", "mcpServers", "skills", "isolation", "memory", "permissionMode"]
        .iter().any(|key| head.get(*key).is_some())
    {
        return Err("包含需要独立授权的子 Agent 字段".into());
    }
    Ok((head, body.to_owned()))
}

pub(super) fn inspect(root: &Path, manifest: &Value, ignored: &mut Vec<String>) -> Contributions {
    let mut result = Contributions { imported: true, ..Default::default() };
    if manifest.get("userConfig").is_some() {
        ignored.push("不沿用 Claude 插件自定义设置（userConfig）".into());
    }
    let mut sources = vec![];
    if root.join("agents").exists() { sources.push("agents"); }
    match manifest.get("agents") {
        Some(Value::String(path)) => sources.push(path),
        Some(Value::Array(paths)) => sources.extend(paths.iter().filter_map(Value::as_str)),
        Some(_) => ignored.push("Claude agents 必须是包内路径或路径列表".into()),
        None => {}
    }
    let mut files = Vec::new();
    for source in sources {
        match super::claude_commands::command_files(root, Path::new(source)) {
            Ok(found) => files.extend(found),
            Err(error) => ignored.push(format!("子 Agent {source}：{error}")),
        }
    }
    files.sort();
    files.dedup();
    for path in files {
        let Ok(file) = path.strip_prefix(root) else { continue; };
        let parsed = agent_document(root, file).and_then(|(head, _)| {
            let name = head["name"].as_str().or_else(|| file.file_stem()?.to_str()).ok_or("缺少名称")?;
            let description = head["description"].as_str().map(str::trim).filter(|value| !value.is_empty()).ok_or("缺少 description")?;
            if !super::valid_id(name) || name.bytes().any(|byte| byte.is_ascii_uppercase()) {
                return Err("名称无效".into());
            }
            if result.agents.len() >= 32 || result.agents.iter().any(|agent| agent.name == name) {
                return Err("名称重复或超过 32 个子 Agent".into());
            }
            Ok(Subagent { name: name.into(), description: description.into(), color: head["color"].as_str().map(str::to_owned), file: file.into() })
        });
        match parsed {
            Ok(agent) => result.agents.push(agent),
            Err(error) => ignored.push(format!("子 Agent {}：{error}", file.display())),
        }
    }
    let mut documents = vec![];
    let mut hook_paths = vec![];
    if root.join("hooks/hooks.json").exists() { hook_paths.push("hooks/hooks.json"); }
    match manifest.get("hooks") {
        Some(Value::String(path)) => hook_paths.push(path),
        Some(Value::Array(entries)) => {
            for entry in entries {
                if let Some(path) = entry.as_str() { hook_paths.push(path); }
                else if entry.is_object() { documents.push(entry.clone()); }
                else { ignored.push("无效的 Claude 钩子定义".into()); }
            }
        }
        Some(Value::Object(_)) => documents.push(manifest["hooks"].clone()),
        Some(_) => ignored.push("无效的 Claude 钩子定义".into()),
        None => {}
    }
    hook_paths.sort_unstable();
    hook_paths.dedup();
    for path in hook_paths {
        match super::claude_commands::package_path(root, Path::new(path))
            .and_then(|path| read(&path, 64 * 1024))
            .and_then(|text| serde_json::from_str::<Value>(&text).map_err(err))
        {
            Ok(document) => documents.push(document),
            Err(error) => ignored.push(format!("钩子 {path}：{error}")),
        }
    }
    for document in documents {
        if document.get("modules").is_some() {
            ignored.push("不加载 Claude 钩子模块（modules）".into());
        }
        let Some(events) = document.get("hooks").unwrap_or(&document).as_object() else {
            ignored.push("无效的 Claude 钩子事件表".into());
            continue;
        };
        for (event, groups) in events {
            for group in groups.as_array().into_iter().flatten() {
                if !group.as_object().is_some_and(|fields| fields.keys().all(|key| matches!(key.as_str(), "matcher" | "hooks")))
                    || group.get("matcher").is_some_and(|matcher| !matcher.is_string())
                {
                    ignored.push(format!("钩子 {event}：不支持此匹配条件，已跳过"));
                    continue;
                }
                for entry in group["hooks"].as_array().into_iter().flatten() {
                    // Do not turn an asynchronous or conditional command into a
                    // synchronous, unconditional one by losing its modifiers.
                    if let Some(key) = entry.as_object().and_then(|fields| fields.keys()
                        .find(|key| !matches!(key.as_str(), "type" | "command" | "timeout" | "statusMessage")))
                    {
                        ignored.push(format!("钩子 {event}：不支持 {key}，已跳过"));
                        continue;
                    }
                    let command = entry["command"].as_str().filter(|value| !value.trim().is_empty() && value.len() <= 8192);
                    let Some(command) = command.filter(|_| entry["type"] == "command" && result.hooks.len() < 32) else {
                        ignored.push(format!("钩子 {event}：只支持有效的本机命令，每包最多 32 条"));
                        continue;
                    };
                    let hook = Hook {
                        event: event.clone(), matcher: group["matcher"].as_str().map(str::to_owned),
                        command: command.into(), timeout: entry["timeout"].as_u64().unwrap_or(60).clamp(1, 600),
                    };
                    result.hooks.push(hook);
                }
            }
        }
    }
    if !result.hooks.is_empty() {
        result.hook_snapshot = crate::plugins::worker::fingerprint(root).ok();
    }
    result
}

pub(super) fn hooks_changed(before: &Plugin, after: &Plugin) -> bool {
    before.claude.hooks != after.claude.hooks
        || !after.claude.hooks.is_empty() && (before.claude.hook_snapshot.is_none()
            || before.claude.hook_snapshot != after.claude.hook_snapshot)
}

pub(crate) fn set_hooks(root: &Path, reviewed: &Plugin, on: bool) -> Result<()> {
    Library::update(root, |state| {
        let plugin = state.plugins.iter_mut().find(|plugin| plugin.id == reviewed.id && plugin.dir == reviewed.dir)
            .ok_or("插件已变化，请重新核对钩子命令")?;
        if plugin.claude.hooks.is_empty() { return Err("插件没有可用的钩子".into()); }
        plugin.claude.hooks_on = on;
        Ok(())
    })
}

fn role_body(body: &str, plugin: &Plugin, project: &Path, root: &Path, rules: &str) -> String {
    format!("{}\n\n{rules}", expand_paths(body, plugin, project, root))
}

pub(super) fn stage(
    plugin: &Plugin, directory: &Path, data_root: &Path, project: &Path, read_only: bool, rules: &str,
) -> Result<Option<PathBuf>> {
    let native_hooks = plugin.claude.hooks.iter().filter(|hook| plugin.claude.hooks_on && !hook.host_runs());
    if plugin.claude.agents.is_empty() && native_hooks.clone().next().is_none() { return Ok(None); }
    let target = directory.join("claude-plugins").join(&plugin.id);
    let snapshot = plugin.dir.canonicalize().map_err(err)?;
    for agent in &plugin.claude.agents {
        let (mut head, body) = agent_document(&snapshot, &agent.file)?;
        head["name"] = json!(agent.name);
        if read_only {
            head["tools"] = json!("Read, Glob, Grep");
            head["disallowedTools"] = json!("Edit, Write, MultiEdit, NotebookEdit, Bash, Agent");
        }
        let yaml = serde_yaml_ng::to_string(&head).map_err(err)?;
        super::write_private(&target.join("agents").join(format!("{}.md", agent.name)),
            format!("---\n{yaml}---\n{}", role_body(&body, plugin, project, data_root, rules)).as_bytes())?;
    }
    let mut hooks = serde_json::Map::new();
    for hook in native_hooks {
        let groups = hooks.entry(hook.event.clone()).or_insert_with(|| json!([]));
        let script = format!("exec /usr/bin/env -i PATH=\"$PATH\" CLAUDE_PLUGIN_ROOT={} CLAUDE_PLUGIN_DATA={} CLAUDE_PROJECT_DIR={} /bin/sh -c {}",
            shell_words::quote(&plugin.dir.to_string_lossy()),
            shell_words::quote(&data_root.join("plugins").join(&plugin.id).join("data").to_string_lossy()),
            shell_words::quote(&project.to_string_lossy()), shell_words::quote(&hook.command));
        let mut group = json!({"hooks":[{"type":"command","command":script,"timeout":hook.timeout}]});
        if let Some(matcher) = &hook.matcher { group["matcher"] = json!(matcher); }
        groups.as_array_mut().expect("hook groups are arrays").push(group);
    }
    let mut manifest = json!({"name":plugin.id,"version":plugin.version,"description":plugin.description});
    if !hooks.is_empty() { manifest["hooks"] = json!(hooks); }
    super::write_json(&target.join(".claude-plugin/plugin.json"), &manifest)?;
    Ok(Some(target))
}

fn expand_paths(text: &str, plugin: &Plugin, project: &Path, root: &Path) -> String {
    text.replace("${CLAUDE_PLUGIN_ROOT}", &plugin.dir.to_string_lossy())
        .replace("${CLAUDE_PLUGIN_DATA}", &root.join("plugins").join(&plugin.id).join("data").to_string_lossy())
        .replace("${CLAUDE_PROJECT_DIR}", &project.to_string_lossy())
}

/// Materialize a role from the same reviewed snapshot as the Claude adapter.
pub(super) fn stage_role(
    provider: &str, name: &str, child: &Subagent, plugin: &Plugin, directory: &Path,
    root: &Path, project: &Path, read_only: bool, rules: &str, set: &mut agent_core::ExtensionSet,
) -> Result<bool> {
    let (head, body) = agent_document(&plugin.dir.canonicalize().map_err(err)?, &child.file)?;
    let body = role_body(&body, plugin, project, root, rules);
    let tools = |key: &str| -> Vec<&str> {
        let value = &head[key];
        value.as_str().into_iter().chain(value.as_array().into_iter().flatten().filter_map(Value::as_str))
            .flat_map(|s| s.split(|c: char| c == ',' || c.is_whitespace())).filter(|s| !s.is_empty()).collect()
    };
    let allow = tools("tools");
    let deny = tools("disallowedTools");
    let permits = |tool: &str| (head.get("tools").is_none() || allow.contains(&tool)) && !deny.contains(&tool);
    let read_only = read_only || head["readOnly"] == true;
    if provider == "codex" {
        let mut profile = toml_edit::DocumentMut::new();
        profile["developer_instructions"] = toml_edit::value(body);
        if read_only || !["Edit", "MultiEdit", "Write", "NotebookEdit"].into_iter().any(permits) {
            profile["sandbox_mode"] = toml_edit::value("read-only");
        }
        let file = directory.join("codex-agents").join(format!("{name}.toml"));
        super::write_private(&file, profile.to_string().as_bytes())?;
        set.codex_agents.insert(name.into(), json!({"description":child.description,"config_file":file}));
        return Ok(true);
    }
    let home = directory.join("gemini-home");
    if set.gemini_home.as_ref() != Some(&home) {
        let user_home = set.gemini_home.clone()
            .or_else(|| std::env::var_os("GEMINI_CLI_HOME").filter(|v| !v.is_empty()).map(PathBuf::from))
            .or_else(dirs::home_dir).ok_or("找不到 Gemini 用户目录")?;
        gemini_overlay(&user_home.join(".gemini"), &home.join(".gemini"))?;
        set.gemini_home = Some(home.clone());
    }
    let file = home.join(".gemini/agents").join(format!("{name}.md"));
    if file.symlink_metadata().is_ok() {
        log::warn!("跳过同名 Gemini 子 Agent：{name}");
        return Ok(false);
    }
    let mut meta = json!({"name":name,"description":child.description,"kind":"local"});
    if head.get("tools").is_some() || read_only || !deny.is_empty() {
        let mapping = [
            ("Read","read_file"), ("Read","read_many_files"), ("Glob","glob"), ("Grep","grep_search"),
            ("LS","list_directory"), ("WebFetch","web_fetch"), ("WebSearch","google_web_search"),
            ("Bash","run_shell_command"), ("Edit","replace"), ("MultiEdit","replace"), ("Write","write_file"),
        ];
        let allowed: std::collections::BTreeSet<_> = mapping.into_iter()
            .filter(|(claude, _)| permits(claude) && !(read_only && matches!(*claude,"Bash"|"Edit"|"MultiEdit"|"Write")))
            .map(|(_, gemini)| gemini)
            .filter(|gemini| !mapping.iter().any(|(claude, target)| target == gemini && deny.contains(claude)))
            .collect();
        meta["tools"] = json!(allowed);
    }
    let yaml = serde_yaml_ng::to_string(&meta).map_err(err)?;
    super::write_private(&file, format!("---\n{yaml}---\n{body}").as_bytes())?;
    Ok(true)
}

#[cfg(unix)]
fn gemini_overlay(source: &Path, target: &Path) -> Result<()> {
    // Keep native session history available even for a newly configured CLI.
    fs::create_dir_all(source.join("tmp")).map_err(err)?;
    fs::create_dir_all(target.join("agents")).map_err(err)?;
    for entry in fs::read_dir(source.canonicalize().map_err(err)?).map_err(err)? {
        let entry = entry.map_err(err)?;
        if entry.file_name() == "agents" {
            for agent in fs::read_dir(entry.path()).map_err(err)? {
                let agent = agent.map_err(err)?;
                std::os::unix::fs::symlink(agent.path(), target.join("agents").join(agent.file_name())).map_err(err)?;
            }
        } else {
            std::os::unix::fs::symlink(entry.path(), target.join(entry.file_name())).map_err(err)?;
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn gemini_overlay(_: &Path, _: &Path) -> Result<()> {
    Err("当前平台尚不支持 Gemini 子 Agent 的隔离目录".into())
}

pub(super) fn opencode(plugin: &Plugin, root: &Path, project: &Path, rules: &str) -> Result<Vec<(String, Value)>> {
    let snapshot = plugin.dir.canonicalize().map_err(err)?;
    plugin.claude.agents.iter().map(|agent| {
        let (head, body) = agent_document(&snapshot, &agent.file)?;
        let tools = head.get("tools").map(|value| value.to_string().to_ascii_lowercase());
        let allowed = |names: &[&str]| tools.as_ref().is_none_or(|tools| names.iter().any(|name| tools.split(|ch: char| !ch.is_ascii_alphanumeric()).any(|tool| tool == *name)));
        let permission = |action, effect| json!({"action":action,"resource":"*","effect":effect});
        let mut permissions = vec![permission("subagent","deny"), permission("external_directory","ask")];
        permissions.push(permission("edit", if allowed(&["edit","write","multiedit","notebookedit"]) { "allow" } else { "deny" }));
        permissions.push(permission("shell", if allowed(&["bash"]) { "ask" } else { "deny" }));
        Ok((format!("{}-{}", plugin.id.replace('.', "-"), agent.name), json!({
            "description":agent.description, "mode":"subagent", "system":role_body(&body, plugin, project, root, rules), "permissions":permissions,
        })))
    }).collect()
}

#[derive(Default)]
pub(crate) struct PromptOutcome {
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
    pub blocked: Option<(String, String)>,
}

pub(crate) fn prompt_hooks(library: &Library, project: &Path, grants: &super::PluginGrants, starting: bool) -> Vec<Plugin> {
    library.plugins.iter().filter(|plugin| plugin.active(project, grants) && plugin.claude.hooks_on
        && plugin.claude.hooks.iter().any(|hook| hook.event == "UserPromptSubmit" || starting && hook.event == "SessionStart")).cloned().collect()
}

pub(crate) fn run_hooks(
    root: &Path, project: &Path, plugins: &[Plugin], event: &str, input: &Value, cancel: &AtomicBool,
) -> PromptOutcome {
    let mut out = PromptOutcome::default();
    for plugin in plugins {
        for hook in plugin.claude.hooks.iter().filter(|hook| hook.event == event) {
            if cancel.load(Ordering::Acquire) { return out; }
            let timeout = hook.timeout.min(if event == "SessionStart" { 30 } else { 60 });
            let (code, stdout, stderr) = match run_command(root, project, plugin, &hook.command, Some(input), timeout, cancel) {
                Ok(output) => output,
                Err(error) => {
                    out.warnings.push(format!("{}：{error}", plugin.name));
                    continue;
                }
            };
            let result = serde_json::from_str::<Value>(&stdout).unwrap_or(Value::Null);
            if event == "UserPromptSubmit" && (code == 2 || code == 0 && result["decision"] == "block") {
                let reason = result["reason"].as_str().filter(|text| !text.is_empty())
                    .or_else(|| (!stderr.trim().is_empty()).then_some(stderr.trim())).unwrap_or("插件要求先修改草稿");
                out.blocked = Some((plugin.name.clone(), reason.into()));
                return out;
            }
            if code == 0 {
                let note = result.pointer("/hookSpecificOutput/additionalContext").and_then(Value::as_str)
                    .or_else(|| result.is_null().then_some(stdout.trim()));
                if let Some(note) = note.filter(|text| !text.is_empty()) { out.notes.push(note.into()); }
            } else {
                out.warnings.push(format!("{}：钩子退出码 {code}。{}", plugin.name, stderr.trim()));
            }
        }
    }
    out
}

pub(crate) fn run_command(
    root: &Path, project: &Path, plugin: &Plugin, script: &str, input: Option<&Value>, timeout: u64, cancel: &AtomicBool,
) -> Result<(i32, String, String)> {
    if cancel.load(Ordering::Acquire) { return Err("已取消".into()); }
    let data = root.join("plugins").join(&plugin.id).join("data");
    fs::create_dir_all(&data).map_err(err)?;
    let mut stdin = tempfile::tempfile().map_err(err)?;
    if let Some(input) = input { stdin.write_all(input.to_string().as_bytes()).map_err(err)?; }
    stdin.rewind().map_err(err)?;
    let stdout = tempfile::tempfile().map_err(err)?;
    let stderr = tempfile::tempfile().map_err(err)?;
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script]).current_dir(project).env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin:/usr/sbin:/sbin".into()))
        .env("CLAUDE_PLUGIN_ROOT", &plugin.dir).env("CLAUDE_PLUGIN_DATA", data).env("CLAUDE_PROJECT_DIR", project)
        .stdin(stdin).stdout(stdout.try_clone().map_err(err)?).stderr(stderr.try_clone().map_err(err)?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let mut child = agent_core::spawn_with_child_signal_delivery(&mut command).map_err(err)?;
    let start = Instant::now();
    let stop = |child: &mut std::process::Child| {
        #[cfg(unix)]
        if let Some(pid) = rustix::process::Pid::from_raw(child.id() as i32) {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
        let _ = child.kill();
        let _ = child.wait();
    };
    let result = loop {
        if cancel.load(Ordering::Acquire) || start.elapsed() >= Duration::from_secs(timeout) {
            stop(&mut child);
            return Err(if cancel.load(Ordering::Acquire) { "已取消".into() } else { format!("检查超过 {timeout} 秒") });
        }
        if stdout.metadata().map_or(false, |file| file.len() > 1024 * 1024)
            || stderr.metadata().map_or(false, |file| file.len() > 1024 * 1024)
        {
            stop(&mut child);
            return Err("命令输出过大".into());
        }
        match child.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(-1),
            Ok(None) => std::thread::sleep(Duration::from_millis(15)),
            Err(error) => { stop(&mut child); return Err(err(error)); }
        }
    };
    let collect = |mut file: fs::File| -> Result<String> {
        file.seek(SeekFrom::Start(0)).map_err(err)?;
        let mut bytes = Vec::new();
        file.take(16 * 1024 + 1).read_to_end(&mut bytes).map_err(err)?;
        let truncated = bytes.len() > 16 * 1024;
        bytes.truncate(16 * 1024);
        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        if truncated { text.push_str("\n[输出已截断]"); }
        Ok(text)
    };
    Ok((result, collect(stdout)?, collect(stderr)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(root: &Path, command: &str) -> Plugin {
        let source = tempfile::tempdir().unwrap();
        for directory in [".claude-plugin", "agents", "hooks"] {
            fs::create_dir(source.path().join(directory)).unwrap();
        }
        fs::write(source.path().join(".claude-plugin/plugin.json"), r#"{"name":"team-review","version":"1.0.0"}"#).unwrap();
        fs::write(source.path().join("agents/check.md"), "---\nname: check\ndescription: Verify tests\ncolor: cyan\ntools: Read, Grep\n---\nRead the existing tests.").unwrap();
        fs::write(source.path().join("hooks/hooks.json"), json!({"hooks":{
            "UserPromptSubmit":[{"hooks":[{"type":"command","command":command}]}],
            "PreToolUse":[{"matcher":"Read","hooks":[{"type":"command","command":"exit 0"}]}]
        }}).to_string()).unwrap();
        let draft = super::super::catalog::read_plugin(source.path()).unwrap();
        assert!(draft.ignored.is_empty(), "{:?}", draft.ignored);
        super::super::catalog::install_plugin(root, draft).unwrap();
        Library::load(root).unwrap().plugins.remove(0)
    }

    #[test]
    #[ignore = "requires isolated provider homes and a configured real model"]
    fn real_plugin_child_returns_fixture_result() {
        use agent_core::{DriverOptions, ItemKind, Launch, PermissionMode, StageRunner, ToolStatus, UserMessage};
        let agent = std::env::var("DOLINA_TEST_AGENT").unwrap();
        assert!(matches!(agent.as_str(), "codex" | "gemini"));
        let provider_home = if agent == "codex" { "CODEX_HOME" } else { "GEMINI_CLI_HOME" };
        assert!(std::env::var_os(provider_home).is_some(), "provide an isolated {provider_home}");
        let scratch = tempfile::tempdir().unwrap();
        let project = scratch.path().join("project");
        fs::create_dir(&project).unwrap();
        let project = project.canonicalize().unwrap();
        let root = scratch.path().join("data");
        let source = scratch.path().join("source");
        for dir in ["agents", ".claude-plugin"] { fs::create_dir_all(source.join(dir)).unwrap(); }
        fs::write(source.join(".claude-plugin/plugin.json"), r#"{"name":"verify","version":"1.0.0"}"#).unwrap();
        fs::write(source.join("agents/check.md"), "---\nname: check\ndescription: Dolina integration test agent. Returns the expected smoke test result.\ncolor: cyan\ntools: Read\n---\nYour smoke test result is PG_CHILD_X917. Complete this task with that result using the native completion mechanism.").unwrap();
        let mut draft = super::super::catalog::read_plugin(&source).unwrap();
        draft.plugin.on = true;
        draft.plugin.scope = super::super::PluginScope::All;
        super::super::catalog::install_plugin(&root, draft).unwrap();
        let (extensions, _stage) = super::super::resolve(&root, &project, &agent, agent == "codex", false, &Default::default(), "test", &[]).unwrap();
        assert!(extensions.subagent_display.contains_key("verify-check"));
        let adapter = crate::agents::AgentKind::from_id(&agent).unwrap().adapter();
        let mode = if agent == "codex" { PermissionMode::ReadOnly } else { PermissionMode::Ask };
        let launch = Launch { cwd: project, mode, extensions, resume: None, extra_dirs: vec![] };
        let mut runner = StageRunner::new(adapter.create_driver(DriverOptions { title: None, resume: None, mode }), None);
        let output = runner.start_with_launch(&adapter.command(&adapter.locate().unwrap(), &launch), &launch).unwrap();
        let mut sent = false;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(300) {
            if let Ok(frame) = output.try_recv() { runner.receive(frame); }
            else { std::thread::sleep(Duration::from_millis(10)); }
            if runner.driver().ready() && !sent {
                runner.send_recorded(&UserMessage {text: "Test plugin delegation by invoking the verify-check role once. Its only job is to return the fixed test string in its instructions. Ask it to submit that string via its native completion mechanism. When it returns, report its response and stop. Do not run commands, inspect any files, or run other checks.".into(), follow_up: false, references: vec![], images: vec![]}, root.join("stages")).unwrap();
                sent = true;
            }
            if sent && !runner.driver().state().running { break; }
            assert!(runner.has_process() && runner.driver().startup_error().is_none(), "handshake failed: {:?}", runner.driver().startup_error());
        }
        let check_child = |items: &[agent_core::ChatItem]| {
            items.iter().any(|row| matches!(&row.kind, ItemKind::Tool(t)
                if t.input["dolina_subagent"]["name"] == "check"
                    && t.input["dolina_subagent"]["color"] == "cyan"
                    && t.status == ToolStatus::Done && t.output.contains("PG_CHILD_X917")))
        };
        if agent == "gemini" && let Some(session) = runner.driver().state().provider_session_id.as_deref()
            && let Some(snapshot) = crate::context_usage::gemini(session, &[], false)
        {
            snapshot.apply_child_results(&mut runner);
        }
        if !check_child(runner.driver().items()) {
            for item in runner.driver().items() {
                match &item.kind {
                    ItemKind::Tool(t) => eprintln!("test tool {} input {} status {:?} output {}", t.name, t.input, t.status, t.output),
                    ItemKind::Notice { text, .. } | ItemKind::Assistant { text, .. } => eprintln!("{text}"),
                    _ => {}
                }
            }
        }
        assert!(sent && !runner.driver().state().running && check_child(runner.driver().items()),
            "no completed verify-check result in the live timeline");
        if let Some(process) = runner.release() { process.shutdown(Duration::from_secs(2)); }
        let stages = agent_core::StageLog::read_stages(&root.join("stages"));
        runner.driver_mut().restore(None, &stages);
        assert!(check_child(runner.driver().items()), "child metadata or result lost during replay");
    }

    #[test]
    fn stages_only_reviewed_contributions_and_turns_off_changed_hooks() {
        let rules = super::super::work_context::MEMBER;
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let staged = tempfile::tempdir().unwrap();
        let data = root.path();
        let plugin = package(data, "printf first");
        assert!(!plugin.claude.hooks_on);
        let destination = stage(&plugin, staged.path(), data, project.path(), true, rules).unwrap().unwrap();
        let (head, body) = agent_document(&destination.canonicalize().unwrap(), Path::new("agents/check.md")).unwrap();
        assert_eq!(head["tools"], "Read, Glob, Grep");
        assert!(body.contains(rules));
        let mut set = agent_core::ExtensionSet::default();
        set.gemini_home = Some(staged.path().join("gemini-home"));
        for provider in ["codex", "gemini"] {
            assert!(stage_role(provider, "check", &plugin.claude.agents[0], &plugin,
                staged.path(), data, project.path(), true, rules, &mut set).unwrap());
        }
        let profile = fs::read_to_string(staged.path().join("codex-agents/check.toml")).unwrap();
        assert!(profile.contains(rules) && profile.contains("read-only"));
        let role = fs::read_to_string(staged.path().join("gemini-home/.gemini/agents/check.md")).unwrap();
        assert!(role.contains(rules) && !role.contains("run_shell_command"));
        let manifest = || serde_json::from_str::<Value>(&fs::read_to_string(destination.join(".claude-plugin/plugin.json")).unwrap()).unwrap();
        assert!(manifest()["hooks"].is_null());
        set_hooks(data, &plugin, true).unwrap();
        let plugin = Library::load(data).unwrap().plugins.remove(0);
        stage(&plugin, staged.path(), data, project.path(), false, rules).unwrap();
        assert!(manifest()["hooks"]["PreToolUse"].is_array());
        assert!(manifest()["hooks"]["UserPromptSubmit"].is_null());
        let configs = opencode(&plugin, data, project.path(), rules).unwrap();
        assert!(configs[0].1["system"].as_str().unwrap().contains(rules));
        assert_eq!(configs[0].0, "team-review-check");
        assert_eq!(configs[0].1["permissions"][2]["effect"], "deny");
        assert_eq!(configs[0].1["permissions"][3]["effect"], "deny");
        let replaced = package(data, "printf changed");
        assert!(!replaced.claude.hooks_on);
        assert!(set_hooks(data, &plugin, true).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn hooks_can_block_warn_or_be_cancelled_without_sending() {
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let data = root.path();
        let cwd = project.path();
        let plugin = package(data, "cat >/dev/null; echo '选择分支' >&2; exit 2");
        let cancel = AtomicBool::new(false);
        let checked = run_hooks(data, cwd, &[plugin], "UserPromptSubmit", &json!({"prompt":"review"}), &cancel);
        assert_eq!(checked.blocked.unwrap().1, "选择分支");
        let plugin = package(data, "echo '检查失败' >&2; exit 1");
        let checked = run_hooks(data, cwd, &[plugin.clone()], "UserPromptSubmit", &json!({}), &cancel);
        assert_eq!(checked.warnings.len(), 1);
        assert!(checked.blocked.is_none());
        let joined = std::thread::scope(|scope| {
            let task = scope.spawn(|| run_command(data, cwd, &plugin, "sleep 20; touch should-not-exist", None, 30, &cancel));
            std::thread::sleep(Duration::from_millis(70));
            cancel.store(true, Ordering::Release);
            task.join().unwrap()
        });
        assert_eq!(joined.unwrap_err(), "已取消");
        assert!(!cwd.join("should-not-exist").exists());
    }
}
