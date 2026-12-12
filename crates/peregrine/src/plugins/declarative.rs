use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use agent_core::AgentCommand;

use crate::extensions::{self, Library, Plugin, PluginGrants, Result, valid_id};
use crate::extensions::claude_commands;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Contributions {
    #[serde(default)]
    pub commands: Vec<Command>,
    #[serde(default)]
    pub keybindings: Vec<Keybinding>,
    #[serde(default)]
    pub settings: Vec<Setting>,
    #[serde(default)]
    pub slash_commands: Vec<SlashCommand>,
    #[serde(default)]
    pub menus: Vec<Menu>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<PluginAgent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<PluginModel>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum MenuLocation { Composer, Session, Project, Message, Toolbar }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum AgentProtocol { Acp }

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum AgentModeKind { Ask, AcceptEdits, Bypass }

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AgentMode {
    pub mode: AgentModeKind,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PluginAgent {
    pub id: String,
    pub name: String,
    pub protocol: AgentProtocol,
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<AgentMode>,
}

impl PluginAgent {
    pub(crate) fn mark(&self) -> String {
        self.mark.clone().or_else(|| self.name.chars().next().map(String::from)).unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) enum PresetApi {
    #[serde(rename = "openai-completions")]
    Completions,
    #[serde(rename = "openai-responses")]
    Responses,
    #[serde(rename = "anthropic-messages")]
    Anthropic,
    #[serde(rename = "google-generative-ai")]
    Google,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PresetModel {
    pub id: String,
    pub name: String,
    pub context_window: u64,
    pub max_tokens: u64,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub image: bool,
}

/// A provider preset: shown in the add-provider dialog, saved only by the user.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PluginModel {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub api: PresetApi,
    #[serde(default = "yes")]
    pub key_required: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<PresetModel>,
}

fn yes() -> bool { true }

pub(crate) const BUILTIN_AGENT_IDS: [&str; 5] = ["pi", "codex", "opencode", "claude", "gemini"];

fn bare_command(command: &str) -> bool {
    !command.is_empty() && command.len() <= 64
        && command.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && !command.starts_with('.')
}

fn preset_url(url: &str) -> bool {
    if url.len() > 512 || url.chars().any(|ch| ch.is_control() || ch.is_whitespace()) { return false; }
    let (secure, rest) = match url.split_once("://") {
        Some(("https", rest)) => (true, rest),
        Some(("http", rest)) => (false, rest),
        _ => return false,
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') { return false; }
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split_once(']').map_or("", |(host, _)| host)
    } else {
        authority.rsplit_once(':').map_or(authority, |(host, _)| host)
    };
    !host.is_empty() && (secure || matches!(host, "127.0.0.1" | "localhost" | "::1"))
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Menu {
    pub location: MenuLocation,
    pub command: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Command {
    pub id: String,
    pub title: String,
    pub slash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Keybinding {
    pub command: String,
    pub key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Choice {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Setting {
    pub key: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub default: String,
    pub choices: Vec<Choice>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SlashCommand {
    pub name: String,
    pub description: String,
    pub prompt: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommandTarget {
    pub plugin: String,
    pub snapshot: PathBuf,
    pub command: String,
}

#[derive(Clone)]
pub(crate) struct CommandRow {
    pub target: CommandTarget,
    pub title: String,
    pub source: String,
    pub alias: String,
    pub key: Option<char>,
}

pub(crate) type Values = BTreeMap<String, String>;

fn label(value: &str) -> bool {
    !value.trim().is_empty() && value.chars().count() <= 128 && !value.chars().any(char::is_control)
}

fn alias(value: &str) -> bool {
    valid_id(value) && value.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn key_letter(key: &str) -> Option<char> {
    let raw = key.strip_prefix("mod-shift-")?;
    (raw.len() == 1 && raw.as_bytes()[0].is_ascii_lowercase() && raw != "o")
        .then(|| char::from(raw.as_bytes()[0]))
}

impl Contributions {
    pub(crate) fn is_empty(&self) -> bool {
        self.commands.is_empty() && self.keybindings.is_empty() && self.settings.is_empty()
            && self.slash_commands.is_empty() && self.menus.is_empty()
            && self.agents.is_empty() && self.models.is_empty()
    }

    pub(crate) fn validate(&self) -> Result<()> {
        let mut setting_ids = BTreeSet::new();
        for setting in &self.settings {
            if !valid_id(&setting.key) || !label(&setting.title)
                || !setting_ids.insert(setting.key.as_str())
                || !(1..=16).contains(&setting.choices.len())
                || setting.description.chars().count() > 300
                || setting.description.chars().any(char::is_control)
            {
                return Err(format!("插件设置项格式无效或重复：{}", setting.key));
            }
            let mut values = BTreeSet::new();
            for choice in &setting.choices {
                if !valid_id(&choice.value) || !label(&choice.label) || !values.insert(choice.value.as_str()) {
                    return Err(format!("插件设置选项格式无效或重复：{}", setting.key));
                }
            }
            if !values.contains(setting.default.as_str()) {
                return Err(format!("插件默认值不在选项中：{}", setting.key));
            }
        }
        let mut slash_names = BTreeSet::new();
        for slash in &self.slash_commands {
            if !alias(&slash.name) || !label(&slash.description) || !slash_names.insert(slash.name.as_str())
                || slash.prompt.trim().is_empty() || slash.prompt.len() > 8 * 1024
                || slash.prompt.chars().any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
            {
                return Err(format!("插件斜杠命令格式无效或重复：{}", slash.name));
            }
            render_prompt(&slash.prompt, &self.settings, &Values::new())?;
        }
        let mut commands = BTreeSet::new();
        for command in &self.commands {
            if !valid_id(&command.id) || !label(&command.title) || !commands.insert(command.id.as_str())
                || !slash_names.contains(command.slash.as_str())
            {
                return Err(format!("插件命令无效、重复或缺少对应的斜杠命令：{}", command.id));
            }
        }
        let mut bound_commands = BTreeSet::new();
        let mut keys = BTreeSet::new();
        for binding in &self.keybindings {
            if key_letter(&binding.key).is_none() || !commands.contains(binding.command.as_str())
                || !bound_commands.insert(binding.command.as_str()) || !keys.insert(binding.key.as_str())
            {
                return Err(format!("插件快捷键无效、重复或缺少对应命令：{}", binding.key));
            }
        }
        let mut entries = BTreeSet::new();
        for menu in &self.menus {
            if !commands.contains(menu.command.as_str()) || !entries.insert((menu.location, menu.command.as_str())) {
                return Err(format!("插件菜单重复或缺少对应命令：{}", menu.command));
            }
        }
        if self.menus.len() > 32 {
            return Err("菜单最多支持 32 项".into());
        }
        if [self.commands.len(), self.settings.len(), self.slash_commands.len()].into_iter().any(|len| len > 32) {
            return Err("每种声明式贡献最多支持 32 项".into());
        }
        let mut agent_ids = BTreeSet::new();
        for agent in &self.agents {
            let mut modes = BTreeSet::new();
            if !valid_id(&agent.id) || !label(&agent.name) || !agent_ids.insert(agent.id.as_str())
                || BUILTIN_AGENT_IDS.contains(&agent.id.as_str())
                || !bare_command(&agent.command)
                || agent.args.len() > 16
                || agent.args.iter().any(|arg| arg.len() > 256 || arg.chars().any(char::is_control))
                || agent.mark.as_ref().is_some_and(|mark| mark.chars().count() != 1 || mark.chars().any(char::is_control))
                || agent.modes.iter().any(|mode| !modes.insert(mode.mode) || !label(&mode.value))
            {
                return Err(format!("插件 Agent 格式无效或重复：{}", agent.id));
            }
        }
        if self.agents.len() > 8 {
            return Err("每个插件最多声明 8 个 Agent".into());
        }
        let mut preset_ids = BTreeSet::new();
        for preset in &self.models {
            let mut model_ids = BTreeSet::new();
            if !valid_id(&preset.id) || !label(&preset.name) || !preset_ids.insert(preset.id.as_str())
                || !preset_url(&preset.base_url) || preset.models.len() > 64
                || preset.models.iter().any(|model| model.id.trim().is_empty() || model.id.len() > 128
                    || model.id.chars().any(char::is_control) || !label(&model.name) || !model_ids.insert(model.id.as_str()))
            {
                return Err(format!("插件服务商预设格式无效或重复：{}", preset.id));
            }
        }
        if self.models.len() > 8 {
            return Err("每个插件最多声明 8 个服务商预设".into());
        }
        Ok(())
    }

    pub(crate) fn values(&self, stored: Option<&Values>) -> Values {
        self.settings.iter().map(|setting| {
            let value = stored.and_then(|values| values.get(&setting.key))
                .filter(|value| setting.choices.iter().any(|choice| choice.value == **value))
                .unwrap_or(&setting.default);
            (setting.key.clone(), value.clone())
        }).collect()
    }
}

fn render_prompt(prompt: &str, settings: &[Setting], values: &Values) -> Result<String> {
    let mut output = String::new();
    let mut rest = prompt;
    while let Some((prefix, placeholder)) = rest.split_once("${") {
        output.push_str(prefix);
        let (variable, tail) = placeholder.split_once('}').ok_or("插件提示词占位符未关闭")?;
        let setting = variable.strip_prefix("settings.").and_then(|key| settings.iter().find(|setting| setting.key == key))
            .ok_or_else(|| format!("未知的插件设置占位符：{variable}"))?;
        let value = values.get(&setting.key).unwrap_or(&setting.default);
        let choice = setting.choices.iter().find(|choice| &choice.value == value).ok_or("插件设置值不合法")?;
        output.push_str(&choice.label);
        rest = tail;
    }
    output.push_str(rest);
    Ok(output)
}

fn active<'a>(library: &'a Library, project: &'a Path, grants: &'a PluginGrants) -> impl Iterator<Item = &'a Plugin> {
    library.plugins.iter().filter(|plugin| plugin.active(project, grants))
}

pub(crate) fn commands(root: &Path, project: &Path, grants: &PluginGrants) -> Vec<CommandRow> {
    command_rows(root, project, grants, None)
}

fn command_rows(root: &Path, project: &Path, grants: &PluginGrants, location: Option<MenuLocation>) -> Vec<CommandRow> {
    let Ok(library) = Library::load(root) else { return vec![]; };
    let project = extensions::canonical(project);
    let mut rows: Vec<_> = active(&library, &project, grants).flat_map(|plugin| {
        plugin.declarations.commands.iter().filter(move |command| location.is_none_or(|place| {
            plugin.declarations.menus.iter().any(|menu| menu.location == place && menu.command == command.id)
        })).map(move |command| CommandRow {
            target: CommandTarget { plugin: plugin.id.clone(), snapshot: plugin.dir.clone(), command: command.id.clone() },
            title: command.title.clone(),
            source: plugin.name.clone(),
            alias: command.slash.clone(),
            key: plugin.declarations.keybindings.iter().find(|binding| binding.command == command.id).and_then(|binding| key_letter(&binding.key)),
        })
    }).collect();
    let mut seen = BTreeMap::<char, usize>::new();
    for key in rows.iter().filter_map(|row| row.key) {
        *seen.entry(key).or_default() += 1;
    }
    for row in &mut rows {
        row.key = row.key.filter(|key| seen.get(key) == Some(&1));
    }
    rows
}

pub(crate) fn menu_rows(session: &crate::session::Session, place: MenuLocation, cx: &gpui_kit::App) -> Vec<CommandRow> {
    if session.group.is_some() || session.link.is_some() || session.archived() {
        return vec![];
    }
    command_rows(&extensions::root(), session.project(), &session.extension_overrides.plugin_on, Some(place))
        .into_iter().filter(|row| !crate::slash::native(session, &row.alias, cx)).take(8).collect()
}

pub(crate) fn menu_subtitle(row: &CommandRow) -> String {
    format!("{} · 填入草稿，不自动发送", row.source)
}

pub(crate) fn command_slash(root: &Path, project: &Path, grants: &PluginGrants, target: &CommandTarget) -> Option<SlashCommand> {
    let library = Library::load(root).ok()?;
    let project = extensions::canonical(project);
    let plugin = active(&library, &project, grants).find(|plugin| plugin.id == target.plugin && plugin.dir == target.snapshot)?;
    let command = plugin.declarations.commands.iter().find(|command| command.id == target.command)?;
    plugin.declarations.slash_commands.iter().find(|entry| entry.name == command.slash).cloned()
}

const MANUAL_SKILL_PREFIX: &str = "skill:pg-";

/// Built-in manual skills and plugin prompts expose one host slash surface.
/// Skills keep their reserved names and never become automatically injected.
pub(crate) fn slash_entries(root: &Path, project: &Path, grants: &PluginGrants) -> Vec<AgentCommand> {
    let mut entries: Vec<_> = extensions::manual_skills(root, project, grants).into_iter().map(|skill| AgentCommand {
        name: format!("{MANUAL_SKILL_PREFIX}{}", skill.id), description: skill.description,
        hint: Some("输入要用这个技能做的任务".into()),
    }).collect();
    if let Ok(library) = Library::load(root) {
        let project = extensions::canonical(project);
        entries.extend(active(&library, &project, grants).flat_map(|plugin| &plugin.declarations.slash_commands).map(|item| AgentCommand {
            name: item.name.clone(), description: item.description.clone(), hint: Some("可补充任务说明，确认后发送".into()),
        }));
        entries.extend(claude_commands::entries(&library, &project, grants));
    }
    entries
}

pub(crate) fn resolve_slash(root: &Path, project: &Path, grants: &PluginGrants, name: &str, args: &str) -> Result<Option<String>> {
    if let Some(skill) = name.strip_prefix(MANUAL_SKILL_PREFIX) {
        let item = extensions::manual_skills(root, project, grants).into_iter().find(|item| item.id == skill)
            .ok_or("这个 Peregrine 技能已停用或不在当前项目的范围内")?;
        let path = serde_json::to_string(&item.dir.join("SKILL.md")).map_err(extensions::err)?;
        return Ok(Some(format!("Use this user-selected skill. Read the SKILL.md at this JSON-encoded path first: {path}\n\n{}", args.trim())));
    }
    if !valid_id(name) && !name.split_once(':').is_some_and(|(plugin, command)| valid_id(plugin) && valid_id(command)) {
        return Ok(None);
    }
    expand(root, project, grants, name, args)
}

pub(crate) fn is_manual_skill(name: &str) -> bool {
    name.starts_with(MANUAL_SKILL_PREFIX)
}

pub(crate) fn slash_owner(root: &Path, project: &Path, grants: &PluginGrants, name: &str) -> Option<String> {
    let library = Library::load(root).ok()?;
    let project = extensions::canonical(project);
    active(&library, &project, grants).find(|plugin| {
        plugin.declarations.slash_commands.iter().any(|command| command.name == name)
    }).or_else(|| claude_commands::lookup(&library, &project, grants, name).ok().flatten().map(|(plugin, _)| plugin))
        .map(|plugin| plugin.id.clone())
}

pub(crate) fn expand(root: &Path, project: &Path, grants: &PluginGrants, name: &str, args: &str) -> Result<Option<String>> {
    let library = Library::load(root)?;
    let project = extensions::canonical(project);
    let Some((plugin, slash)) = library.plugins.iter().find_map(|plugin| {
        plugin.declarations.slash_commands.iter().find(|command| command.name == name).map(|command| (plugin, command))
    }) else {
        return claude_commands::lookup(&library, &project, grants, name)?
            .map(|(plugin, command)| claude_commands::expand(root, &project, plugin, command, args))
            .transpose();
    };
    if !plugin.active(&project, grants) { return Err(format!("插件命令 /{name} 已停用或不在当前对话的范围内")); }
    let values = plugin.declarations.values(library.plugin_settings.get(&plugin.id));
    let mut prompt = render_prompt(&slash.prompt, &plugin.declarations.settings, &values)?;
    if !args.trim().is_empty() {
        prompt.push_str("\n\n");
        prompt.push_str(args.trim());
    }
    Ok(Some(prompt))
}

pub(crate) fn save_settings(root: &Path, id: &str, snapshot: &Path, values: &Values) -> Result<()> {
    Library::update(root, |library| {
        let plugin = library.plugins.iter().find(|plugin| plugin.id == id && plugin.dir == snapshot)
            .ok_or("插件已卸载或版本已变化，请重新打开插件设置")?;
        if plugin.declarations.settings.is_empty() || plugin.declarations.values(Some(values)) != *values {
            return Err("插件设置不再有效，请重新打开插件设置".into());
        }
        library.plugin_settings.insert(id.to_owned(), values.clone());
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::{Scope, catalog};

    #[test]
    fn manual_skill_uses_host_slash_registry_and_checks_project_at_send() {
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let skill = tempfile::tempdir().unwrap();
        std::fs::write(skill.path().join("SKILL.md"),
            "---\nname: checklist\ndescription: Prepare release\ndisable-model-invocation: true\n---\nManual.").unwrap();
        catalog::add_skill(data.path(), skill.path(), false, Scope::Project {
            root: project.path().canonicalize().unwrap(),
        }).unwrap();
        let grants = PluginGrants::new();
        let names = slash_entries(data.path(), project.path(), &grants);
        assert_eq!(names[0].name, "skill:pg-checklist");
        let prompt = resolve_slash(data.path(), project.path(), &grants, &names[0].name, "QA").unwrap().unwrap();
        assert!(prompt.contains("SKILL.md") && prompt.ends_with("QA"));
        assert!(slash_entries(data.path(), other.path(), &grants).is_empty());
        assert!(resolve_slash(data.path(), other.path(), &grants, &names[0].name, "QA").is_err());
    }
}
