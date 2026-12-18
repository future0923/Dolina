use std::fs;
use std::path::{Path, PathBuf};

use agent_core::ConversationId;

use super::{Library, Overrides, PluginScope, Result, err, write_private};

const FILE: &str = "extension-overrides.json";
const LIMIT: u64 = 256 * 1024;

pub(crate) fn path(id: ConversationId) -> PathBuf {
    crate::host::data_dir().join("conversations").join(id.to_string()).join(FILE)
}

/// The conversation's saved choices, minus grants whose plugin or service has since changed.
pub(crate) fn load(id: ConversationId) -> Overrides {
    read(&path(id), &super::root())
}

pub(crate) fn save(id: ConversationId, overrides: &Overrides) -> Result<()> {
    write(&path(id), overrides)
}

fn read(file: &Path, root: &Path) -> Overrides {
    let Some(mut saved) = crate::task_sources::read::<Overrides>(file, LIMIT) else { return Overrides::default(); };
    let library = Library::load(root).ok();
    saved.plugin_on.retain(|id, dir| library.as_ref().is_some_and(|library| library.plugins.iter()
        .any(|plugin| plugin.id == *id && plugin.dir == *dir && plugin.scope == PluginScope::Manual)));
    saved.group_mcp_on.retain(|name, transport| library.as_ref().is_some_and(|library| library.mcp.iter()
        .any(|service| service.name == *name && service.transport == *transport)));
    saved
}

fn write(file: &Path, overrides: &Overrides) -> Result<()> {
    if *overrides == Overrides::default() {
        return match fs::remove_file(file) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(err(error)),
            _ => Ok(()),
        };
    }
    write_private(file, &serde_json::to_vec(overrides).map_err(err)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::{Plugin, Transport, write_json};

    fn plugin(dir: PathBuf) -> Plugin {
        Plugin {
            desktop: None,
            id: "zentao".into(), name: "禅道".into(), description: String::new(), version: "1.0.0".into(),
            dir, scope: PluginScope::Manual, on: true, source: None, sha: None,
            declarations: Default::default(), claude_commands: vec![], claude: Default::default(), worker: None, native_tasks: None,
        }
    }

    #[test]
    fn choices_survive_reopen_until_their_grant_goes_stale() {
        let data = tempfile::tempdir().unwrap();
        let root = data.path().join("extensions");
        let file = data.path().join("conversation").join(FILE);
        let plugin_dir = root.join("plugins").join("zentao-1");
        let mut library = Library::default();
        library.plugins.push(plugin(plugin_dir.clone()));
        library.add_mcp("probe", Transport::Stdio { argv: vec!["probe".into()] }).unwrap();
        write_json(&root.join("library.json"), &library).unwrap();

        let mut chosen = Overrides::default();
        chosen.mcp_off.insert("devops".into());
        chosen.knowledge_off.insert("docs".into());
        chosen.memory_off = true;
        chosen.plugin_on.insert("zentao".into(), plugin_dir.clone());
        chosen.plugin_on.insert("gone".into(), root.join("plugins").join("gone"));
        chosen.group_mcp_on.insert("probe".into(), Transport::Stdio { argv: vec!["probe".into()] });
        chosen.group_mcp_on.insert("changed".into(), Transport::Stdio { argv: vec!["old".into()] });
        write(&file, &chosen).unwrap();

        let reopened = read(&file, &root);
        assert_eq!(reopened.mcp_off, chosen.mcp_off);
        assert_eq!(reopened.knowledge_off, chosen.knowledge_off);
        assert!(reopened.memory_off);
        assert_eq!(reopened.plugin_on.keys().collect::<Vec<_>>(), ["zentao"]);
        assert_eq!(reopened.group_mcp_on.keys().collect::<Vec<_>>(), ["probe"]);

        library.plugins[0].dir = root.join("plugins").join("zentao-2");
        write_json(&root.join("library.json"), &library).unwrap();
        assert!(read(&file, &root).plugin_on.is_empty(), "an updated plugin must be enabled again");

        write(&file, &Overrides::default()).unwrap();
        assert!(!file.exists());
        assert_eq!(read(&file, &root), Overrides::default());
        write(&file, &Overrides::default()).unwrap();
    }
}
