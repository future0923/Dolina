//! Stages an unapproved draft through the same catalogue and job discovery as
//! an agent. Actual approval and enabling must still happen in the isolated UI.
use super::{Library, PluginScope, catalog, jobs};
use serde_json::json;
use std::{env, fs, path::PathBuf};

#[test]
#[ignore = "requires an isolated desktop, local project and trusted job provider"]
fn stage_scheduled_plugin_draft() {
    let path = |name| {
        PathBuf::from(env::var_os(name).unwrap())
            .canonicalize()
            .unwrap()
    };
    let root = path("PEREGRINE_DATA_DIR");
    let project = path("PEREGRINE_QA_PROJECT");
    assert!(root.starts_with("/private/tmp") && root.join("isolated-test").is_file());
    assert!(project.starts_with(root.parent().unwrap()) && project != root);
    assert!(Library::load(&root).unwrap().plugins.is_empty());
    assert!(!root.join("projects.json").exists());
    let source = path("PEREGRINE_QA_PLATFORM_PLUGIN");
    let mut draft = catalog::plugin_source(source.to_str().unwrap()).unwrap();
    draft.plugin.scope = PluginScope::Project {
        root: project.clone(),
    };
    let id = draft.plugin.id.clone();
    catalog::install_plugin(&root, draft).unwrap();
    fs::write(
        root.join("projects.json"),
        json!([[project, {}]]).to_string(),
    )
    .unwrap();
    let providers = [id];
    let list = jobs::proposal(
        &root,
        &project,
        &providers,
        "list_scheduled_jobs",
        &json!({}),
    )
    .unwrap();
    let input: serde_json::Value =
        serde_json::from_str(&env::var("PEREGRINE_QA_JOB_INPUT").unwrap()).unwrap();
    let preset = list
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["input"] == input)
        .expect("preset unavailable");
    let args = json!({
        "name": env::var("PEREGRINE_QA_JOB_NAME").unwrap(),
        "time": env::var("PEREGRINE_QA_JOB_TIME").unwrap(),
        "repeat":"daily", "preset":preset["preset"]
    });
    let reply = jobs::proposal(&root, &project, &providers, "propose_schedule", &args).unwrap();
    assert_eq!(reply["enabled"], false);
    let mut journal = crate::automation::Journal::default();
    assert_eq!(journal.import_drafts(&root).len(), 1);
    let plan = &journal.plans[0];
    let job = plan.job.as_ref().unwrap();
    assert_eq!(job.input, input);
    assert!(!plan.enabled && !job.approved && !job.background);
}
