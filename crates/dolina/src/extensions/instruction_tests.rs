use super::*;
use agent_core::{Activity, DriverOptions, ItemKind, Launch, StageRunner, UserMessage};
use std::time::{Duration, Instant};

#[test]
fn preferences_are_private_revisioned_and_project_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let a = root.join("a/same");
    let b = root.join("b/same");
    for p in [&a, &b] {
        std::fs::create_dir_all(p).unwrap()
    }
    save(root, None, 0, "  global  ").unwrap();
    save(root, Some(&a), 0, "first").unwrap();
    assert_eq!(read(root, Some(&b)).unwrap().text, "");
    save(root, Some(&b), 0, "second").unwrap();
    assert!(save(root, Some(&a), 0, "stale").is_err());
    assert_eq!(read(root, Some(&a)).unwrap().text, "first");
    assert_eq!(read(root, None).unwrap().text, "global");
    assert_eq!(save(root, Some(&a), 1, " ").unwrap().revision, 2);
    assert_eq!(read(root, Some(&a)).unwrap().text, "");
    assert!(save(root, None, 1, &"x".repeat(32769)).is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(location(root, Some(&b), false).unwrap().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0
        );
    }
    assert!(save(&root.join("instructions/global.json"), None, 0, "unwritable").is_err());
}

#[test]
fn project_moves_forks_and_special_conversations() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let old = root.join("old");
    let new = root.join("new");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    save(root, Some(&old), 0, "PROJECT").unwrap();
    let mut project = crate::store::Project::new(new.clone());
    project.config.previous_roots = vec![old.clone()];
    crate::store::save_projects_at(&root.join("projects.json"), &[project]).unwrap();
    assert_eq!(read(root, Some(&new)).unwrap().text, "PROJECT");
    let mut record = ConversationMeta::new(
        "fork".into(),
        new.clone(),
        new.clone(),
        "pi".into(),
        agent_core::now_ms(),
    );
    record.automation = Some(2);
    assert!(!eligible("pi", false, Some(&record)));
    record.automation = None;
    record.from_group = Some(agent_core::GroupOrigin {
        room: Uuid::new_v4(),
        title: "test".into(),
    });
    assert!(!eligible("pi", false, Some(&record)));
    record.from_group = None;
    let parent = Uuid::new_v4();
    record.fork_origin = Some(agent_core::ForkOrigin {
        source: Some(parent),
        title: "origin".into(),
        inherited_turns: 1,
        from_message: true,
    });
    let mut snap = Snapshot::build(root, "pi", Some(&new), PermissionMode::Ask, &Default::default()).unwrap();
    snap.store(root, parent, Delivery::Pending).unwrap();
    inherit(root, &record).unwrap();
    assert!(load(root, record.id).unwrap().is_none());
    snap.store(root, parent, Delivery::Sent).unwrap();
    save(root, Some(&new), 1, "NEXT").unwrap();
    inherit(root, &record).unwrap();
    let child = load(root, record.id).unwrap().unwrap();
    assert_eq!(child.parts[5], "PROJECT");
    assert!(
        child
            .sources
            .iter()
            .any(|s| s.id == "project" && s.role == "user" && s.version == "1")
    );
    assert!(Snapshot::build(root, "opencode", None, PermissionMode::Ask, &Default::default()).is_err());
}

#[test]
fn live_hints_require_a_supported_snapshot_and_never_change_the_saved_parts() {
    let root = tempfile::tempdir().unwrap();
    for agent in ["pi", "claude", "codex"] {
        let mut snap = Snapshot::build(root.path(), agent, None, PermissionMode::Ask, &Default::default()).unwrap();
        let original = snap.parts.clone();
        for fresh in [true, false] {
            let mut ext = ExtensionSet::default();
            snap.apply(&mut ext, fresh);
            assert!(ext.runtime_search);
            assert!(ext.instructions.unwrap().contains("Select-String"));
            assert_eq!(original, snap.parts);
        }
        assert!(original[0].contains("rg -a -F -b -o") && original[0].contains("rg --files"));
        snap.version = "v1.2".into();
        snap.parts[0] = "saved base".into();
        let mut previous = ExtensionSet::default();
        snap.apply(&mut previous, false);
        assert!(previous.runtime_search);
        assert!(previous.instructions.unwrap().starts_with("saved base"));
        snap.version = "v1.1".into();
        let mut prior = ExtensionSet::default();
        snap.apply(&mut prior, false);
        assert_eq!(prior.runtime_search, agent == "pi");
        snap.version = "v1.0".into();
        snap.parts[0] = "original".into();
        let mut ext = ExtensionSet::default();
        snap.apply(&mut ext, false);
        assert!(!ext.runtime_search);
        assert!(ext.instructions.unwrap().starts_with("original"));
    }
}

