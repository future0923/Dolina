//! User-created rules for one reviewed write tool in one ordinary chat project.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{Library, Mcp, Result, Transport, canonical};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Rule {
    pub project: PathBuf,
    pub server: String,
    pub tool: String,
    service: String,
    descriptor: String,
    /// When the user approved it, in Unix milliseconds. Zero for rules saved before this was kept.
    #[serde(default)]
    pub approved_at: u64,
    /// Calls it has let through, including the one the user approved it on.
    #[serde(default)]
    pub uses: u64,
}

/// Two rules are the same approval when they cover the same tool, service and project;
/// when and how often it was used does not matter.
impl PartialEq for Rule {
    fn eq(&self, other: &Self) -> bool {
        self.project == other.project
            && self.server == other.server
            && self.tool == other.tool
            && self.service == other.service
            && self.descriptor == other.descriptor
    }
}

impl Eq for Rule {}

fn fingerprint(value: &Value) -> String {
    fn ordered(value: &Value) -> Value {
        match value {
            Value::Array(items) => Value::Array(items.iter().map(ordered).collect()),
            Value::Object(fields) => {
                let fields = fields.iter().collect::<std::collections::BTreeMap<_, _>>();
                Value::Object(
                    fields
                        .into_iter()
                        .map(|(key, value)| (key.clone(), ordered(value)))
                        .collect(),
                )
            }
            other => other.clone(),
        }
    }
    format!(
        "{:x}",
        Sha256::digest(ordered(value).to_string().as_bytes())
    )
}

fn identity(server: &Mcp) -> Option<String> {
    // Keep the first release away from shared/plugin tools and remote account
    // bindings. Their ability to write still requires an individual approval.
    if server.owner.is_some()
        || server.secret_name.is_some()
        || !matches!(server.transport, Transport::Stdio { .. })
    {
        return None;
    }
    serde_json::to_value((
        &server.name,
        &server.transport,
        &server.scope,
        server.per_session,
    ))
    .ok()
    .map(|value| fingerprint(&value))
}

impl Rule {
    pub(super) fn for_tool(project: &Path, server: &Mcp, descriptor: &Value) -> Option<Self> {
        if descriptor["annotations"]["readOnlyHint"] == true
            || !project.is_dir()
            || crate::store::is_chat_dir(project)
        {
            return None;
        }
        let rule = Self {
            project: canonical(project),
            server: server.name.clone(),
            service: identity(server)?,
            tool: descriptor["name"].as_str()?.to_owned(),
            descriptor: fingerprint(descriptor),
            approved_at: 0,
            uses: 0,
        };
        (!rule.tool.is_empty() && rule.applies_to(server)).then_some(rule)
    }

    fn applies_to(&self, server: &Mcp) -> bool {
        server.name == self.server
            && server.on
            && server.ask_writes
            && server.scope.includes(&self.project)
            && !server.blocked.contains(&self.tool)
            && server
                .allowed
                .as_ref()
                .is_some_and(|list| list.contains(&self.tool))
            && identity(server).is_some_and(|identity| identity == self.service)
    }

    #[cfg(test)]
    pub(crate) fn fixture(project: &Path, server: &Mcp, tool: &str) -> Self {
        Self::for_tool(project, server, &serde_json::json!({"name": tool})).expect("a reviewed write tool")
    }

    pub(crate) fn store(&self, root: &Path) -> Result<()> {
        Library::update(root, |library| {
            if !library.mcp.iter().any(|server| self.applies_to(server)) {
                return Err("服务设置已变化，未保存项目批准".into());
            }
            library.mcp_write_rules.retain(|old| {
                old.project != self.project || old.server != self.server || old.tool != self.tool
            });
            if library.mcp_write_rules.len() >= 500 {
                return Err("项目批准规则已达到上限".into());
            }
            library.mcp_write_rules.push(Self { approved_at: agent_core::now_ms(), uses: 1, ..self.clone() });
            Ok(())
        })
    }

    /// Count a call the rule let through without asking.
    pub(super) fn used(&self, root: &Path) -> Result<()> {
        Library::update(root, |library| {
            if let Some(rule) = library.mcp_write_rules.iter_mut().find(|rule| **rule == *self) {
                rule.uses = rule.uses.saturating_add(1);
            }
            Ok(())
        })
    }

    pub(super) fn active(&self, root: &Path) -> Result<bool> {
        let library = Library::load(root)?;
        Ok(library.mcp_write_rules.contains(self)
            && library.mcp.iter().any(|server| self.applies_to(server)))
    }

    pub(crate) fn revoke(&self, root: &Path) -> Result<()> {
        Library::update(root, |library| {
            library.mcp_write_rules.retain(|rule| rule != self);
            Ok(())
        })
    }
}

pub(super) fn prune(library: &mut Library) {
    library
        .mcp_write_rules
        .retain(|rule| library.mcp.iter().any(|server| rule.applies_to(server)));
}
