//! Per-dispatch checks for a host-validated, immutable definition.
//!
//! Grants and adapter reports come from the trusted host, never the role bundle
//! or a model. The caller scopes them to the active project, run and attempt,
//! and must recheck them before every dispatch, including retries.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{Access, Agent, Engine, Task, Tool};

/// Named, already materialized values. The adapter must keep them as data,
/// without expanding file references, commands, or additional context.
pub type Inputs = BTreeMap<String, String>;

/// The host's current upper bound on a particular role revision. Resolve
/// `engine-default` to a concrete model before granting access.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Grant {
    pub agent: String,
    pub revision: u32,
    pub engine: Engine,
    pub model: String,
    pub access: Access,
    pub tools: BTreeSet<Tool>,
    pub inputs: BTreeSet<String>,
    /// Opaque host identity of the approved read-only snapshot, never a path
    /// chosen by the caller's model. Must be absent for input-only work.
    pub scope: Option<String>,
}

/// The effective isolation contract of a trusted adapter. A role's requested
/// mode or a CLI's read-only flag alone cannot establish this contract.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Boundary {
    #[default]
    Unknown,
    /// Only the supplied material, without ambient project context.
    InputOnly,
    /// Only the approved snapshot may be read in addition to supplied data.
    ReadOnly { scope: String },
}

/// A fresh report for the exact engine configuration about to be started.
/// If the host cannot enforce the data boundary, model destination, disabled
/// memory and delegation, it must report `Boundary::Unknown`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Capabilities {
    pub engine: Engine,
    pub model: String,
    pub boundary: Boundary,
    /// All enabled task tools, including any that a worker could invoke
    /// even if the engine does not advertise them to the model.
    pub tools: BTreeSet<Tool>,
    /// Additional capabilities outside the closed tool vocabulary, e.g.
    /// image access or a plugin. Any such capability prevents dispatch.
    pub extra_tools: BTreeSet<String>,
}

/// A worker receives only its own instructions, scoped inputs and pinned
/// settings. Pass this value by ownership to one execution attempt.
#[derive(PartialEq, Eq)]
pub struct Request {
    pub agent: String,
    pub revision: u32,
    pub task: String,
    pub engine: Engine,
    pub model: String,
    pub agent_instructions: String,
    pub task_instructions: String,
    pub inputs: Inputs,
    pub tools: BTreeSet<Tool>,
    pub access: Access,
    pub scope: Option<String>,
    pub timeout_seconds: u32,
}

impl Request {
    /// Hash the actual payload after field mapping and approval. An exhaustive
    /// pattern keeps new fields from being silently omitted, without making
    /// the request itself a serializable dispatch record.
    pub(crate) fn digest(&self) -> Result<[u8; 32], serde_json::Error> {
        let Self {
            agent,
            revision,
            task,
            engine,
            model,
            agent_instructions,
            task_instructions,
            inputs,
            tools,
            access,
            scope,
            timeout_seconds,
        } = self;
        let encoded = serde_json::to_vec(&(
            agent,
            revision,
            task,
            engine,
            model,
            agent_instructions,
            task_instructions,
            inputs,
            tools,
            access,
            scope,
            timeout_seconds,
        ))?;
        Ok(Sha256::digest(encoded).into())
    }
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("engine", &self.engine)
            .field("access", &self.access)
            .field("input_count", &self.inputs.len())
            .field("tools", &self.tools)
            .finish_non_exhaustive()
    }
}

/// Errors omit input values, names, instructions and host configuration.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum PolicyError {
    #[error("task and grant must identify the same role revision")]
    Identity,
    #[error("engine does not match the approved role")]
    Engine,
    #[error("model must be resolved and match the approved route")]
    Model,
    #[error("adapter cannot enforce the approved input or snapshot boundary")]
    Boundary,
    #[error("enabled tools must match the role and be authorized")]
    Tools,
    #[error("task inputs must be distinct and explicitly authorized")]
    InputDenied,
    #[error("an authorized input is unavailable")]
    InputMissing,
}

fn concrete(value: &str) -> bool {
    !value.is_empty() && value.trim() == value && !value.chars().any(char::is_control)
}