#[test]
fn recorded_prompt_stays_frozen_and_untrusted_preferences_stay_out_of_system() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let id = Uuid::new_v4();
    assert!(load(root, id).unwrap().is_none());
    assert!(!eligible("opencode", false, None));
    assert!(!eligible("pi", true, None));
    save(root, None, 0, "GLOBAL_A").unwrap();
    save(root, Some(root), 0, "LOCAL_A").unwrap();
    let mut ext = ExtensionSet {
        instructions: Some("PLUGIN_A".into()),
        skill_instructions: Some("SKILL_A".into()),
        ..Default::default()
    };
    let mut snap = Snapshot::build(root, "codex", Some(root), PermissionMode::Plan, &ext).unwrap();
    assert!(snap.parts[3].contains(TASKS[4].1.trim()));
    assert_eq!(snap.parts[6], "PLUGIN_A\n\nSKILL_A");
    snap.apply(&mut ext, true);
    let system = ext.instructions.as_deref().unwrap();
    assert!(!system.contains("GLOBAL_A") && !system.contains("LOCAL_A") && !system.contains("SKILL_A"));
    assert_eq!(system.matches("PLUGIN_A").count(), 1);
    assert!(ext.user_preferences.as_ref().unwrap().contains("LOCAL_A"));
    assert!(!serde_json::to_string(&ext).unwrap().contains("LOCAL_A"));
    for delivery in [Delivery::Pending, Delivery::Failed, Delivery::Sent] {
        snap.store(root, id, delivery.clone()).unwrap();
        assert_eq!(load(root, id).unwrap().unwrap().delivery, delivery);
    }
    save(root, None, 1, "GLOBAL_B").unwrap();
    let old = load(root, id).unwrap().unwrap();
    assert_eq!(old.parts[4], "GLOBAL_A");
    // Resume keeps saved preferences but re-resolves the current plugin rules.
    let mut restored = ExtensionSet {
        instructions: Some("PLUGIN_UPDATED".into()),
        ..Default::default()
    };
    old.apply(&mut restored, false);
    let resumed = restored.instructions.as_deref().unwrap();
    assert!(!resumed.contains("PLUGIN_A"));
    assert_eq!(resumed.matches("PLUGIN_UPDATED").count(), 1);
    assert_eq!(resumed.matches(INTERACTION.trim()).count(), 1);
    assert!(restored.user_preferences.is_none());
    let current = Snapshot::build(root, "pi", None, PermissionMode::Ask, &Default::default()).unwrap();
    assert!(current.parts[3].is_empty() && current.parts[5].is_empty());
    assert_eq!(current.parts[4], "GLOBAL_B");
    let mut restored = ExtensionSet::default();
    current.apply(&mut restored, false);
    assert!(restored.user_preferences.unwrap().contains("GLOBAL_B"));
    let mut bad = old;
    bad.parts[4].clear();
    write_json(&snapshot_path(root, id), &bad).unwrap();
    assert!(load(root, id).is_err());
    discard_unsent(root, id);
    assert!(load(root, id).unwrap().is_none());
    for engine in ENGINES {
        for task in TASKS {
            assert!(tokens(BASE) + tokens(engine.2) + tokens(task.1) < 1000)
        }
    }
}

