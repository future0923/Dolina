use super::*;

fn card(task: Task) -> Card {
    Card {
        anchor: 1,
        answer_digest: answer_digest("答案"),
        link: Link {
            plugin: "fixture.tasks".into(),
            provider: "测试".into(),
            source: "source".into(),
            revision: "local-revision".into(),
            task,
        },
        note: "private-note".into(),
        operation: Operation::Comment,
        decision: Decision::Ask,
        fields: Fields::new(),
        resolution: "fixed".into(),
        build: "trunk".into(),
        duplicate: String::new(),
        feedback: String::new(),
    }
}

fn draft() -> Card {
    let task = json!({"id":"42","kind":"bug","title":"private-title","status":"激活","updated":"2026-12-12",
        "history":["private-history"],"screenshots":[{"id":"9","name":"private-reference"}]});
    card(tasks::decode_detail(task, Kind::Bug, "42").unwrap())
}

#[test]
fn binds_action_version_attachments_and_visible_draft() {
    let original = draft();
    let mut edited = original.clone();
    edited.note = "host editor".into();
    assert!(checked_edits(&original, &edited).is_ok());
    edited.operation = Operation::Resolve;
    assert!(checked_edits(&original, &edited).is_err());
    let mut changed = original.clone();
    changed.link.task.screenshots.clear();
    assert!(!unchanged(&original.link.task, &changed.link.task));
    assert!(checked_edits(&original, &changed).is_err());
    let mut changed = original.clone();
    changed.link.task.fields.push(("a".into(), "x".into()));
    assert!(!unchanged(&original.link.task, &changed.link.task));
    let mut changed = original.clone();
    changed.link.revision = "different".into();
    assert!(checked_edits(&original, &changed).is_err());
    let mut changed = original.clone();
    changed.decision = Decision::Unknown;
    assert!(checked_edits(&original, &changed).is_err());
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("task-card.json");
    let mut newer = original.clone();
    newer.fields.insert("ownerId".into(), "7".into());
    save_draft(&path, &newer).unwrap();
    assert!(Claim::acquire(&path, &digest(&original).unwrap(), "hash".into(), &changed).is_err());
    assert!(!path.with_file_name("task-write-audit").exists());
}

#[test]
fn old_links_use_fresh_defaults_but_reviewed_options_cannot_change() {
    let mut legacy = draft();
    legacy.operation = Operation::Resolve;
    let mut fresh = legacy.link.task.clone();
    fresh.resolve = Some(tasks::Resolve {
        assigned_to: "reporter".into(),
        build: "8".into(),
        builds: vec![("trunk".into(), "主干".into()), ("8".into(), "8.0".into())],
    });
    let p = verified_payload(&legacy, &fresh).unwrap();
    assert_eq!(p["assignedTo"], "reporter");
    assert_eq!(p["build"], "8");

    legacy.link.task = fresh.clone();
    assert_eq!(verified_payload(&legacy, &fresh).unwrap()["build"], "trunk");
    fresh.resolve.as_mut().unwrap().assigned_to = "different".into();
    assert!(verified_payload(&legacy, &fresh).is_none());
    fresh.resolve = None;
    assert!(verified_payload(&legacy, &fresh).is_none());
}

#[test]
#[cfg(unix)]
fn a_duplicate_descriptor_cannot_extend_the_draft_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("task-card.json");
    let guard = lock(&path).unwrap();
    let inherited = guard.0.try_clone().unwrap();
    assert!(lock(&path).is_err());
    drop(guard);
    let next = lock(&path).unwrap();
    drop(inherited);
    assert!(lock(&path).is_err());
    drop(next);
    assert!(lock(&path).is_ok());
}

