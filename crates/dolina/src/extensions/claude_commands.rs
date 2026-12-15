use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use agent_core::AgentCommand;
use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Library, Plugin, PluginGrants, Result, err, valid_id};

const MAX_DOCUMENT_BYTES: usize = 64 * 1024;
const MAX_PROMPT_BYTES: usize = 32 * 1024;
const MAX_EXPANDED_BYTES: usize = 256 * 1024;
const MAX_COMMANDS: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Command {
    pub name: String,
    pub description: String,
    hint: Option<String>,
    file: PathBuf,
    #[serde(default)]
    pub inline: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
struct FrontMatter {
    description: Option<String>,
    argument_hint: Option<Arguments>,
    allowed_tools: Option<serde_yaml_ng::Value>,
    arguments: Arguments,
    user_invocable: Option<bool>,
    context: Option<String>,
    hooks: Option<serde_yaml_ng::Value>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Arguments {
    Words(String),
    List(Vec<String>),
}

impl Default for Arguments {
    fn default() -> Self {
        Self::List(vec![])
    }
}

impl Arguments {
    fn hint(&self) -> String {
        match self {
            Self::Words(hint) => compact_label(hint),
            Self::List(hints) => compact_label(&hints.join(" ")),
        }
    }

    fn names(&self) -> Vec<&str> {
        match self {
            Self::Words(words) => words.split_whitespace().collect(),
            Self::List(names) => names.iter().map(String::as_str).collect(),
        }
    }
}

static BRACKET_HINT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\[[^,\[\]\r\n]+\](?:[ \t]+\[[^,\[\]\r\n]+\])*$").expect("valid argument hint pattern")
});

fn parse_front_matter(yaml: &str) -> Result<FrontMatter> {
    // A hint like [system] [--source <path>] is display text, not a YAML
    // sequence. Preserve both optional groups instead of losing the suffix.
    let repaired = yaml.lines().map(|line| {
        match line.strip_prefix("argument-hint:").map(str::trim) {
            Some(hint) if BRACKET_HINT.is_match(hint) => {
                std::borrow::Cow::Owned(format!("argument-hint: {}", serde_json::Value::String(hint.into())))
            }
            _ => std::borrow::Cow::Borrowed(line),
        }
    }).collect::<Vec<_>>().join("\n");
    serde_yaml_ng::from_str(&repaired).map_err(err)
}

pub(super) fn package_path(root: &Path, path: &Path) -> Result<PathBuf> {
    use std::path::Component;
    if path
        .components()
        .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return Err("命令路径必须在插件包内".into());
    }
    let path = root.join(path).canonicalize().map_err(err)?;
    if path == root || !path.starts_with(root) {
        return Err("命令路径必须在插件包内".into());
    }
    Ok(path)
}