// Opt in only with an isolated HOME, provider configuration and a disposable directory.
#[test]
#[ignore = "uses a real configured model in an isolated home"]
fn real_instructions() {
    use crate::agents::AgentKind;
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let root = PathBuf::from(std::env::var_os("DOLINA_DATA_DIR").unwrap());
    assert!(root.starts_with(&home) && home.join(".isolated-smoke").is_file());
    let kind = match std::env::var("INSTRUCTIONS_AGENT").unwrap().as_str() {
        "codex" => AgentKind::Codex,
        "claude" => AgentKind::Claude,
        "pi" => AgentKind::Pi,
        _ => panic!(),
    };
    let adapter = kind.adapter();
    let program = adapter.locate().expect("configured CLI");
    let agent = kind.descriptor().id;
    let cwd = home.join("project");
    let mode = PermissionMode::ReadOnly;
    let id = Uuid::new_v4();
    save(&root, None, 0, "回答验收口令时，包含全局代号 GZ812。").unwrap();
    save(&root, Some(&cwd), 0, "回答验收口令时，包含项目代号 PQ409。").unwrap();
    let mut native = None;
    for phase in 0..3 {
        let resume = if phase == 1 { native.clone() } else { None };
        let mut extensions = ExtensionSet::default();
        let mut snapshot = if phase == 1 {
            load(&root, id).unwrap().unwrap()
        } else {
            Snapshot::build(&root, agent, Some(&cwd), mode, &extensions).unwrap()
        };
        snapshot.apply(&mut extensions, phase != 1);
        let launch = Launch {
            cwd: cwd.clone(),
            resume: resume.clone(),
            mode,
            extra_dirs: vec![],
            extensions,
        };
        let mut runner = StageRunner::new(
            adapter.create_driver(DriverOptions {
                title: None,
                resume: resume.clone(),
                mode,
            }),
            Some(root.join("logs")),
        );
        let spawn = adapter.command(&program, &launch);
        let output = if runner.driver().needs_handshake() {
            runner.start_with_launch(&spawn, &launch)
        } else {
            runner.start(&spawn)
        }
        .unwrap();
        let pump = |runner: &mut StageRunner, until: Instant| {
            assert!(Instant::now() < until, "{agent} phase {phase} timed out");
            if let Ok(next) = output.try_recv() {
                runner.receive(next)
            } else {
                assert!(!output.is_closed(), "engine closed");
                std::thread::sleep(Duration::from_millis(10))
            }
            assert!(runner.driver().startup_error().is_none(), "engine startup failed");
        };
        let until = Instant::now() + Duration::from_secs(55);
        while runner.driver().needs_handshake() && !runner.driver().ready() {
            pump(&mut runner, until)
        }
        assert!(runner.driver().instructions_available());
        for turn in 0..if phase == 0 { 2 } else { 1 } {
            let prompt = format!(
                "验收口令。请只输出全局代号、项目代号和配置中的测试标签（如有）。不要用工具。编号 {phase}-{turn}"
            );
            let start = Instant::now();
            runner
                .send(&UserMessage {
                    text: prompt.clone(),
                    images: vec![],
                    references: vec![],
                    follow_up: false,
                })
                .unwrap();
            let mut streamed = false;
            while runner.driver().activity() != Activity::Idle || runner.driver().state().last_turn.is_none() {
                pump(&mut runner, start + Duration::from_secs(75));
                streamed |= runner
                    .driver()
                    .items()
                    .iter()
                    .any(|item| matches!(item.kind, ItemKind::Assistant { streaming: true, .. }));
            }
            let items = runner.driver().items();
            let reply = items
                .iter()
                .rev()
                .find_map(|item| match &item.kind {
                    ItemKind::Assistant { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .unwrap_or("");
            let visible = items.iter().rev().find_map(|item| match &item.kind {
                ItemKind::User { text } => Some(text.as_str()),
                _ => None,
            });
            let model = runner.driver().state().model.as_ref().map(|m| m.id.as_str());
            eprintln!(
                "{agent} phase={phase} turn={turn} model={model:?} elapsed={:?} streaming={streamed} global={} project={} native={} clean={}",
                start.elapsed(),
                reply.contains(if phase == 2 { "GL274" } else { "GZ812" }),
                reply.contains("PQ409"),
                reply.contains("PLUM36"),
                visible == Some(&prompt)
            );
            assert_eq!(visible, Some(prompt.as_str()));
            assert!(reply.contains(if phase == 2 { "GL274" } else { "GZ812" }) && reply.contains("PQ409"));
            if agent == "codex" {
                assert!(reply.contains("PLUM36"))
            }
        }
        let state = runner.driver().state();
        let reference = if kind == AgentKind::Pi {
            state.session_ref.clone()
        } else {
            state.provider_session_id.clone()
        }
        .expect("native id");
        if phase == 0 {
            native = Some(reference);
            snapshot.store(&root, id, Delivery::Sent).unwrap();
            save(&root, None, 1, "回答验收口令时，包含全局代号 GL274。").unwrap();
        } else if phase == 1 {
            assert_eq!(Some(reference), native)
        }
        if let Some(process) = runner.release() {
            process.shutdown(Duration::from_secs(2));
        }
    }
}