#[test]
fn stale_window_and_restart_cannot_replay_a_claim() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("task-card.json");
    let old = draft();
    save_draft(&path, &old).unwrap();
    let mut pending = old.clone();
    pending.decision = Decision::Unknown;
    let reserve = || {
        Claim::acquire(
            &path,
            &digest(&old).unwrap(),
            digest(&pending).unwrap(),
            &pending,
        )
    };
    let claim = reserve().unwrap();
    assert!(reserve().is_err());
    assert!(save_draft(&path, &old).is_err());
    let audit = fs::read_to_string(&claim.audit).unwrap();
    for sensitive in ["private-", "local-revision", "history", "screenshots"] {
        assert!(!audit.contains(sensitive));
    }
    assert_eq!(
        serde_json::from_str::<Value>(&audit).unwrap()["decision"],
        "Unknown"
    );
    // Simulate a crash after reserving and before the receipt is saved.
    drop(claim);
    assert!(reserve().is_err());
    assert!(save_draft(&path, &old).is_err());
    assert_eq!(
        read::<Card>(&path, MAX_CARD).unwrap().decision,
        Decision::Unknown
    );
}

#[test]
fn only_definite_replies_may_complete_or_allow_explicit_retry() {
    assert!(matches!(
        receipt(Ok(json!({"applied":true}))),
        Outcome::Applied
    ));
    assert!(matches!(
        receipt(Ok(json!({"rejected":"记录已变更"}))),
        Outcome::Changed
    ));
    assert!(
        matches!(receipt(Ok(json!({"rejected":"private details"}))),Outcome::Rejected(s) if !s.contains("private details"))
    );
    for response in [
        Err("未提交：malicious".into()),
        Ok(json!({})),
        Ok(json!({"applied":false})),
        Ok(json!({"applied":true,"rejected":false})),
        Ok(json!({"rejected":""})),
        Ok(Value::Null),
        Ok(json!({"applied":true,"rejected":"invalid"})),
    ] {
        assert!(matches!(receipt(response), Outcome::Unknown));
    }
}