fn read_command(root: &Path, file: &Path) -> Result<(FrontMatter, String)> {
    let path = package_path(root, file)?;
    if !path.is_file() {
        return Err("命令来源不是文件".into());
    }
    let mut bytes = vec![];
    File::open(path)
        .map_err(err)?
        .take((MAX_DOCUMENT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(err)?;
    if bytes.len() > MAX_DOCUMENT_BYTES {
        return Err("命令文件超过 64 KiB".into());
    }
    let document = String::from_utf8(bytes).map_err(err)?;
    let document = document
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n");
    let (front, body) = if let Some(header) = document.strip_prefix("---\n") {
        let (yaml, body) = header
            .strip_prefix("---\n")
            .map(|body| ("", body))
            .or_else(|| header.split_once("\n---\n"))
            .ok_or("命令的 YAML 头部没有结束")?;
        let front = if yaml.trim().is_empty() {
            FrontMatter::default()
        } else {
            parse_front_matter(yaml)?
        };
        (front, body)
    } else {
        (FrontMatter::default(), document.as_str())
    };
    let body = body.trim();
    if body.is_empty() || body.len() > MAX_PROMPT_BYTES {
        return Err("命令正文为空或超过 32 KiB".into());
    }
    if front.user_invocable == Some(false) {
        return Err("命令禁止用户调用".into());
    }
    if front
        .context
        .as_deref()
        .is_some_and(|context| context != "inline")
        || front.hooks.is_some()
    {
        return Err("命令依赖独立上下文或钩子".into());
    }
    inline_commands(body)?;
    Ok((front, body.to_owned()))
}

pub(super) fn command_files(root: &Path, path: &Path) -> Result<Vec<PathBuf>> {
    let path = package_path(root, path)?;
    let markdown = |path: &Path| path.is_file() && path.extension().is_some_and(|ext| ext == "md");
    if path.is_file() {
        return if markdown(&path) {
            Ok(vec![path])
        } else {
            Err("命令文件必须是 Markdown".into())
        };
    }
    let mut files = vec![];
    for entry in fs::read_dir(path).map_err(err)? {
        let file = entry.map_err(err)?.path();
        if markdown(&file) {
            files.push(file);
        }
    }
    Ok(files)
}

fn compact_label(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|character| !character.is_control())
        .take(128)
        .collect()
}

pub(super) fn inspect(root: &Path, manifest: &Value, ignored: &mut Vec<String>) -> Vec<Command> {
    let mut sources = vec![];
    if root.join("commands").exists() {
        sources.push("commands");
    }
    match manifest.get("commands") {
        Some(Value::String(path)) => sources.push(path),
        Some(Value::Array(paths)) => {
            for path in paths {
                if let Some(path) = path.as_str() {
                    sources.push(path);
                } else {
                    ignored.push("Claude 命令路径必须是字符串".into());
                }
            }
        }
        None => {}
        _ => ignored.push("Claude commands 必须是路径或路径列表".into()),
    }
    let mut files = Vec::new();
    for source in sources {
        match command_files(root, Path::new(source)) {
            Ok(paths) => files.extend(paths),
            Err(error) => ignored.push(format!("Claude 命令 {source}：{error}")),
        }
    }
    files.sort();
    files.dedup();
    let mut commands = Vec::<Command>::new();
    for path in files {
        let Ok(file) = path.strip_prefix(root) else {
            continue;
        };
        let name = file
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        let result = if !valid_id(name) || name.bytes().any(|byte| byte.is_ascii_uppercase()) {
            Err("命令名称无效".into())
        } else if commands.iter().any(|command| command.name == name) {
            Err("命令名称重复".into())
        } else if commands.len() >= MAX_COMMANDS {
            Err("每个插件最多加载 32 个 Claude 命令".into())
        } else {
            read_command(root, file)
        };
        match result {
            Ok((front, body)) => {
                if front.allowed_tools.is_some() {
                    ignored.push(format!("Claude 命令 {name}：不沿用免询问的工具授权（allowed-tools）"));
                }
                commands.push(Command {
                    inline: inline_commands(&body).expect("validated command"),
                    name: name.into(),
                    description: front
                        .description
                        .as_deref()
                        .map(compact_label)
                        .filter(|description| !description.is_empty())
                        .unwrap_or_else(|| name.into()),
                    hint: front
                        .argument_hint
                        .as_ref()
                        .map(Arguments::hint)
                        .filter(|hint| !hint.is_empty()),
                    file: file.to_path_buf(),
                });
            }
            Err(error) => ignored.push(format!("Claude 命令 {}：{error}", file.display())),
        }
    }
    commands
}

fn active_commands<'a>(
    library: &'a Library,
    project: &'a Path,
    grants: &'a PluginGrants,
) -> impl Iterator<Item = (&'a Plugin, &'a Command)> {
    library
        .plugins
        .iter()
        .filter(|plugin| plugin.active(project, grants))
        .flat_map(|plugin| {
            plugin
                .claude_commands
                .iter()
                .map(move |command| (plugin, command))
        })
}

fn declared(library: &Library, name: &str) -> bool {
    library.plugins.iter().any(|plugin| {
        plugin
            .declarations
            .slash_commands
            .iter()
            .any(|entry| entry.name == name)
    })
}