/// Check a task from a validated bundle against the current authorization
/// and adapter report. Order dependencies never authorize prior results.
/// Granting more inputs or tools does not add them to a worker's request.
pub fn prepare(
    agent: &Agent,
    task: &Task,
    grant: &Grant,
    actual: &Capabilities,
    inputs: &Inputs,
) -> Result<Request, PolicyError> {
    if task.agent != agent.id || grant.agent != agent.id || grant.revision != agent.revision {
        return Err(PolicyError::Identity);
    }
    if agent.engine != grant.engine || actual.engine != grant.engine {
        return Err(PolicyError::Engine);
    }
    if !concrete(&grant.model)
        || grant.model == "engine-default"
        || actual.model != grant.model
        || (agent.model != "engine-default" && agent.model != grant.model)
    {
        return Err(PolicyError::Model);
    }

    match (agent.access, grant.access, &actual.boundary) {
        (Access::InputOnly, Access::InputOnly, Boundary::InputOnly) if grant.scope.is_none() => {}
        (Access::ReadOnly, Access::ReadOnly, Boundary::ReadOnly { scope })
            if concrete(scope) && grant.scope.as_ref() == Some(scope) => {}
        _ => return Err(PolicyError::Boundary),
    }

    let required: BTreeSet<_> = agent.tools.iter().copied().collect();
    if required.len() != agent.tools.len()
        || (agent.access == Access::InputOnly && !required.is_empty())
        || !required.is_subset(&grant.tools)
        || actual.tools != required
        || !actual.extra_tools.is_empty()
    {
        return Err(PolicyError::Tools);
    }

    // Check authorization for the entire selection before looking up values.
    // An unauthorized caller cannot probe which other inputs happen to exist.
    let mut selected = BTreeSet::new();
    if task.input.is_empty()
        || task
            .input
            .iter()
            .any(|key| !grant.inputs.contains(key) || !selected.insert(key))
    {
        return Err(PolicyError::InputDenied);
    }
    let inputs = selected
        .into_iter()
        .map(|key| {
            let value = inputs.get(key).ok_or(PolicyError::InputMissing)?;
            Ok((key.clone(), value.clone()))
        })
        .collect::<Result<Inputs, PolicyError>>()?;

    Ok(Request {
        agent: agent.id.clone(),
        revision: agent.revision,
        task: task.id.clone(),
        engine: agent.engine,
        model: grant.model.clone(),
        agent_instructions: agent.instructions.clone(),
        task_instructions: task.instructions.clone(),
        inputs,
        tools: required,
        access: agent.access,
        scope: grant.scope.clone(),
        timeout_seconds: task.timeout_seconds,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Bundle;

    struct Case {
        agent: Agent,
        task: Task,
        grant: Grant,
        actual: Capabilities,
        inputs: Inputs,
    }

    impl Case {
        fn review(index: usize) -> Self {
            let bundle =
                Bundle::parse(include_str!("../../../docs/multi-agent/review.json")).unwrap();
            let agent = bundle.agents[index].clone();
            let task = bundle.workflow.tasks[index].clone();
            let scope = (index == 1).then(|| "snapshot-7".to_owned());
            let grant = Grant {
                agent: agent.id.clone(),
                revision: agent.revision,
                engine: agent.engine,
                model: "pinned-route".into(),
                access: agent.access,
                tools: agent.tools.iter().copied().collect(),
                inputs: task.input.iter().cloned().collect(),
                scope: scope.clone(),
            };
            let actual = Capabilities {
                engine: agent.engine,
                model: grant.model.clone(),
                boundary: match scope {
                    Some(scope) => Boundary::ReadOnly { scope },
                    None => Boundary::InputOnly,
                },
                tools: grant.tools.clone(),
                extra_tools: BTreeSet::new(),
            };
            let inputs = bundle
                .workflow
                .inputs
                .into_iter()
                .map(|id| {
                    let value = format!("private-{id}");
                    (id, value)
                })
                .collect();
            Self {
                agent,
                task,
                grant,
                actual,
                inputs,
            }
        }

        fn run(&self) -> Result<Request, PolicyError> {
            prepare(
                &self.agent,
                &self.task,
                &self.grant,
                &self.actual,
                &self.inputs,
            )
        }
    }

    #[test]
    fn sends_only_selected_inputs_even_if_grant_is_broader() {
        let mut case = Case::review(0);
        case.grant.inputs.insert("test-diff".into());
        case.inputs
            .insert("patch".into(), "@file private-text".into());
        case.task.after.push("tests".into());
        case.inputs
            .insert("tests".into(), "another task's response".into());

        let req = case.run().unwrap();
        assert_eq!(req.engine, Engine::Pi);
        assert_eq!(req.model, "pinned-route");
        assert_eq!(
            req.inputs,
            Inputs::from([
                ("requirements".into(), "private-requirements".into()),
                ("patch".into(), "@file private-text".into()),
            ])
        );
        assert_eq!(req.tools.len(), 0);
        let rendered = format!("{req:?}");
        for secret in [
            "private",
            &req.agent_instructions,
            &req.task_instructions,
            &req.model,
        ] {
            assert!(!rendered.contains(secret));
        }
    }

    #[test]
    fn authorization_errors_do_not_disclose_availability() {
        let mut case = Case::review(0);
        case.grant.inputs.remove("patch");
        assert_eq!(case.run(), Err(PolicyError::InputDenied));
        case.inputs.clear();
        assert_eq!(case.run(), Err(PolicyError::InputDenied));
        case.grant.inputs.insert("patch".into());
        assert_eq!(case.run(), Err(PolicyError::InputMissing));
        case.task.input.push("patch".into());
        assert_eq!(case.run(), Err(PolicyError::InputDenied));
    }

    #[test]
    fn pins_the_role_revision_and_execution_route() {
        let mut case = Case::review(0);
        case.task.agent = "test-review".into();
        assert_eq!(case.run(), Err(PolicyError::Identity));
        case.task.agent.clone_from(&case.agent.id);
        case.grant.revision += 1;
        assert_eq!(case.run(), Err(PolicyError::Identity));
        case.grant.revision -= 1;
        case.actual.engine = Engine::Codex;
        assert_eq!(case.run(), Err(PolicyError::Engine));
        case.actual.engine = Engine::Pi;
        case.actual.model = "new-default".into();
        assert_eq!(case.run(), Err(PolicyError::Model));
        for unresolved in ["", "   ", "engine-default"] {
            case.actual.model = unresolved.into();
            case.grant.model = unresolved.into();
            assert_eq!(case.run(), Err(PolicyError::Model));
        }
        case.agent.model = "requested-model".into();
        case.grant.model = "substituted-model".into();
        case.actual.model.clone_from(&case.grant.model);
        assert_eq!(case.run(), Err(PolicyError::Model));
    }

    #[test]
    fn no_ambient_context_or_unlisted_tools_for_input_only() {
        let mut case = Case::review(0);
        case.actual.boundary = Boundary::default();
        assert_eq!(case.run(), Err(PolicyError::Boundary));
        case.actual.boundary = Boundary::ReadOnly {
            scope: "snapshot-7".into(),
        };
        assert_eq!(case.run(), Err(PolicyError::Boundary));
        case.actual.boundary = Boundary::InputOnly;
        case.actual.extra_tools.insert("view_image".into());
        assert_eq!(case.run(), Err(PolicyError::Tools));
        case.actual.extra_tools.clear();
        case.actual.tools.insert(Tool::Read);
        case.grant.tools.insert(Tool::Read);
        assert_eq!(case.run(), Err(PolicyError::Tools));
        case.agent.tools.push(Tool::Read);
        assert_eq!(case.run(), Err(PolicyError::Tools));
    }

    #[test]
    fn read_only_requires_exact_snapshot_and_effective_tools() {
        let mut case = Case::review(1);
        let req = case.run().unwrap();
        assert_eq!(req.engine, Engine::Codex);
        assert_eq!(req.scope.as_deref(), Some("snapshot-7"));
        assert_eq!(req.tools, BTreeSet::from([Tool::SandboxedCommand]));
        case.grant.scope = Some("snapshot-8".into());
        assert_eq!(case.run(), Err(PolicyError::Boundary));
        case.grant.scope = Some("snapshot-7".into());
        case.actual.tools.clear();
        assert_eq!(case.run(), Err(PolicyError::Tools));
        case.actual.tools.insert(Tool::SandboxedCommand);
        case.grant.tools.clear();
        assert_eq!(case.run(), Err(PolicyError::Tools));
    }
}
