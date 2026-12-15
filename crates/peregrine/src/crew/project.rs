//! 项目里的智能体: Claude Code agent files under `<project>/.claude/agents`.
//!
//! They are read on demand and never written. 复制 turns one into a role of
//! the user's own; 委派 runs it once as an unsaved role.

use std::path::Path;

use super::{Access, Glyph, Hue, Role, Tools, new_id};

pub const DIR: &str = ".claude/agents";
const FILE_MAX: u64 = 64 * 1024;
const SHOWN_MAX: usize = 24;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agent {
    pub name: String,
    pub desc: String,
    /// Claude Code's `color`, used for the tile's tint.
    pub color: Option<String>,
    /// Claude Code's `model`: an alias such as `sonnet`, a model id, or empty.
    pub model: String,
    pub body: String,
    /// Relative to the project, like `.claude/agents/ui-reviewer.md`.
    pub file: String,
}

/// Every readable agent file, by name.
pub fn load(project: &Path) -> Vec<Agent> {
    let Ok(entries) = std::fs::read_dir(project.join(DIR)) else { return vec![] };
    let mut agents: Vec<Agent> = entries.flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "md"))
        .filter(|entry| entry.metadata().is_ok_and(|meta| meta.is_file() && meta.len() <= FILE_MAX))
        .filter_map(|entry| {
            let text = std::fs::read_to_string(entry.path()).ok()?;
            let file = format!("{DIR}/{}", entry.file_name().to_string_lossy());
            parse(&text, file)
        })
        .collect();
    agents.sort_by(|a, b| a.name.cmp(&b.name));
    agents.dedup_by(|a, b| a.name == b.name);
    agents.truncate(SHOWN_MAX);
    agents
}

fn parse(text: &str, file: String) -> Option<Agent> {
    let text = text.replace("\r\n", "\n");
    let (head, body) = text.trim_start_matches('\u{feff}').strip_prefix("---\n")?.split_once("\n---")?;
    let mut name = String::new();
    let mut desc = String::new();
    let mut color = None;
    let mut model = String::new();
    // Line by line: descriptions are often unquoted and hold colons, which
    // strict YAML rejects, and only these four scalar keys matter here.
    for line in head.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim().trim_matches(['"', '\'']).trim().to_owned();
        match key.trim() {
            "name" => name = value,
            "description" => desc = value.replace("\\n", " "),
            "color" if !value.is_empty() => color = Some(value),
            "model" => model = value,
            _ => {}
        }
    }
    let body = body.trim_start_matches('-').trim().to_owned();
    let name = super::clip(&name, super::NAME_MAX);
    if name.is_empty() || body.is_empty() { return None; }
    let desc = if desc.is_empty() { body.lines().next().unwrap_or_default().to_owned() } else { desc };
    Some(Agent { name, desc: super::clip(&desc, 120), color, model, body, file })
}

impl Agent {
    /// The agent as an unsaved role that may read and search the project.
    pub fn role(&self) -> Role {
        let task = super::clip(&format!("{}\n只读项目，给出结论、证据位置和仍需核实的事项。", self.body), super::TASK_MAX);
        Role { id: new_id(), version: 0, name: self.name.clone(), desc: super::clip(&self.desc, 48), task,
            glyph: Glyph::Bot, hue: self.hue(), engine: "claude".into(), model: self.model.clone(),
            access: Access::Snapshot, tools: Tools::Search, auto: true, ..Default::default() }
    }

    fn hue(&self) -> Hue {
        match self.color.as_deref() {
            Some("blue") => Hue::Blue,
            Some("purple" | "pink") => Hue::Violet,
            Some("cyan") => Hue::Teal,
            Some("orange" | "yellow" | "red") => Hue::Orange,
            Some("green") => Hue::Green,
            _ => Hue::Slate,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_agent_files_and_skips_broken_ones() {
        let dir = tempfile::tempdir().unwrap();
        let agents = dir.path().join(DIR);
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(agents.join("ui-reviewer.md"), "---\nname: ui-reviewer\ndescription: Use when: checking UI against design/peregrine-prototype.html\nmodel: sonnet\ncolor: blue\ntools: Read, Grep\n---\n\nYou compare the UI with the prototype.\n").unwrap();
        std::fs::write(agents.join("empty.md"), "---\nname: empty\n---\n").unwrap();
        std::fs::write(agents.join("notes.txt"), "---\nname: notes\n---\nbody").unwrap();
        let found = load(dir.path());
        assert_eq!(found.len(), 1);
        let agent = &found[0];
        assert_eq!(agent.name, "ui-reviewer");
        assert_eq!(agent.desc, "Use when: checking UI against design/peregrine-prototype.html");
        assert_eq!(agent.file, ".claude/agents/ui-reviewer.md");
        let role = agent.role();
        assert_eq!((role.engine.as_str(), role.model.as_str(), role.access, role.tools, role.hue), ("claude", "sonnet", Access::Snapshot, Tools::Search, Hue::Blue));
        assert!(role.task.starts_with("You compare the UI"));
        assert!(load(&dir.path().join("missing")).is_empty());
    }
}
