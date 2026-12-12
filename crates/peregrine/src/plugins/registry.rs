use serde::Deserialize;

use crate::extensions::Result;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub(super) enum Execution {
    Data,
    Declarative,
    Worker,
    Native,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Bundled {
    Skills,
    McpServers,
    KnowledgeBases,
    Commands,
    Keybindings,
    Settings,
    SlashCommands,
    Menus,
    Agents,
    Models,
}

impl Bundled {
    fn name(self) -> &'static str {
        match self {
            Self::Skills => "skills",
            Self::McpServers => "mcpServers",
            Self::KnowledgeBases => "knowledgeBases",
            Self::Commands => "commands",
            Self::Keybindings => "keybindings",
            Self::Settings => "settings",
            Self::SlashCommands => "slashCommands",
            Self::Menus => "menus",
            Self::Agents => "agents",
            Self::Models => "models",
        }
    }
}

#[cfg(test)]
pub(super) enum Native {
    AgentContext,
    ComposerActions,
    BackgroundTasks,
    PromptBefore,
    TurnEnd,
    SessionArchive,
}

#[cfg(test)]
impl Native {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::AgentContext => "agentContext",
            Self::ComposerActions => "composerActions",
            Self::BackgroundTasks => "backgroundTasks",
            Self::PromptBefore => "prompt.before",
            Self::TurnEnd => "turn.end",
            Self::SessionArchive => "session.archive",
        }
    }
}

#[cfg(test)]
const SCHEMA: &str = include_str!("../../../../docs/schemas/peregrine-plugin-v1.json");

const RESERVED: &[&str] = &[
    "agentContext", "backgroundTasks", "composerActions",
    "settingsPages", "hooks", "contextProviders", "mentions",
    "sidebarPanels", "statusBarItems", "messageBlocks", "taskSources",
    "fileViewers", "approvalPolicies", "themes", "iconThemes", "languagePacks", "subagents",
];

/// B-6 points live in a Worker's own manifest (`contributes` of Worker API ^1.7).
const WORKER_POINTS: &[&str] = &["commitMessage", "reviewProviders", "handoffTargets", "automationActions", "automationTriggers"];

pub(super) fn bundled(name: &str, execution: Execution) -> Result<Bundled> {
    let point = [Bundled::Skills, Bundled::McpServers, Bundled::KnowledgeBases, Bundled::Commands,
        Bundled::Keybindings, Bundled::Settings, Bundled::SlashCommands, Bundled::Menus,
        Bundled::Agents, Bundled::Models]
        .into_iter()
        .find(|point| point.name() == name)
        .ok_or_else(|| {
            if WORKER_POINTS.contains(&name) {
                format!("扩展点 {name} 由 Worker 插件声明：Worker API ^1.7 的清单 contributes")
            } else if RESERVED.contains(&name) {
                format!("扩展点 {name} 尚未向第三方开放")
            } else {
                format!("未知扩展点：{name}")
            }
        })?;
    if execution < Execution::Declarative {
        return Err(format!("扩展点 {name} 需要 declarative 档位"));
    }
    Ok(point)
}

pub(super) fn compatible(range: &str) -> bool {
    let Some(version) = range.strip_prefix('^') else {
        return false;
    };
    let mut parts = version.split('.').map(str::parse::<u32>);
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Ok(major)), None, None) => major == super::API.0,
        (Some(Ok(major)), Some(Ok(minor)), None) => major == super::API.0 && minor <= super::API.1,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_schema_only_lists_supported_contributions() {
        let schema: serde_json::Value = serde_json::from_str(SCHEMA).unwrap();
        let fields = schema.pointer("/properties/contributes/properties").unwrap().as_object().unwrap();
        assert_eq!(fields.len(), 10);
        for name in fields.keys() {
            assert!(bundled(name, Execution::Declarative).is_ok());
            assert!(bundled(name, Execution::Data).is_err());
        }
        for name in RESERVED {
            assert!(!fields.contains_key(*name));
            assert!(bundled(name, Execution::Declarative).unwrap_err().contains("尚未"));
        }
        for name in WORKER_POINTS {
            assert!(!fields.contains_key(*name));
            assert!(bundled(name, Execution::Declarative).unwrap_err().contains("Worker API ^1.7"));
        }
        assert!(bundled("pages", Execution::Declarative).unwrap_err().contains("未知"));
    }
}
