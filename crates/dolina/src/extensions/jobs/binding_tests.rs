use super::*;

#[cfg(unix)]
#[test]
fn signed_jobs_check_the_install_receipt_before_probe_and_pooled_dispatch() {
    use crate::extensions::{bridge, catalog};
    use crate::plugins::{desktop, manifest};
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let project = root.join("project");
    let source = root.join("source");
    let calls = root.join("calls");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&source).unwrap();
    fs::write(root.join("projects.json"), json!([[project,{}]]).to_string()).unwrap();
    let script = r#"
echo opened >> "$1"
while IFS= read -r msg; do
  id=$(printf '%s' "$msg" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$msg" in
    *'"method":"initialize"'*) result='{"protocolVersion":"2025-03-26"}' ;;
    *'"method":"tools/list"'*) result='{"tools":[]}' ;;
    *'"method":"jobs.describe"'*) echo describe >> "$1"; result='{"scope":"local","presets":[{"title":"Main","input":{}}]}' ;;
    *) echo unexpected >> "$1"; result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;
    let doc = json!({
        "manifestVersion":1,"id":"example.signed-jobs","name":"Signed jobs","version":"1.0.0",
        "api":"^1.4","execution":"declarative","contributes":{
            "mcpServers":{"fixture":{"command":"/bin/sh","args":["-c",script,"fixture",calls]}},
            "tools":{"fixture":{"launch":{"category":"execute"}}},
            "jobs":[{"id":"check","title":"Check","version":1,"schedule":true,
                "provider":{"kind":"mcp","server":"fixture","execute":"launch"},
                "input":{"type":"object","properties":{},"additionalProperties":false}}]
        }
    });
    fs::write(source.join(manifest::FILE), doc.to_string()).unwrap();
    desktop::sign_fixture(&source);
    let draft = catalog::plugin_source(source.to_str().unwrap()).unwrap();
    catalog::install_reviewed_plugin(&root, draft, true).unwrap();
    let service = Library::load(&root).unwrap().mcp.pop().unwrap();
    bridge::probe_saved(&root, &service, &project).unwrap();
    let mut binding = choices(&root, &project).unwrap().pop().unwrap();
    assert_eq!(fs::read_to_string(&calls).unwrap(), "opened\nopened\ndescribe\n");

    // A new fingerprint of modified files is not the signed receipt, even if
    // jobs.describe would reuse the already-connected provider.
    fs::write(binding.snapshot.join("native/desktop.dylib"), "modified").unwrap();
    binding.digest = worker::fingerprint(&binding.snapshot).unwrap();
    assert!(bridge::probe_saved(&root, &service, &project).is_err());
    assert!(choices(&root, &project).unwrap().is_empty());
    for op in ["describe", "start"] {
        let error = binding.call(&root, op, json!({})).unwrap_err();
        assert!(error.starts_with("计划已暂停"), "{error}");
    }
    assert_eq!(fs::read_to_string(calls).unwrap(), "opened\nopened\ndescribe\n");
}

#[test]
fn provider_identity_preserves_legacy_bindings_and_invalidates_old_approvals() {
    for provider in [
        json!({"kind":"worker"}),
        json!({"kind":"mcp","server":"fixture","execute":"launch"}),
    ] {
        let saved = json!({
            "plugin":"example.fixture","label":"Check","project":"/suite","dirs":["/suite"],
            "snapshot":"/plugin","digest":"package","scope":"local","input":{},
            "approved":true,"background":false,"diagnose":null,
            "job":{"id":"check","title":"Check","version":1,"schedule":true,"provider":provider,
                "input":{"type":"object","properties":{},"additionalProperties":false}}
        });
        let legacy: Binding = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(serde_json::to_value(&legacy).unwrap(), saved);
        assert!(legacy.check_revision(None).is_ok());
        assert!(legacy.check_revision(Some("native-v1")).is_err());

        let mut native = legacy.clone();
        native.native_revision = Some("native-v1".into());
        assert!(!native.same_preset(&legacy));
        assert!(native.check_revision(Some("native-v1")).is_ok());
        assert!(native.check_revision(None).is_err());
        assert!(native.check_revision(Some("native-v2")).is_err());
        let mut updated = native.clone();
        updated.native_revision = Some("native-v2".into());
        assert!(!updated.same_preset(&native));
    }
}