#[test]
#[ignore = "isolated temporary profile, Node Worker and loopback server only"]
fn writeback_confirm_once_and_lose_receipt() {
    use crate::extensions::{Library, PluginScope, catalog};
    use std::{
        io::{BufRead, BufReader},
        process::{Child, Command, Stdio},
    };
    let root = extensions::root().canonicalize().unwrap();
    assert!(root.starts_with("/private/tmp") && root.join("isolated-test").is_file());
    assert!(!model_config::Paths::detect().keychain);
    assert!(Library::load(&root).unwrap().plugins.is_empty());
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    let source = std::path::PathBuf::from(std::env::var_os("PEREGRINE_TASK_QA_PACKAGE")
        .expect("set PEREGRINE_TASK_QA_PACKAGE to the reviewed Worker package"))
        .canonicalize()
        .unwrap();
    struct Fixture(Child);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    // Hold the last acknowledgement after the server has accepted the write.
    // Use a private copy so the reviewed plugin snapshot remains unchanged.
    let server_path = root.join("mock-server.mjs");
    let original = fs::read_to_string(source.join("mock-server.mjs")).unwrap();
    let stalled = original.replacen(
        "return reply({ applied: true });",
        "if (data.get('note') === 'hold-receipt') return; return reply({ applied: true });",
        1,
    );
    assert_ne!(original, stalled);
    fs::write(&server_path, stalled).unwrap();
    fs::copy(
        source.join("mock-screenshot.mjs"),
        root.join("mock-screenshot.mjs"),
    )
    .unwrap();
    let mut fixture = Fixture(
        Command::new("node")
            .arg(server_path)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut port = String::new();
    BufReader::new(fixture.0.stdout.take().unwrap())
        .read_line(&mut port)
        .unwrap();
    let url = format!("http://127.0.0.1:{}", port.trim().parse::<u16>().unwrap());
    let server = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let counts = || {
        let v: Value = server
            .get(format!("{url}/__count"))
            .send()
            .unwrap()
            .json()
            .unwrap();
        (
            v["submissions"].as_u64().unwrap(),
            v["writes"].as_u64().unwrap(),
        )
    };
    let mut plugin = catalog::plugin_source(source.to_str().unwrap()).unwrap();
    plugin.plugin.scope = PluginScope::Project {
        root: project.clone(),
    };
    catalog::prepare_worker_review(&root, &mut plugin).unwrap();
    catalog::install_reviewed_worker(
        &root,
        plugin,
        catalog::WorkerConsent {
            checked: [peregrine_plugin_api::Capability::Network].into(),
            ..Default::default()
        },
    )
    .unwrap();
    let item = Library::load(&root).unwrap().plugins.remove(0);
    let view = &item.worker.as_ref().unwrap().manifest.contributes.views[0];
    catalog::set_worker_page(&root, &item, view, true).unwrap();
    let target = pages::available(&root, Some(&project))
        .into_iter()
        .find(|v| v.view.surface == Surface::TaskSource)
        .unwrap();
    let cfg = Config {
        url: url.clone(),
        account: "qa".into(),
        ..Default::default()
    };
    assert!(isolated_credentials(&cfg));
    let revision = connect(&target, &project, cfg, "qa-secret".into(), true)
        .unwrap()
        .revision;
    let fetch = || detail_by_id(&target, &project, &revision, Kind::Bug, "4812").unwrap();
    let prepare = || {
        let mut shown = card(fetch());
        shown.link.plugin = target.plugin.clone();
        shown.link.source = target.view.id.clone();
        shown.link.provider = target.name.clone();
        shown.link.revision = revision.clone();
        let id = ConversationId::new_v4();
        save_card(id, &shown).unwrap();
        (id, shown)
    };
    let (id, shown) = prepare();
    let approve = || begin_write(id, &project, &target, &shown, shown.clone()).unwrap();
    let mut other = shown.clone();
    other.link.task.id = "4790".into();
    assert!(begin_write(id, &project, &target, &shown, other).is_err());
    let mut skip = shown.clone();
    skip.decision = Decision::Skipped;
    let stale = approve();
    save_card(id, &skip).unwrap();
    assert!(stale.commit().1.is_err());
    save_card(id, &shown).unwrap();
    let mut expired = approve();
    expired.issued -= Duration::from_secs(61);
    assert_eq!(expired.commit().0.decision, Decision::Failed);
    assert_eq!(counts(), (0, 0));
    let (id, shown) = prepare();
    let approve = || begin_write(id, &project, &target, &shown, shown.clone()).unwrap();
    let (old_id, prior) = prepare();
    let old = begin_write(old_id, &project, &target, &prior, prior.clone()).unwrap();
    let (first, second) = (approve(), approve());
    let thread = std::thread::spawn(move || first.commit());
    let other = second.commit();
    let winner = thread.join().unwrap();
    assert_ne!(winner.1.is_ok(), other.1.is_ok());
    assert_eq!(read_card(id).unwrap().decision, Decision::Done);
    assert_eq!(old.commit().0.decision, Decision::Conflict);
    assert_eq!(counts(), (1, 1));

    let (id, shown) = prepare();
    let approve = || begin_write(id, &project, &target, &shown, shown.clone()).unwrap();
    let replay = approve();
    server
        .post(format!("{url}/__lose-receipt"))
        .send()
        .unwrap()
        .error_for_status()
        .unwrap();
    let (result, err) = approve().commit();
    assert_eq!(result.decision, Decision::Unknown);
    assert!(err.is_err());
    assert!(replay.commit().1.is_err());
    assert!(save_card(id, &shown).is_err());
    assert_eq!(read_card(id).unwrap().decision, Decision::Unknown);
    assert_ne!(fetch().updated, shown.link.task.updated);
    assert_eq!(counts(), (2, 2));
    let (last, shown) = prepare();
    let revoked = begin_write(last, &project, &target, &shown, shown.clone()).unwrap();
    let (id, shown) = prepare();
    let mut edited = shown.clone();
    edited.note = "hold-receipt".into();
    let approve = || begin_write(id, &project, &target, &shown, edited.clone()).unwrap();
    let (pending, replay) = (approve(), approve());
    let blocked = std::thread::spawn(move || pending.commit());
    let deadline = Instant::now() + Duration::from_secs(3);
    while counts() != (3, 3) {
        assert!(Instant::now() < deadline, "write was not accepted");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!blocked.is_finished());
    assert!(CONNECTIONS.try_lock().is_ok());
    assert!(replay.commit().1.is_err());
    disconnect(&target, &project, &revision).unwrap();
    let (late, result) = blocked.join().unwrap();
    assert_eq!(late.decision, Decision::Unknown);
    assert!(result.is_err() && save_card(id, &shown).is_err());
    assert_eq!(read_card(id).unwrap().decision, Decision::Unknown);
    assert!(revoked.commit().1.is_err());
    assert_eq!(counts(), (3, 3));
}
