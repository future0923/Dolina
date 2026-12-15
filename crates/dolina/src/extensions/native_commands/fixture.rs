//! Headless smoke test for a trusted distribution's own command provider.
//! The test creates the only profile it can install into. Never expose this
//! helper to a plugin package, CLI flag, agent, or a production build.
use super::{Registration, Result, err, install, worker};
use crate::{
    automation::{Journal, Plan, Repeat},
    extensions::{PluginScope, catalog, jobs},
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub struct CommandFixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
}

impl CommandFixture {
    /// Run once per test binary. Reserve each requested preset as a separate
    /// approved plan. A new automation runner must recover the reservations.
    pub fn reserve(
        registration: &'static Registration,
        package: &Path,
        job: &str,
        inputs: &[Value],
    ) -> Result<Self> {
        if inputs.is_empty()
            || !registration
                .fingerprints
                .contains(&worker::fingerprint(package)?.as_str())
        {
            return Err("expected trusted test package and at least one preset".into());
        }
        let temp = tempfile::tempdir().map_err(err)?;
        let root = temp.path().canonicalize().map_err(err)?;
        let project = root.join("project");
        fs::create_dir(&project).map_err(err)?;
        fs::write(root.join("isolated-test"), b"").map_err(err)?;
        fs::write(
            root.join("projects.json"),
            json!([[project, {}]]).to_string(),
        )
        .map_err(err)?;
        let mut draft = catalog::read_plugin(package)?;
        if draft.plugin.id != registration.plugin
            || draft.mcp.len() != 1
            || draft.mcp[0].name != registration.server
        {
            return Err("expected a single reviewed service for this fixture".into());
        }
        install(std::slice::from_ref(registration));
        draft.plugin.scope = PluginScope::Project {
            root: project.clone(),
        };
        catalog::install_plugin(&root, draft)?;
        let choices = jobs::choices(&root, &project)?;
        let mut journal = Journal::default();
        let at = agent_core::now_ms();
        for input in inputs {
            let mut binding = choices
                .iter()
                .find(|b| b.job.id == job && &b.input == input)
                .ok_or("missing fixture preset")?
                .clone();
            binding.background = true;
            binding.approved = true;
            journal.sequence += 1;
            let plan = Plan {
                model_route: None,
                id: journal.sequence,
                name: binding.label.clone(),
                agent: "plugin".into(),
                job: Some(binding),
                project: project.clone(),
                repeat: Repeat::Daily,
                weekday: 0,
                time: Default::default(),
                prompt: String::new(),
                enabled: true,
                since: at,
                trigger: None,
                after: None,
            };
            journal
                .register_plugin(&plan, at, true)
                .ok_or("could not reserve test job")?;
            journal.plans.push(plan);
        }
        journal.save(&root).map_err(err)?;
        Ok(Self { _temp: temp, root })
    }

    pub fn profile(&self) -> &Path {
        &self.root
    }

    /// Simulate the gap after a plugin accepted a request but before the
    /// foreground process could record its handle.
    pub fn lose_reply(&self, index: usize) -> Result<String> {
        let journal = Journal::load(&self.root).map_err(err)?;
        let job = journal
            .runs
            .get(index)
            .and_then(|run| run.job.as_ref())
            .ok_or("missing request")?;
        job.step(&self.root, true)?
            .handle
            .ok_or_else(|| "no handle".into())
    }
}
