//! The closed v0.1 exchange format in docs/multi-agent/bundle.schema.json.
//! Validation is independent of an engine's installed capabilities and user grants.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid {path} ({reason})")]
pub struct DefinitionError {
    pub path: String,
    pub reason: &'static str,
}

type Check = Result<(), DefinitionError>;

fn require(ok: bool, path: &str, reason: &'static str) -> Check {
    if ok {
        Ok(())
    } else {
        Err(DefinitionError {
            path: path.to_owned(),
            reason,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    Pi,
    Codex,
    Claude,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    InputOnly,
    ReadOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Tool {
    Read,
    Grep,
    Find,
    Ls,
    SandboxedCommand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Join {
    AllSuccess,
    AllSettled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Memory {
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delegation {
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Leader {
    Current,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    ParentInbox,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Bundle {
    pub schema_version: String,
    pub agents: Vec<Agent>,
    pub team: Team,
    pub workflow: Workflow,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Agent {
    pub id: String,
    pub revision: u32,
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub engine: Engine,
    pub model: String,
    pub access: Access,
    pub tools: Vec<Tool>,
    pub memory: Memory,
    pub delegation: Delegation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Team {
    pub id: String,
    pub revision: u32,
    pub leader: Leader,
    pub members: Vec<Member>,
    pub max_parallel: usize,
    pub max_tasks: usize,
    pub timeout_seconds: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Member {
    pub agent: String,
    pub revision: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Workflow {
    pub id: String,
    pub revision: u32,
    pub team: String,
    pub team_revision: u32,
    pub inputs: Vec<String>,
    pub tasks: Vec<Task>,
    pub finish: Finish,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Task {
    pub id: String,
    pub agent: String,
    pub after: Vec<String>,
    pub instructions: String,
    pub input: Vec<String>,
    pub timeout_seconds: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Finish {
    pub after: Vec<String>,
    pub join: Join,
    pub target: Target,
}

pub fn valid_id(s: &str) -> bool {
    s.len() <= 48
        && s.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn identity(path: &str, id: &str, revision: u32) -> Check {
    require(
        valid_id(id),
        &format!("{path}.id"),
        "expected a short lowercase identifier",
    )?;
    require(
        (1..=999_999).contains(&revision),
        &format!("{path}.revision"),
        "expected 1..=999999",
    )
}

fn text(path: &str, value: &str, max: usize) -> Check {
    require(
        !value.trim().is_empty() && value.chars().count() <= max,
        path,
        "blank or too long",
    )
}

fn names<'a>(
    path: &str,
    values: &'a [String],
    min: usize,
) -> Result<BTreeSet<&'a str>, DefinitionError> {
    require(
        (min..=32).contains(&values.len()),
        path,
        "wrong number of identifiers",
    )?;
    let mut ids = BTreeSet::new();
    for value in values {
        require(valid_id(value), path, "invalid identifier")?;
        require(ids.insert(value.as_str()), path, "duplicate identifier")?;
    }
    Ok(ids)
}

impl Agent {
    pub fn validate(&self) -> Check {
        self.validate_at("agent")
    }

    fn validate_at(&self, path: &str) -> Check {
        identity(path, &self.id, self.revision)?;
        text(&format!("{path}.name"), &self.name, 64)?;
        text(&format!("{path}.description"), &self.description, 240)?;
        text(&format!("{path}.instructions"), &self.instructions, 8000)?;
        text(&format!("{path}.model"), &self.model, 128)?;
        let tools = format!("{path}.tools");
        require(self.tools.len() <= 4, &tools, "too many tools")?;
        require(
            self.access != Access::InputOnly || self.tools.is_empty(),
            &tools,
            "input-only agents cannot use tools",
        )?;
        require(
            self.tools.iter().collect::<BTreeSet<_>>().len() == self.tools.len(),
            &tools,
            "duplicate tool",
        )
    }
}

impl Team {
    /// Structural checks only. The owning bundle or catalog resolves each member.
    pub fn validate(&self) -> Check {
        identity("team", &self.id, self.revision)?;
        require(
            (1..=8).contains(&self.members.len()),
            "team.members",
            "expected 1..=8 members",
        )?;
        require(
            (1..=8).contains(&self.max_parallel),
            "team.maxParallel",
            "expected 1..=8 slots",
        )?;
        require(
            (1..=16).contains(&self.max_tasks),
            "team.maxTasks",
            "expected 1..=16 tasks",
        )?;
        require(
            (1..=3600).contains(&self.timeout_seconds),
            "team.timeoutSeconds",
            "expected 1..=3600 seconds",
        )?;
        let mut members = BTreeSet::new();
        for (i, member) in self.members.iter().enumerate() {
            require(
                valid_id(&member.agent) && (1..=999_999).contains(&member.revision),
                &format!("team.members[{i}]"),
                "invalid agent reference",
            )?;
            require(
                members.insert(member.agent.as_str()),
                "team.members",
                "duplicate member",
            )?;
        }
        Ok(())
    }
}

impl Bundle {
    /// Parse untrusted imports strictly. Directly decoding a struct with serde can
    /// also accept positional arrays or unit variants represented as objects.
    pub fn parse(json: &str) -> Result<Self, DefinitionError> {
        let malformed = |e: serde_json::Error| DefinitionError {
            path: format!("bundle at line {}, column {}", e.line(), e.column()),
            reason: "invalid JSON, fields or value types",
        };
        // Decode typed fields first to catch duplicate keys before building a Value.
        let bundle: Self = serde_json::from_str(json).map_err(malformed)?;
        bundle.validate()?;
        let original: serde_json::Value = serde_json::from_str(json).map_err(malformed)?;
        require(
            original == serde_json::to_value(&bundle).map_err(malformed)?,
            "bundle",
            "non-schema JSON representation",
        )?;
        Ok(bundle)
    }

    /// Recheck mutable definitions before storing a revision or scheduling a run.
    pub fn validate(&self) -> Check {
        require(
            self.schema_version == "0.1",
            "schemaVersion",
            "unsupported version",
        )?;
        require(
            (1..=8).contains(&self.agents.len()),
            "agents",
            "expected 1..=8 agents",
        )?;
        let mut agents = BTreeMap::new();
        for (i, agent) in self.agents.iter().enumerate() {
            agent.validate_at(&format!("agents[{i}]"))?;
            require(
                agents.insert(agent.id.as_str(), agent.revision).is_none(),
                "agents",
                "duplicate agent id",
            )?;
        }

        let team = &self.team;
        team.validate()?;
        for (i, member) in team.members.iter().enumerate() {
            require(
                agents.get(member.agent.as_str()) == Some(&member.revision),
                &format!("team.members[{i}]"),
                "missing agent or revision mismatch",
            )?;
        }

        let flow = &self.workflow;
        identity("workflow", &flow.id, flow.revision)?;
        require(
            flow.team == team.id && flow.team_revision == team.revision,
            "workflow.team",
            "team id or revision mismatch",
        )?;
        require(
            (1..=team.max_tasks).contains(&flow.tasks.len()),
            "workflow.tasks",
            "empty or exceeds task budget",
        )?;
        let inputs = names("workflow.inputs", &flow.inputs, 1)?;
        let mut task_ids = BTreeSet::new();
        let mut referenced = BTreeSet::new();
        for (i, task) in flow.tasks.iter().enumerate() {
            let path = format!("workflow.tasks[{i}]");
            require(
                valid_id(&task.id) && task_ids.insert(task.id.as_str()),
                &format!("{path}.id"),
                "invalid or duplicate task id",
            )?;
            require(
                team.members.iter().any(|member| member.agent == task.agent),
                &format!("{path}.agent"),
                "not a team member",
            )?;
            text(&format!("{path}.instructions"), &task.instructions, 1200)?;
            require(
                (1..=1800.min(team.timeout_seconds)).contains(&task.timeout_seconds),
                &format!("{path}.timeoutSeconds"),
                "invalid or exceeds team deadline",
            )?;
            let input = format!("{path}.input");
            require(
                names(&input, &task.input, 1)?.is_subset(&inputs),
                &input,
                "undeclared input",
            )?;
            referenced.extend(names(&format!("{path}.after"), &task.after, 0)?);
        }
        require(
            referenced.is_subset(&task_ids),
            "workflow.tasks",
            "unknown dependency",
        )?;
        // At most 16 tasks. Resolve dependencies irrespective of declaration order.
        let mut done = BTreeSet::new();
        while done.len() != task_ids.len() {
            let before = done.len();
            for task in &flow.tasks {
                if task.after.iter().all(|id| done.contains(id.as_str())) {
                    done.insert(task.id.as_str());
                }
            }
            require(done.len() > before, "workflow.tasks", "dependency cycle")?;
        }
        let finish = names("workflow.finish.after", &flow.finish.after, 1)?;
        require(
            task_ids.difference(&referenced).eq(finish.iter()),
            "workflow.finish.after",
            "must contain exactly the leaf tasks",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const REVIEW: &str = include_str!("../../../docs/multi-agent/review.json");
    const GENERATED: &str = include_str!("../../../docs/multi-agent/generated-review.json");

    #[test]
    fn imports_both_research_fixtures_and_round_trips() {
        for source in [REVIEW, GENERATED] {
            let bundle = Bundle::parse(source).unwrap();
            assert_eq!(bundle.agents[0].engine, Engine::Pi);
            assert_eq!(bundle.agents[1].engine, Engine::Codex);
            let encoded = serde_json::to_string(&bundle).unwrap();
            assert_eq!(Bundle::parse(&encoded).unwrap(), bundle);
        }
    }

    #[test]
    fn rejects_unknown_fields_duplicate_keys_and_alternate_serde_shapes() {
        let doubled = REVIEW.replacen('{', r#"{"schemaVersion":"0.1","#, 1);
        assert!(Bundle::parse(&doubled).is_err());
        let mut doc: Value = serde_json::from_str(REVIEW).unwrap();
        doc["agents"][1]["command"] = json!("sh");
        assert!(Bundle::parse(&doc.to_string()).is_err());
        doc["agents"][1].as_object_mut().unwrap().remove("command");
        doc["agents"][0]["memory"] = json!({"off":null});
        assert!(Bundle::parse(&doc.to_string()).is_err());
        doc["agents"][0]["memory"] = json!("off");
        doc["team"]["members"][0] = json!(["spec-review", 3]);
        assert!(Bundle::parse(&doc.to_string()).is_err());
    }

    #[test]
    fn rejects_invalid_fields_and_broken_links() {
        let original: Value = serde_json::from_str(REVIEW).unwrap();
        for (path, value) in [
            ("/schemaVersion", json!("0.2")),
            ("/agents/0/id", json!("test-review")),
            ("/agents/0/tools", json!(["read"])),
            ("/agents/1/tools", json!(["find", "find"])),
            (
                "/agents/1/tools",
                json!(["read", "grep", "find", "ls", "sandboxed-command"]),
            ),
            ("/agents/0/access", json!("write")),
            ("/agents/0/engine", json!("unknown")),
            ("/agents/0/memory", json!("on")),
            ("/agents/0/delegation", json!("any")),
            ("/agents/1/instructions", json!(" \t\n")),
            ("/agents/0/model", json!(" ")),
            ("/team/members/0/revision", json!(4)),
            ("/team/members/0", original["team"]["members"][1].clone()),
            ("/team/maxParallel", json!(0)),
            ("/team/maxParallel", json!(9)),
            ("/team/maxTasks", json!(1)),
            ("/team/maxTasks", json!(17)),
            ("/team/timeoutSeconds", json!(3601)),
            ("/workflow/teamRevision", json!(2)),
            (
                "/workflow/inputs",
                json!(["requirements", "patch", "test-diff", "patch"]),
            ),
            ("/workflow/tasks/0/agent", json!("outsider")),
            ("/workflow/tasks/0/after", json!(["spec"])),
            ("/workflow/tasks/0/after", json!(["nope"])),
            ("/workflow/tasks/0/after", json!(["tests", "tests"])),
            ("/workflow/tasks/1/id", json!("spec")),
            ("/workflow/tasks/0/input", json!(["unknown"])),
            ("/workflow/tasks/0/input", json!([])),
            ("/workflow/tasks/1/timeoutSeconds", json!(900)),
            ("/workflow/tasks/1/timeoutSeconds", json!(0)),
            ("/workflow/finish/after", json!(["spec"])),
            ("/workflow/finish/after", json!(["spec", "tests", "tests"])),
            ("/workflow/finish/target", json!("external")),
        ] {
            let mut doc = original.clone();
            *doc.pointer_mut(path).unwrap() = value;
            assert!(Bundle::parse(&doc.to_string()).is_err(), "accepted {path}");
        }
    }

    #[test]
    fn validates_mutable_definitions_and_measures_text_in_characters() {
        assert!(valid_id(&"a".repeat(48)));
        assert!(valid_id("one-2"));
        for invalid in ["", "2x", "A", "a\n", "a_", "a/b", "α"] {
            assert!(!valid_id(invalid));
        }
        assert!(!valid_id(&"a".repeat(49)));
        let mut role = Bundle::parse(REVIEW).unwrap().agents.remove(0);
        role.name = "审".repeat(64);
        role.revision = 999_999;
        role.validate().unwrap();
        role.name.push('查');
        assert_eq!(role.validate().unwrap_err().path, "agent.name");
        role.name = "审查".into();
        role.revision += 1;
        assert_eq!(role.validate().unwrap_err().path, "agent.revision");
    }

    #[test]
    fn reverse_order_dag_accepts_only_the_actual_leaves_and_rejects_cycles() {
        let mut bundle = Bundle::parse(REVIEW).unwrap();
        bundle.workflow.tasks[0].after = vec!["tests".into()];
        bundle.workflow.finish.join = Join::AllSuccess;
        assert_eq!(bundle.validate().unwrap_err().path, "workflow.finish.after");
        bundle.workflow.finish.after = vec!["spec".into()];
        bundle.validate().unwrap();
        bundle.workflow.tasks[1].after = vec!["spec".into()];
        assert_eq!(bundle.validate().unwrap_err().reason, "dependency cycle");
    }
}