pub(crate) fn entries(
    library: &Library,
    project: &Path,
    grants: &PluginGrants,
) -> Vec<AgentCommand> {
    let mut counts = std::collections::BTreeMap::new();
    for (_, command) in active_commands(library, project, grants) {
        *counts.entry(command.name.as_str()).or_insert(0) += 1;
    }
    active_commands(library, project, grants)
        .flat_map(|(plugin, command)| {
            let short =
                !declared(library, &command.name) && counts.get(command.name.as_str()) == Some(&1);
            let names = [
                Some(format!("{}:{}", plugin.id, command.name)),
                short.then(|| command.name.clone()),
            ];
            names.into_iter().flatten().map(|name| AgentCommand {
                name,
                description: command.description.clone(),
                hint: command
                    .hint
                    .clone()
                    .or_else(|| Some("可补充任务说明，确认后发送".into())),
            })
        })
        .collect()
}

pub(crate) fn lookup<'a>(
    library: &'a Library,
    project: &'a Path,
    grants: &'a PluginGrants,
    name: &str,
) -> Result<Option<(&'a Plugin, &'a Command)>> {
    if let Some((id, name)) = name.split_once(':') {
        let found = library
            .plugins
            .iter()
            .filter(|plugin| plugin.id == id)
            .find_map(|plugin| {
                plugin
                    .claude_commands
                    .iter()
                    .find(|command| command.name == name)
                    .map(|command| (plugin, command))
            });
        return match found {
            Some((plugin, _)) if !plugin.active(project, grants) => {
                Err("插件命令已停用或不在当前对话的范围内".into())
            }
            _ => Ok(found),
        };
    }
    if declared(library, name) {
        return Ok(None);
    }
    let mut matches =
        active_commands(library, project, grants).filter(|(_, command)| command.name == name);
    let first = matches.next();
    if matches.next().is_some() {
        return Err(format!("/{name} 有多个插件提供，请使用 /插件名:{name}"));
    }
    if first.is_none()
        && library.plugins.iter().any(|plugin| {
            plugin
                .claude_commands
                .iter()
                .any(|command| command.name == name)
        })
    {
        return Err("插件命令已停用或不在当前对话的范围内".into());
    }
    Ok(first)
}

const INLINE_PATTERN: &str = r"(?m:^```![ \t]*\n([\s\S]*?)^```[ \t]*$)|!`([^`\n]+)`";
static INLINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(INLINE_PATTERN).expect("valid inline command pattern"));

fn inline_commands(body: &str) -> Result<Vec<String>> {
    let mut commands = vec![];
    let mut last = 0;
    for captures in INLINE.captures_iter(body) {
        let matched = captures.get(0).unwrap();
        if body[last..matched.start()].contains("!`") || body[last..matched.start()].contains("```!") {
            return Err("预执行命令格式不受支持".into());
        }
        let command = captures.get(1).or_else(|| captures.get(2)).unwrap().as_str();
        if command.trim().is_empty() || command.len() > 8192 || commands.len() >= 16 {
            return Err("预执行命令为空、过长或超过 16 条".into());
        }
        commands.push(command.to_owned());
        last = matched.end();
    }
    if body[last..].contains("!`") || body[last..].contains("```!") {
        return Err("预执行命令格式不受支持".into());
    }
    Ok(commands)
}

static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(\\*)\$(?:\{{(CLAUDE_PLUGIN_ROOT|CLAUDE_PLUGIN_DATA|CLAUDE_PROJECT_DIR)\}}|ARGUMENTS\[([0-9]+)\]|([A-Za-z_][A-Za-z0-9_-]*|[0-9]+))|{INLINE_PATTERN}")).expect("valid Claude argument pattern")
});

pub(crate) fn expand(
    root: &Path,
    project: &Path,
    plugin: &Plugin,
    command: &Command,
    args: &str,
) -> Result<String> {
    expand_with_output(root, project, plugin, command, args, &[])
}