#[cfg(unix)]
#[test]
fn recovered_job_never_queries_or_reissues_to_a_different_provider() {
    use crate::automation::{Journal, Plan, Repeat, RunStatus};
    use crate::extensions::catalog;
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let project = root.join("project");
    let source = root.join("source");
    let calls = root.join("calls");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&source).unwrap();
    fs::write(root.join("projects.json"), json!([[project,{}]]).to_string()).unwrap();
    let script = r#"
while IFS= read -r msg; do
  id=$(printf '%s' "$msg" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$msg" in
    *'"method":"initialize"'*) result='{"protocolVersion":"2025-03-26"}' ;;
    *'"method":"jobs.describe"'*) echo describe >> "$1"; result='{"scope":"local","presets":[{"title":"Main","input":{}}]}' ;;
    *'"method":"jobs.lookup"'*) echo lookup >> "$1"; result='{"state":"missing"}' ;;
    *) echo unexpected >> "$1"; result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;
    let doc = json!({
        "manifestVersion":1,"id":"example.job-fixture","name":"Jobs","version":"1.0.0",
        "api":"^1.4","execution":"declarative","contributes":{
            "mcpServers":{"fixture":{"command":"/bin/sh","args":["-c",script,"fixture",calls]}},
            "tools":{"fixture":{"launch":{"category":"execute"}}},
            "jobs":[{"id":"check","title":"Check","version":1,"schedule":true,
                "provider":{"kind":"mcp","server":"fixture","execute":"launch"},
                "input":{"type":"object","properties":{},"additionalProperties":false}}]
        }
    });
    fs::write(source.join(crate::plugins::manifest::FILE), doc.to_string()).unwrap();
    catalog::install_plugin(&root, catalog::read_plugin(&source).unwrap()).unwrap();
    let mut current = choices(&root, &project).unwrap().pop().unwrap();
    assert!(current.native_revision.is_none());
    current.approved = true;
    let manual = Execution::new(current.clone(), 42, 1, true, None);
    assert_eq!(manual.step(&root, false).unwrap().state, "missing");
    assert_eq!(fs::read_to_string(&calls).unwrap(), "describe\nlookup\n");

    // Simulate a restart into a host that has no registration for the previously
    // approved native implementation. The same plugin snapshot now offers stdio.
    let mut previous = current.clone();
    previous.native_revision = Some("native-v1".into());
    let plan = Plan {
        model_route: None,
        id: 42, name: "Check".into(), project, agent: "plugin".into(), prompt: String::new(),
        job: Some(previous.clone()), repeat: Repeat::Daily, weekday: 0, time: chrono::NaiveTime::MIN,
        enabled: true, since: 0, trigger: None, after: None,
    };
    let mut journal = Journal::default();
    journal.plans.push(plan.clone());
    journal.register_plugin(&plan, agent_core::now_ms(), true).unwrap();
    journal.save(&root).unwrap();
    let mut resumed = Journal::load(&root).unwrap();
    let mut execution = resumed.runs[0].job.clone().unwrap();
    assert_eq!(execution.binding, previous);
    for operation in ["describe", "start", "lookup", "status", "cancel", "result"] {
        let error = execution.binding.call(&root, operation, json!({})).unwrap_err();
        assert!(error.contains("任务执行程序已切换或更新"), "{operation}: {error}");
    }
    resumed.runs[0].apply(execution.step(&root, false));
    // A new approval can precede completion of the superseded request.
    let mut replaced = resumed.clone();
    replaced.plans[0].job = Some(current.clone());
    replaced.pause_invalid(0);
    assert!(replaced.plans[0].enabled);
    assert!(replaced.plans[0].job.as_ref().unwrap().approved);
    resumed.pause_invalid(0);
    assert_eq!(resumed.runs[0].status, RunStatus::Failed);
    assert!(!resumed.plans[0].enabled);
    assert!(!resumed.plans[0].job.as_ref().unwrap().approved);

    execution.binding = current.clone();
    execution.binding.job.version += 1;
    assert!(execution.step(&root, false).unwrap_err().starts_with("计划已暂停"));
    execution.binding = current.clone();
    execution.binding.input = json!({"extra": true});
    assert!(execution.step(&root, false).unwrap_err().contains("输入已失效"));
    execution.binding = current;
    Library::update(&root, |library| {
        library.mcp[0].blocked.insert("launch".into());
        Ok(())
    }).unwrap();
    assert!(execution.step(&root, false).unwrap_err().contains("授权已变更"));
    assert_eq!(fs::read_to_string(calls).unwrap(), "describe\nlookup\n");
}