pub(crate) fn expand_with_output(
    root: &Path, project: &Path, plugin: &Plugin, command: &Command, args: &str, output: &[String],
) -> Result<String> {
    let snapshot = plugin.dir.canonicalize().map_err(err)?;
    let (front, body) = read_command(&snapshot, &command.file)?;
    if inline_commands(&body)? != command.inline || output.len() != command.inline.len() {
        return Err("请从输入框发送已确认的本机命令".into());
    }
    let mut output = output.iter();
    let names = front.arguments.names();
    let (body_args, _) = crate::attachments::split(args);
    let attachments = &args[body_args.len()..];
    let args = body_args.trim();
    let positional = shell_words::split(args);
    let mut consumed = false;
    let mut invalid_quoting = false;
    let data = root.join("plugins").join(&plugin.id).join("data");
    let mut uses_data = false;
    let mut substitute = |captures: &Captures<'_>| {
        let original = &captures[0];
        let slashes = &captures[1];
        if let Some(path_var) = captures.get(2) {
            let path = match path_var.as_str() {
                "CLAUDE_PLUGIN_ROOT" => snapshot.as_path(),
                "CLAUDE_PLUGIN_DATA" => {
                    uses_data = true;
                    &data
                }
                _ => project,
            };
            return format!("{slashes}{}", path.display());
        }
        let token = captures.get(4).map_or("", |capture| capture.as_str());
        let named = names.iter().position(|name| *name == token);
        let index = captures
            .get(3)
            .map_or(token, |value| value.as_str())
            .parse::<usize>()
            .ok();
        if token != "ARGUMENTS" && named.is_none() && index.is_none() {
            return original.to_owned();
        }
        if slashes.len() == 1 {
            return original[1..].to_owned();
        }
        if token == "ARGUMENTS" {
            consumed = true;
            return format!("{slashes}{args}");
        }
        let Ok(positional) = &positional else {
            invalid_quoting = true;
            return original.to_owned();
        };
        match named
            .or(index)
            .and_then(|position| positional.get(position))
        {
            Some(value) => {
                consumed = true;
                format!("{slashes}{value}")
            }
            None if named.is_some() => {
                consumed = true;
                slashes.to_owned()
            }
            None => original.to_owned(),
        }
    };
    let mut rendered = String::with_capacity(body.len());
    let mut end = 0;
    for captures in PLACEHOLDER.captures_iter(&body) {
        let matched = captures.get(0).expect("placeholder always matches");
        let replacement = if captures.get(5).is_some() || captures.get(6).is_some() {
            output.next().expect("reviewed command output").clone()
        } else {
            substitute(&captures)
        };
        if rendered.len() + matched.start() - end + replacement.len() > MAX_EXPANDED_BYTES {
            return Err("展开后的插件命令超过 256 KiB".into());
        }
        rendered.push_str(&body[end..matched.start()]);
        rendered.push_str(&replacement);
        end = matched.end();
    }
    rendered.push_str(&body[end..]);
    if invalid_quoting {
        return Err("插件命令参数的引号未闭合".into());
    }
    if !args.is_empty() && !consumed {
        rendered.push_str("\n\n");
        rendered.push_str(args);
    }
    if rendered.len() > MAX_EXPANDED_BYTES {
        return Err("展开后的插件命令超过 256 KiB".into());
    }
    if uses_data {
        fs::create_dir_all(data).map_err(err)?;
    }
    rendered.push_str(attachments);
    Ok(rendered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::{PluginScope, catalog};
    use crate::plugins::declarative::{resolve_slash, slash_entries, slash_owner};
    use serde_json::json;

    fn package(id: &str, files: &[(&str, &str)]) -> tempfile::TempDir {
        let package = tempfile::tempdir().unwrap();
        let root = package.path();
        fs::create_dir(root.join(".claude-plugin")).unwrap();
        fs::write(
            root.join(".claude-plugin/plugin.json"),
            json!({"name": id, "commands": ["./extras/summarize.md", "../escaped.md"]}).to_string(),
        )
        .unwrap();
        for (file, contents) in files {
            let file = root.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, contents).unwrap();
        }
        package
    }

    #[test]
    fn commands_install_and_expand_once_from_the_snapshot() {
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let package = package(
            "team-review",
            &[
                (
                    "commands/clean_gone.md",
                    "---\r\ndescription: >-\r\n  Review deleted branches\r\nargument-hint: '[branch]'\r\narguments: [branch, base]\r\n---\r\n$branch | $ARGUMENTS[1] | $0 | \\$0 | $2 | $ARGUMENTS",
                ),
                ("commands/script.md", "Context: !\x60printf sample\x60"),
                (
                    "commands/fenced.md",
                    "\x60\x60\x60!\nprintf sample\n\x60\x60\x60",
                ),
                (
                    "commands/hidden.md",
                    "---\nuser-invocable: false\n---\nHidden",
                ),
                ("extras/summarize.md", "Read ${CLAUDE_PLUGIN_ROOT}/notes.md"),
            ],
        );
        let draft = catalog::read_plugin(package.path()).unwrap();
        assert_eq!(draft.plugin.claude_commands.len(), 4);
        assert!(
            draft
                .ignored
                .iter()
                .any(|message| message.contains("../escaped.md"))
        );
        catalog::install_plugin(root.path(), draft).unwrap();
        drop(package);

        let grants = PluginGrants::new();
        let entries = slash_entries(root.path(), project.path(), &grants);
        assert!(
            entries
                .iter()
                .any(|entry| entry.name == "team-review:clean_gone"
                    && entry.hint.as_deref() == Some("[branch]"))
        );
        assert!(entries.iter().any(|entry| entry.name == "clean_gone"));
        let resolve = |name, args| resolve_slash(root.path(), project.path(), &grants, name, args);
        assert_eq!(
            resolve("team-review:clean_gone", r#" "$ARGUMENTS topic" main "#)
                .unwrap()
                .unwrap(),
            r#"$ARGUMENTS topic | main | $ARGUMENTS topic | $0 | $2 | "$ARGUMENTS topic" main"#,
        );
        let snapshot = Library::load(root.path())
            .unwrap()
            .plugins
            .remove(0)
            .dir
            .canonicalize()
            .unwrap();
        assert_eq!(
            resolve("summarize", "today").unwrap().unwrap(),
            format!("Read {}/notes.md\n\ntoday", snapshot.display())
        );
        assert!(resolve("team-review:script", "").is_err());
        let library = Library::load(root.path()).unwrap();
        let (plugin, command) = lookup(&library, project.path(), &grants, "team-review:script").unwrap().unwrap();
        assert_eq!(command.inline, ["printf sample"]);
        assert_eq!(expand_with_output(root.path(), project.path(), plugin, command, "main", &["$ARGUMENTS".into()]).unwrap(),
            "Context: $ARGUMENTS\n\nmain");
    }

    #[test]
    fn short_names_follow_scope_and_namespaced_commands_survive_collisions() {
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        for name in ["alpha", "beta"] {
            let source = package(name, &[("commands/review.md", name)]);
            catalog::install_plugin(root.path(), catalog::read_plugin(source.path()).unwrap())
                .unwrap();
        }
        let grants = PluginGrants::new();
        let entries = || slash_entries(root.path(), project.path(), &grants);
        let resolve = |name| resolve_slash(root.path(), project.path(), &grants, name, "");
        assert!(entries().iter().all(|entry| entry.name != "review"));
        assert!(resolve("review").is_err());
        assert_eq!(resolve("alpha:review").unwrap().as_deref(), Some("alpha"));
        Library::update(root.path(), |library| {
            library
                .plugins
                .iter_mut()
                .find(|plugin| plugin.id == "beta")
                .unwrap()
                .scope = PluginScope::Manual;
            Ok(())
        })
        .unwrap();
        assert_eq!(
            slash_owner(root.path(), project.path(), &grants, "review").as_deref(),
            Some("alpha")
        );
        assert!(resolve("beta:review").is_err());
        let alpha = Library::load(root.path())
            .unwrap()
            .plugins
            .into_iter()
            .find(|plugin| plugin.id == "alpha")
            .unwrap();
        catalog::uninstall_plugin(root.path(), &alpha).unwrap();
        assert!(entries().is_empty());
        assert!(resolve("review").is_err());
    }
}
